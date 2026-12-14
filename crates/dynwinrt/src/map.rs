// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(unsafe_op_in_unsafe_fn)]
//! Dynamic WinRT IMap<K,V> / IMapView<K,V> / IKeyValuePair<K,V> / IIterable implementation.
//!
//! Creates COM objects at runtime that implement the WinRT map interfaces,
//! allowing JS callers to construct maps and pass them to WinRT APIs.

use core::ffi::c_void;
use std::sync::{Arc, Mutex};
use windows_core::{GUID, HRESULT, IUnknown, Interface};

use crate::collection_element::{
    BorrowedItem, DisplacedElement, ElementPlan, ElementSpec, ElementStorage, NeedleRef,
    OwnedElement, RemovalSlot, ResolvedNeedle, StagedElement, vec_with_capacity,
};
use crate::collection_vtables::MapVtables;
use crate::com_helpers::{E_BOUNDS, E_FAIL, E_POINTER, IInspectableVtbl, S_OK};
#[allow(unused_imports)]
use crate::com_helpers::{dual_vtable_com, inspectable_stubs, lock_or, single_vtable_com};
use crate::vector::SingleThreadedIterator;

// ======================================================================
// IIDs
// ======================================================================

/// All IIDs needed for an IMap<K,V> collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapIids {
    pub iterable: GUID, // IIterable<IKeyValuePair<K,V>>
    pub map: GUID,      // IMap<K,V>
    pub map_view: GUID, // IMapView<K,V>
    pub kvp: GUID,      // IKeyValuePair<K,V>
    pub iterator: GUID, // IIterator<IKeyValuePair<K,V>>
}

// ======================================================================
// COM vtable layouts
// ======================================================================

/// IIterable<IKeyValuePair<K,V>> vtable
#[repr(C)]
struct IterableVtbl {
    base: IInspectableVtbl,
    first: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
}

/// IMap<K,V> vtable: IInspectable + 7 methods.
///
/// By-value slots are typed for the word/reference fast path. When `K` and/or
/// `V` uses `LibffiByValue`, `MapVtables` replaces only the slots that accept
/// those by-value arguments with cached libffi closures.
#[repr(C)]
pub(crate) struct MapVtbl {
    pub(crate) base: IInspectableVtbl,
    pub(crate) lookup:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT,
    pub(crate) get_size: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
    pub(crate) has_key: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut bool) -> HRESULT,
    pub(crate) get_view: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    pub(crate) insert:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, *mut bool) -> HRESULT,
    pub(crate) remove: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    pub(crate) clear: unsafe extern "system" fn(*mut c_void) -> HRESULT,
}

/// IMapView<K,V> vtable: IInspectable + 4 methods.
#[repr(C)]
pub(crate) struct MapViewVtbl {
    pub(crate) base: IInspectableVtbl,
    pub(crate) lookup:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT,
    pub(crate) get_size: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
    pub(crate) has_key: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut bool) -> HRESULT,
    pub(crate) split:
        unsafe extern "system" fn(*mut c_void, *mut *mut c_void, *mut *mut c_void) -> HRESULT,
}

/// IKeyValuePair<K,V> vtable: IInspectable + 2 methods
#[repr(C)]
pub(crate) struct KeyValuePairVtbl {
    pub(crate) base: IInspectableVtbl,
    pub(crate) get_key: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    pub(crate) get_value: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
}

// ======================================================================
// Parallel contiguous key/value storage with O(1) hash index (> 16 keys)
// ======================================================================

const HASH_INDEX_THRESHOLD: usize = 16;
const EMPTY_BUCKET: u32 = u32::MAX;

/// Compact open-addressed index mapping scalar/`HSTRING` key hashes to entry indices
/// in `MapEntries::keys`/`values`, preserving exact insertion/iteration order without
/// duplicating key allocations.
struct MapKeyIndex {
    hash_state: std::collections::hash_map::RandomState,
    buckets: Vec<u32>,
}

impl MapKeyIndex {
    fn bucket_count_for(entry_count: usize) -> std::result::Result<usize, HRESULT> {
        // Keep load factor <= 70% with power-of-two capacity >= 32.
        let needed = entry_count
            .checked_mul(10)
            .and_then(|v| v.checked_add(6))
            .map(|v| v / 7)
            .ok_or(crate::com_helpers::E_OUTOFMEMORY)?;
        let cap = needed
            .max(32)
            .checked_next_power_of_two()
            .ok_or(crate::com_helpers::E_OUTOFMEMORY)?;
        Ok(cap)
    }

    unsafe fn build_for_capacity(
        keys: &ElementStorage,
        target_entries: usize,
    ) -> std::result::Result<Self, HRESULT> {
        let cap = Self::bucket_count_for(target_entries)?;
        let mut buckets = vec_with_capacity(cap)?;
        buckets.resize(cap, EMPTY_BUCKET);
        let mut index = Self {
            hash_state: std::collections::hash_map::RandomState::new(),
            buckets,
        };
        for i in 0..keys.len() {
            index.insert_index(keys, i);
        }
        Ok(index)
    }

    fn try_clone(&self) -> std::result::Result<Self, HRESULT> {
        let mut buckets = vec_with_capacity(self.buckets.len())?;
        buckets.extend_from_slice(&self.buckets);
        Ok(Self {
            hash_state: self.hash_state.clone(),
            buckets,
        })
    }

    unsafe fn ensure_capacity_for(
        &mut self,
        target_entries: usize,
        keys: &ElementStorage,
    ) -> std::result::Result<(), HRESULT> {
        if target_entries.saturating_mul(10) <= self.buckets.len().saturating_mul(7) {
            return Ok(());
        }
        let new_cap = Self::bucket_count_for(target_entries)?;
        let mut new_buckets = vec_with_capacity(new_cap)?;
        new_buckets.resize(new_cap, EMPTY_BUCKET);
        self.buckets = new_buckets;
        for i in 0..keys.len() {
            self.insert_index(keys, i);
        }
        Ok(())
    }

    #[inline]
    unsafe fn find(&self, keys: &ElementStorage, needle: BorrowedItem) -> Option<usize> {
        let hash = keys.hash_map_key(needle, &self.hash_state)?;
        let mask = self.buckets.len() - 1;
        let mut slot = (hash as usize) & mask;
        loop {
            let entry = self.buckets[slot];
            if entry == EMPTY_BUCKET {
                return None;
            }
            let entry_idx = entry as usize;
            if keys.key_equals_at(entry_idx, needle) {
                return Some(entry_idx);
            }
            slot = (slot + 1) & mask;
        }
    }

    #[inline]
    unsafe fn insert_index(&mut self, keys: &ElementStorage, index: usize) {
        let Some(hash) = keys.hash_map_key_at(index, &self.hash_state) else {
            // NaN keys never match any lookup and do not occupy a hash slot.
            return;
        };
        let mask = self.buckets.len() - 1;
        let mut slot = (hash as usize) & mask;
        while self.buckets[slot] != EMPTY_BUCKET {
            slot = (slot + 1) & mask;
        }
        self.buckets[slot] = index as u32;
    }

    unsafe fn rebuild_in_place(&mut self, keys: &ElementStorage) {
        self.buckets.fill(EMPTY_BUCKET);
        for i in 0..keys.len() {
            self.insert_index(keys, i);
        }
    }

    unsafe fn remove_tail_index(
        &mut self,
        keys: &ElementStorage,
        removed_hash: Option<u64>,
        removed_index: u32,
    ) {
        let Some(hash) = removed_hash else {
            return;
        };
        let mask = self.buckets.len() - 1;
        let mut slot = (hash as usize) & mask;
        while self.buckets[slot] != EMPTY_BUCKET {
            if self.buckets[slot] == removed_index {
                // Backward-shift deletion preserves linear-probe chains with zero tombstones.
                let mut hole = slot;
                let mut next = (hole + 1) & mask;
                while self.buckets[next] != EMPTY_BUCKET {
                    let candidate = self.buckets[next];
                    let Some(candidate_hash) =
                        keys.hash_map_key_at(candidate as usize, &self.hash_state)
                    else {
                        self.rebuild_in_place(keys);
                        return;
                    };
                    let ideal = (candidate_hash as usize) & mask;
                    let dist_next = next.wrapping_sub(ideal) & mask;
                    let dist_hole = hole.wrapping_sub(ideal) & mask;
                    if dist_hole < dist_next {
                        self.buckets[hole] = candidate;
                        hole = next;
                    }
                    next = (next + 1) & mask;
                }
                self.buckets[hole] = EMPTY_BUCKET;
                return;
            }
            slot = (slot + 1) & mask;
        }
    }
}

struct MapEntries {
    keys: ElementStorage,
    values: ElementStorage,
    key_index: Option<MapKeyIndex>,
}

impl MapEntries {
    fn new(keys: ElementStorage, values: ElementStorage) -> Self {
        Self {
            keys,
            values,
            key_index: None,
        }
    }

    #[inline]
    fn len(&self) -> usize {
        debug_assert_eq!(self.keys.len(), self.values.len());
        self.keys.len()
    }

    /// Pure in-memory key lookup (zero COM callbacks, lock-safe).
    #[inline]
    unsafe fn find_key(&self, needle: NeedleRef<'_>) -> Option<usize> {
        if let Some(index) = &self.key_index {
            index.find(&self.keys, needle.item)
        } else {
            self.keys.position(needle)
        }
    }

    /// Pure in-memory key lookup reusing cached `ComObjectIdentity` entries
    /// whenever every non-null COM field of `needle` already appears in
    /// `self.keys` (zero COM callbacks, lock-safe).
    #[inline]
    unsafe fn try_find_key_cached(&self, needle: BorrowedItem) -> Option<Option<usize>> {
        if let Some(index) = &self.key_index {
            Some(index.find(&self.keys, needle))
        } else {
            self.keys.try_position_cached(needle)
        }
    }

    unsafe fn reserve_for_insert(&mut self) -> std::result::Result<(), HRESULT> {
        let next_len = self
            .keys
            .len()
            .checked_add(1)
            .filter(|&len| len < u32::MAX as usize)
            .ok_or(crate::com_helpers::E_OUTOFMEMORY)?;
        self.keys.reserve_one()?;
        self.values.reserve_one()?;
        if let Some(index) = &mut self.key_index {
            index.ensure_capacity_for(next_len, &self.keys)?;
        } else if next_len > HASH_INDEX_THRESHOLD && self.keys.supports_map_hash_index() {
            self.key_index = Some(MapKeyIndex::build_for_capacity(&self.keys, next_len)?);
        }
        Ok(())
    }

    unsafe fn push_staged_reserved(
        &mut self,
        staged_key: StagedElement,
        staged_value: StagedElement,
    ) {
        let new_index = self.keys.len();
        self.keys.push_staged_reserved(staged_key);
        self.values.push_staged_reserved(staged_value);
        if let Some(index) = &mut self.key_index {
            index.insert_index(&self.keys, new_index);
        }
    }

    unsafe fn remove_with_slots(
        &mut self,
        index: usize,
        key_slot: RemovalSlot,
        value_slot: RemovalSlot,
    ) -> (DisplacedElement, DisplacedElement) {
        let is_tail = index + 1 == self.keys.len();
        let tail_hash = if is_tail {
            self.key_index
                .as_ref()
                .and_then(|idx| self.keys.hash_map_key_at(index, &idx.hash_state))
        } else {
            None
        };
        let removed_key = self.keys.remove_with_slot(index, key_slot);
        let removed_value = self.values.remove_with_slot(index, value_slot);
        if self.keys.len() <= HASH_INDEX_THRESHOLD {
            self.key_index = None;
        } else if let Some(key_index) = &mut self.key_index {
            if is_tail {
                key_index.remove_tail_index(&self.keys, tail_hash, index as u32);
            } else {
                key_index.rebuild_in_place(&self.keys);
            }
        }
        (removed_key, removed_value)
    }

    /// Clone hash index, keys, and values while holding `me.entries` mutex.
    /// Clones the pure-Rust `key_index` first so any COM-bearing `ElementStorage`
    /// is never dropped while the mutex is held (returning `Some(cloned_keys)` on
    /// value-clone failure so the caller drops it after releasing the mutex).
    fn try_clone_locked(&self) -> std::result::Result<Self, (HRESULT, Option<ElementStorage>)> {
        let key_index = match &self.key_index {
            Some(index) => Some(index.try_clone().map_err(|hr| (hr, None))?),
            None => None,
        };
        let keys = self.keys.try_clone().map_err(|hr| (hr, None))?;
        let values = match self.values.try_clone() {
            Ok(values) => values,
            Err(hr) => return Err((hr, Some(keys))),
        };
        Ok(Self {
            keys,
            values,
            key_index,
        })
    }

    fn take_all(&mut self) -> Self {
        self.key_index = None;
        Self {
            keys: self.keys.take_all(),
            values: self.values.take_all(),
            key_index: None,
        }
    }

    fn is_agile(&self) -> bool {
        !self.keys.spec().contains_com_references() && !self.values.spec().contains_com_references()
    }

    fn into_iterator(mut self, iids: &MapIids) -> std::result::Result<IUnknown, HRESULT> {
        let len = self.len();
        let agile = self.is_agile();
        let mut pairs = vec_with_capacity(len)?;
        while self.len() > 0 {
            let key = self.keys.try_pop_owned()?;
            let value = match self.values.try_pop_owned() {
                Ok(v) => v,
                Err(hr) => {
                    drop(key);
                    return Err(hr);
                }
            };
            pairs.push(SingleThreadedKeyValuePair::create(key, value, iids.kvp));
        }
        pairs.reverse();
        Ok(SingleThreadedIterator::create(
            ElementStorage::try_from_objects_untracked(pairs)?,
            iids.iterator,
            agile,
        ))
    }

    fn create_iterator(&self, iids: &MapIids) -> std::result::Result<IUnknown, HRESULT> {
        let agile = self.is_agile();
        let mut pairs = vec_with_capacity(self.len())?;
        for index in 0..self.len() {
            let key = self.keys.clone_element(index)?;
            let value = self.values.clone_element(index)?;
            pairs.push(SingleThreadedKeyValuePair::create(key, value, iids.kvp));
        }
        Ok(SingleThreadedIterator::create(
            ElementStorage::try_from_objects_untracked(pairs)?,
            iids.iterator,
            agile,
        ))
    }
}

// ======================================================================
// SingleThreadedMap
// ======================================================================

#[repr(C)]
pub(crate) struct SingleThreadedMap {
    vtable_iterable: *const IterableVtbl,
    vtable_map: *const MapVtbl,
    ref_count: windows_core::imp::RefCount,
    entries: Mutex<MapEntries>,
    key_spec: ElementSpec,
    value_spec: ElementSpec,
    iids: MapIids,
    vtables: Option<Arc<MapVtables>>,
}

unsafe impl Send for SingleThreadedMap {}
unsafe impl Sync for SingleThreadedMap {}

impl SingleThreadedMap {
    const ITERABLE_VTBL: IterableVtbl = IterableVtbl {
        base: IInspectableVtbl {
            base: windows_core::IUnknown_Vtbl {
                QueryInterface: Self::qi_iterable,
                AddRef: Self::add_ref_iterable,
                Release: Self::release_iterable,
            },
            get_iids: Self::get_iids_iterable,
            get_runtime_class_name: Self::get_runtime_class_name_iterable,
            get_trust_level: Self::get_trust_level_iterable,
        },
        first: Self::first,
    };

    pub(crate) const MAP_VTBL: MapVtbl = MapVtbl {
        base: IInspectableVtbl {
            base: windows_core::IUnknown_Vtbl {
                QueryInterface: Self::qi_map,
                AddRef: Self::add_ref_map,
                Release: Self::release_map,
            },
            get_iids: Self::get_iids_map,
            get_runtime_class_name: Self::get_runtime_class_name_map,
            get_trust_level: Self::get_trust_level_map,
        },
        lookup: Self::lookup,
        get_size: Self::get_size,
        has_key: Self::has_key,
        get_view: Self::get_view,
        insert: Self::insert,
        remove: Self::remove,
        clear: Self::clear,
    };

    dual_vtable_com!(
        iterable,
        map,
        map,
        agile: |me: &Self| !me.key_spec.contains_com_references()
            && !me.value_spec.contains_com_references()
    );
    inspectable_stubs!(iterable, map);

    // Keep the owner alive across the entire mutation, including releasing
    // displaced, removed, or cleared COM elements.
    unsafe fn retain_mutation(this: *mut c_void) -> Option<IUnknown> {
        IUnknown::from_raw_borrowed(&this).map(Clone::clone)
    }

    // -- IIterable<IKeyValuePair<K,V>> --

    unsafe extern "system" fn first(this: *mut c_void, result: *mut *mut c_void) -> HRESULT {
        if this.is_null() || result.is_null() {
            return E_POINTER;
        }
        let me = Self::from_iterable_ptr(this);
        let (snapshot, partial) = {
            let entries = lock_or!(me.entries, E_FAIL);
            match entries.try_clone_locked() {
                Ok(snapshot) => (Ok(snapshot), None),
                Err((hr, partial)) => (Err(hr), partial),
            }
        };
        drop(partial);
        let snapshot = match snapshot {
            Ok(snapshot) => snapshot,
            Err(hr) => return hr,
        };
        let iter = match snapshot.into_iterator(&me.iids) {
            Ok(iter) => iter,
            Err(hr) => return hr,
        };
        *result = iter.into_raw();
        S_OK
    }

    // -- IMap<K,V> --

    unsafe extern "system" fn lookup(
        this: *mut c_void,
        key: *mut c_void,
        result: *mut *mut c_void,
    ) -> HRESULT {
        Self::lookup_impl(this, BorrowedItem::Word(key as usize), result)
    }

    pub(crate) unsafe fn lookup_impl(
        this: *mut c_void,
        key: BorrowedItem,
        result: *mut *mut c_void,
    ) -> HRESULT {
        if this.is_null() || result.is_null() || key.is_null_bytes() {
            return E_POINTER;
        }
        let me = Self::from_map_ptr(this);
        {
            let entries = lock_or!(me.entries, E_FAIL);
            if let Some(found) = entries.try_find_key_cached(key) {
                return match found {
                    Some(i) => match entries.values.write_out(i, result.cast::<u8>()) {
                        Ok(()) => S_OK,
                        Err(hr) => hr,
                    },
                    None => E_BOUNDS,
                };
            }
        }
        let Some(_keep_alive) = Self::retain_mutation(this) else {
            return E_POINTER;
        };
        let resolved = match ResolvedNeedle::resolve(&me.key_spec, key) {
            Ok(needle) => needle,
            Err(hr) => return hr,
        };
        let hr = {
            let entries = lock_or!(me.entries, E_FAIL);
            match entries.find_key(resolved.as_ref()) {
                Some(i) => match entries.values.write_out(i, result.cast::<u8>()) {
                    Ok(()) => S_OK,
                    Err(hr) => hr,
                },
                None => E_BOUNDS,
            }
        };
        drop(resolved);
        hr
    }

    unsafe extern "system" fn get_size(this: *mut c_void, result: *mut u32) -> HRESULT {
        if this.is_null() || result.is_null() {
            return E_POINTER;
        }
        let me = Self::from_map_ptr(this);
        *result = lock_or!(me.entries, E_FAIL).len() as u32;
        S_OK
    }

    unsafe extern "system" fn has_key(
        this: *mut c_void,
        key: *mut c_void,
        result: *mut bool,
    ) -> HRESULT {
        Self::has_key_impl(this, BorrowedItem::Word(key as usize), result)
    }

    pub(crate) unsafe fn has_key_impl(
        this: *mut c_void,
        key: BorrowedItem,
        result: *mut bool,
    ) -> HRESULT {
        if this.is_null() || result.is_null() || key.is_null_bytes() {
            return E_POINTER;
        }
        let me = Self::from_map_ptr(this);
        {
            let entries = lock_or!(me.entries, E_FAIL);
            if let Some(found) = entries.try_find_key_cached(key) {
                *result = found.is_some();
                return S_OK;
            }
        }
        let Some(_keep_alive) = Self::retain_mutation(this) else {
            return E_POINTER;
        };
        let resolved = match ResolvedNeedle::resolve(&me.key_spec, key) {
            Ok(needle) => needle,
            Err(hr) => return hr,
        };
        let found = {
            let entries = lock_or!(me.entries, E_FAIL);
            entries.find_key(resolved.as_ref()).is_some()
        };
        drop(resolved);
        *result = found;
        S_OK
    }

    unsafe extern "system" fn get_view(this: *mut c_void, result: *mut *mut c_void) -> HRESULT {
        if this.is_null() || result.is_null() {
            return E_POINTER;
        }
        let me = Self::from_map_ptr(this);
        let (snapshot, partial) = {
            let entries = lock_or!(me.entries, E_FAIL);
            match entries.try_clone_locked() {
                Ok(snapshot) => (Ok(snapshot), None),
                Err((hr, partial)) => (Err(hr), partial),
            }
        };
        drop(partial);
        let snapshot = match snapshot {
            Ok(snapshot) => snapshot,
            Err(hr) => return hr,
        };
        let view = SingleThreadedMapView::create(snapshot, me.iids.clone(), me.vtables.clone());
        // WinRT ABI: get_view must return an IMapView pointer (second vtable),
        // not the identity/IIterable pointer (first vtable).
        let identity = view.into_raw();
        *result = (identity as *const *const c_void).add(1) as *mut c_void;
        S_OK
    }

    unsafe extern "system" fn insert(
        this: *mut c_void,
        key: *mut c_void,
        value: *mut c_void,
        replaced: *mut bool,
    ) -> HRESULT {
        Self::insert_impl(
            this,
            BorrowedItem::Word(key as usize),
            BorrowedItem::Word(value as usize),
            replaced,
        )
    }

    pub(crate) unsafe fn insert_from_libffi(
        this: *mut c_void,
        key_ptr: *const c_void,
        value_ptr: *const c_void,
        replaced: *mut bool,
    ) -> HRESULT {
        if this.is_null() || key_ptr.is_null() || value_ptr.is_null() || replaced.is_null() {
            return E_POINTER;
        }
        let me = Self::from_map_ptr(this);
        let key = me.key_spec.borrow_from_libffi(key_ptr);
        let value = me.value_spec.borrow_from_libffi(value_ptr);
        Self::insert_impl(this, key, value, replaced)
    }

    unsafe fn insert_impl(
        this: *mut c_void,
        key: BorrowedItem,
        value: BorrowedItem,
        replaced: *mut bool,
    ) -> HRESULT {
        if this.is_null() || replaced.is_null() || key.is_null_bytes() || value.is_null_bytes() {
            return E_POINTER;
        }
        let Some(_keep_alive) = Self::retain_mutation(this) else {
            return E_POINTER;
        };
        let me = Self::from_map_ptr(this);
        // Stage both key and value first so value-staging failure rolls back
        // the key without running unnecessary COM identity probes.
        let mut staged_key = match StagedElement::stage_untracked(&me.key_spec, key) {
            Ok(staged) => staged,
            Err(hr) => return hr,
        };
        let mut staged_value = match StagedElement::stage_untracked(&me.value_spec, value) {
            Ok(staged) => staged,
            Err(hr) => {
                drop(staged_key);
                return hr;
            }
        };
        // Fast path for replacing an already-stored exact COM pointer without
        // invoking QueryInterface; misses resolve outside `me.entries` mutex.
        if me.key_spec.com_eq_field_count() > 0 {
            enum CachedReplace {
                Replaced(StagedElement, DisplacedElement),
                NeedsResolve(StagedElement, StagedElement),
            }
            let step = {
                let mut entries = lock_or!(me.entries, E_FAIL);
                match entries.try_find_key_cached(staged_key.as_borrowed()) {
                    Some(Some(i)) => {
                        let old_value = entries.values.replace_staged_infallible(i, staged_value);
                        *replaced = true;
                        CachedReplace::Replaced(staged_key, old_value)
                    }
                    _ => CachedReplace::NeedsResolve(staged_key, staged_value),
                }
            };
            match step {
                CachedReplace::Replaced(unused_key, displaced) => {
                    drop((unused_key, displaced));
                    return S_OK;
                }
                CachedReplace::NeedsResolve(k, v) => {
                    staged_key = k;
                    staged_value = v;
                }
            }
            // Eagerly resolve COM key identity strictly outside `me.entries` mutex.
            if let Err(hr) = staged_key.resolve_identities(&me.key_spec) {
                drop((staged_key, staged_value));
                return hr;
            }
        }
        let (hr, unused_key, unused_value, displaced) = {
            let mut entries = lock_or!(me.entries, E_FAIL);
            match entries.find_key(staged_key.as_needle_ref()) {
                Some(i) => {
                    let old_value = entries.values.replace_staged_infallible(i, staged_value);
                    *replaced = true;
                    (S_OK, Some(staged_key), None, Some(old_value))
                }
                None => {
                    if let Err(hr) = entries.reserve_for_insert() {
                        (hr, Some(staged_key), Some(staged_value), None)
                    } else {
                        entries.push_staged_reserved(staged_key, staged_value);
                        *replaced = false;
                        (S_OK, None, None, None)
                    }
                }
            }
        };
        drop((unused_key, unused_value, displaced));
        hr
    }

    unsafe extern "system" fn remove(this: *mut c_void, key: *mut c_void) -> HRESULT {
        Self::remove_impl(this, BorrowedItem::Word(key as usize))
    }

    pub(crate) unsafe fn remove_impl(this: *mut c_void, key: BorrowedItem) -> HRESULT {
        if this.is_null() || key.is_null_bytes() {
            return E_POINTER;
        }
        let Some(_keep_alive) = Self::retain_mutation(this) else {
            return E_POINTER;
        };
        let me = Self::from_map_ptr(this);
        let key_slot = match RemovalSlot::prepare(&me.key_spec) {
            Ok(slot) => slot,
            Err(hr) => return hr,
        };
        let value_slot = match RemovalSlot::prepare_untracked(&me.value_spec) {
            Ok(slot) => slot,
            Err(hr) => return hr,
        };
        enum CachedRemove {
            Done(HRESULT, Option<(DisplacedElement, DisplacedElement)>),
            NeedsResolve(RemovalSlot, RemovalSlot),
        }
        let step = {
            let mut entries = lock_or!(me.entries, E_FAIL);
            match entries.try_find_key_cached(key) {
                Some(Some(i)) => {
                    let pair = entries.remove_with_slots(i, key_slot, value_slot);
                    CachedRemove::Done(S_OK, Some(pair))
                }
                Some(None) => CachedRemove::Done(E_BOUNDS, None),
                None => CachedRemove::NeedsResolve(key_slot, value_slot),
            }
        };
        let (key_slot, value_slot) = match step {
            CachedRemove::Done(hr, removed) => {
                drop(removed);
                return hr;
            }
            CachedRemove::NeedsResolve(k, v) => (k, v),
        };
        let resolved = match ResolvedNeedle::resolve(&me.key_spec, key) {
            Ok(needle) => needle,
            Err(hr) => return hr,
        };
        let (hr, removed) = {
            let mut entries = lock_or!(me.entries, E_FAIL);
            match entries.find_key(resolved.as_ref()) {
                Some(i) => {
                    let pair = entries.remove_with_slots(i, key_slot, value_slot);
                    (S_OK, Some(pair))
                }
                None => (E_BOUNDS, None),
            }
        };
        drop((removed, resolved));
        hr
    }

    unsafe extern "system" fn clear(this: *mut c_void) -> HRESULT {
        let Some(_keep_alive) = Self::retain_mutation(this) else {
            return E_POINTER;
        };
        let me = Self::from_map_ptr(this);
        let old = { lock_or!(me.entries, E_FAIL).take_all() };
        drop(old);
        S_OK
    }
}

// `Mutex<MapEntries>` drops both `ElementStorage` instances unconditionally,
// including if the mutex was poisoned.

// ======================================================================
// SingleThreadedMapView
// ======================================================================

#[repr(C)]
pub(crate) struct SingleThreadedMapView {
    vtable_iterable: *const IterableVtbl,
    vtable_view: *const MapViewVtbl,
    ref_count: windows_core::imp::RefCount,
    entries: MapEntries,
    iids: MapIids,
    vtables: Option<Arc<MapVtables>>,
}

unsafe impl Send for SingleThreadedMapView {}
unsafe impl Sync for SingleThreadedMapView {}

impl SingleThreadedMapView {
    const ITERABLE_VTBL: IterableVtbl = IterableVtbl {
        base: IInspectableVtbl {
            base: windows_core::IUnknown_Vtbl {
                QueryInterface: Self::qi_iterable,
                AddRef: Self::add_ref_iterable,
                Release: Self::release_iterable,
            },
            get_iids: Self::get_iids_iterable,
            get_runtime_class_name: Self::get_runtime_class_name_iterable,
            get_trust_level: Self::get_trust_level_iterable,
        },
        first: Self::first,
    };

    pub(crate) const VIEW_VTBL: MapViewVtbl = MapViewVtbl {
        base: IInspectableVtbl {
            base: windows_core::IUnknown_Vtbl {
                QueryInterface: Self::qi_view,
                AddRef: Self::add_ref_view,
                Release: Self::release_view,
            },
            get_iids: Self::get_iids_view,
            get_runtime_class_name: Self::get_runtime_class_name_view,
            get_trust_level: Self::get_trust_level_view,
        },
        lookup: Self::lookup,
        get_size: Self::get_size,
        has_key: Self::has_key,
        split: Self::split,
    };

    fn create(entries: MapEntries, iids: MapIids, vtables: Option<Arc<MapVtables>>) -> IUnknown {
        let view = Box::new(Self {
            vtable_iterable: &Self::ITERABLE_VTBL,
            vtable_view: vtables
                .as_ref()
                .map_or(&Self::VIEW_VTBL, |tables| &tables.view),
            ref_count: windows_core::imp::RefCount::new(1),
            entries,
            iids,
            vtables,
        });
        unsafe { IUnknown::from_raw(Box::into_raw(view) as *mut c_void) }
    }

    dual_vtable_com!(
        iterable,
        view,
        map_view,
        agile: |me: &Self| me.entries.is_agile()
    );
    inspectable_stubs!(iterable, view);

    // -- IIterable --

    unsafe extern "system" fn first(this: *mut c_void, result: *mut *mut c_void) -> HRESULT {
        if this.is_null() || result.is_null() {
            return E_POINTER;
        }
        let me = Self::from_iterable_ptr(this);
        let iter = match me.entries.create_iterator(&me.iids) {
            Ok(iter) => iter,
            Err(hr) => return hr,
        };
        *result = iter.into_raw();
        S_OK
    }

    // -- IMapView --

    unsafe extern "system" fn lookup(
        this: *mut c_void,
        key: *mut c_void,
        result: *mut *mut c_void,
    ) -> HRESULT {
        Self::lookup_impl(this, BorrowedItem::Word(key as usize), result)
    }

    pub(crate) unsafe fn lookup_impl(
        this: *mut c_void,
        key: BorrowedItem,
        result: *mut *mut c_void,
    ) -> HRESULT {
        if this.is_null() || result.is_null() || key.is_null_bytes() {
            return E_POINTER;
        }
        let me = Self::from_view_ptr(this);
        if let Some(found) = me.entries.try_find_key_cached(key) {
            return match found {
                Some(i) => match me.entries.values.write_out(i, result.cast::<u8>()) {
                    Ok(()) => S_OK,
                    Err(hr) => hr,
                },
                None => E_BOUNDS,
            };
        }
        let _keep_alive = IUnknown::from_raw_borrowed(&this).map(Clone::clone);
        let resolved = match ResolvedNeedle::resolve(me.entries.keys.spec(), key) {
            Ok(needle) => needle,
            Err(hr) => return hr,
        };
        match me.entries.find_key(resolved.as_ref()) {
            Some(i) => match me.entries.values.write_out(i, result.cast::<u8>()) {
                Ok(()) => S_OK,
                Err(hr) => hr,
            },
            None => E_BOUNDS,
        }
    }

    unsafe extern "system" fn get_size(this: *mut c_void, result: *mut u32) -> HRESULT {
        if this.is_null() || result.is_null() {
            return E_POINTER;
        }
        let me = Self::from_view_ptr(this);
        *result = me.entries.len() as u32;
        S_OK
    }

    unsafe extern "system" fn has_key(
        this: *mut c_void,
        key: *mut c_void,
        result: *mut bool,
    ) -> HRESULT {
        Self::has_key_impl(this, BorrowedItem::Word(key as usize), result)
    }

    pub(crate) unsafe fn has_key_impl(
        this: *mut c_void,
        key: BorrowedItem,
        result: *mut bool,
    ) -> HRESULT {
        if this.is_null() || result.is_null() || key.is_null_bytes() {
            return E_POINTER;
        }
        let me = Self::from_view_ptr(this);
        if let Some(found) = me.entries.try_find_key_cached(key) {
            *result = found.is_some();
            return S_OK;
        }
        let _keep_alive = IUnknown::from_raw_borrowed(&this).map(Clone::clone);
        let resolved = match ResolvedNeedle::resolve(me.entries.keys.spec(), key) {
            Ok(needle) => needle,
            Err(hr) => return hr,
        };
        *result = me.entries.find_key(resolved.as_ref()).is_some();
        S_OK
    }

    unsafe extern "system" fn split(
        this: *mut c_void,
        first: *mut *mut c_void,
        second: *mut *mut c_void,
    ) -> HRESULT {
        if this.is_null() || first.is_null() || second.is_null() {
            return E_POINTER;
        }
        // Split is optional; return empty halves
        *first = std::ptr::null_mut();
        *second = std::ptr::null_mut();
        S_OK
    }
}

// ======================================================================
// SingleThreadedKeyValuePair
// ======================================================================

#[repr(C)]
struct SingleThreadedKeyValuePair {
    vtable: *const KeyValuePairVtbl,
    ref_count: windows_core::imp::RefCount,
    key: OwnedElement,
    value: OwnedElement,
    iid_kvp: GUID,
    agile: bool,
}

unsafe impl Send for SingleThreadedKeyValuePair {}
unsafe impl Sync for SingleThreadedKeyValuePair {}

impl SingleThreadedKeyValuePair {
    const VTBL: KeyValuePairVtbl = KeyValuePairVtbl {
        base: IInspectableVtbl {
            base: windows_core::IUnknown_Vtbl {
                QueryInterface: Self::qi,
                AddRef: Self::add_ref,
                Release: Self::release,
            },
            get_iids: Self::get_iids_stub,
            get_runtime_class_name: Self::get_runtime_class_name_stub,
            get_trust_level: Self::get_trust_level_stub,
        },
        get_key: Self::get_key,
        get_value: Self::get_value,
    };

    fn create(key: OwnedElement, value: OwnedElement, iid_kvp: GUID) -> IUnknown {
        let agile = !key.contains_com_references() && !value.contains_com_references();
        let kvp = Box::new(Self {
            vtable: &Self::VTBL,
            ref_count: windows_core::imp::RefCount::new(1),
            key,
            value,
            iid_kvp,
            agile,
        });
        unsafe { IUnknown::from_raw(Box::into_raw(kvp) as *mut c_void) }
    }

    single_vtable_com!(|me: &Self| me.iid_kvp, agile: |me: &Self| me.agile);
    inspectable_stubs!(stub);

    unsafe extern "system" fn get_key(this: *mut c_void, result: *mut *mut c_void) -> HRESULT {
        if this.is_null() || result.is_null() {
            return E_POINTER;
        }
        let me = &*(this as *const Self);
        match me.key.write_out(result.cast::<u8>()) {
            Ok(()) => S_OK,
            Err(hr) => hr,
        }
    }

    unsafe extern "system" fn get_value(this: *mut c_void, result: *mut *mut c_void) -> HRESULT {
        if this.is_null() || result.is_null() {
            return E_POINTER;
        }
        let me = &*(this as *const Self);
        match me.value.write_out(result.cast::<u8>()) {
            Ok(()) => S_OK,
            Err(hr) => hr,
        }
    }
}

// ======================================================================
// Public API
// ======================================================================

/// Create an IMap<K,V> COM object from key-value pairs.
///
/// The returned IUnknown supports QI for IMap<K,V>, IIterable<IKeyValuePair<K,V>>,
/// IMapView<K,V> (via GetView), IKeyValuePair<K,V> (via iteration), and IIterator (via First).
///
/// This metadata-free constructor compares COM pointers strictly by raw pointer
/// identity without invoking `QueryInterface` or `IPropertyValue` boxed-string
/// matching. Callers needing canonical `IUnknown` identity or boxed-string key
/// equality should migrate to [`create_map_from_values`].
///
/// # Safety
///
/// All IIDs must form one coherent collection set whose key and value types
/// both have COM-reference ABI and ownership, never HSTRING/scalar/struct types.
/// Each key/value pointer must already be adjusted to its declared element
/// interface (IInspectable for Object). Owned references are transferred.
pub unsafe fn create_map(entries: Vec<(IUnknown, IUnknown)>, iids: MapIids) -> IUnknown {
    let mut keys = Vec::with_capacity(entries.len());
    let mut values = Vec::with_capacity(entries.len());
    for (key, value) in entries {
        keys.push(key);
        values.push(value);
    }
    let spec = ElementSpec::raw_object();
    let entries = MapEntries::new(
        ElementStorage::from_objects_untracked(keys),
        ElementStorage::from_objects_untracked(values),
    );
    new_map(entries, spec.clone(), spec, iids, None)
}

/// Create a checked map, validating element types, layouts, ownership and all IIDs.
///
/// Keys and values must use the same metadata table. Supports all WinRT scalar
/// types (including `f32`, `f64`, `GUID`, and x86 `i64`/`u64`), `HSTRING`,
/// COM references, and validated structs of any size (both POD and non-POD
/// recursively containing `HSTRING` and/or COM references) across x64, ARM64,
/// and i686. Reference values and COM struct fields are queried for the
/// declared interface. Admitted struct keys compare their fields by value,
/// ignoring padding (`HSTRING` by content, COM references by canonical
/// `IUnknown` identity plus boxed `IPropertyValue` string equivalence,
/// floating values numerically where signed zeros match and NaNs do not).
/// Duplicate keys use the same equality as `Insert`: the last value wins while
/// retaining the first key and its position. Every input pair is validated.
pub fn create_map_from_values(
    entries: &[(crate::WinRTValue, crate::WinRTValue)],
    key_type: &crate::TypeHandle,
    value_type: &crate::TypeHandle,
    iids: MapIids,
) -> crate::Result<IUnknown> {
    let key_plan = ElementPlan::new(key_type)?;
    let value_plan = ElementPlan::new(value_type)?;
    if !std::sync::Arc::ptr_eq(key_type.table(), value_type.table()) {
        return Err(crate::Error::InvalidCollectionValue(
            "map key and value types from the same metadata table",
        ));
    }
    if iids != key_type.table().map_iids(key_type, value_type) {
        return Err(crate::Error::InvalidCollectionValue(
            "collection IIDs matching the declared key and value types",
        ));
    }
    let vtables = MapVtables::for_plans(&key_plan, &value_plan)?;

    let keys = ElementStorage::with_capacity(key_plan.spec().clone(), entries.len())
        .map_err(|hr| crate::Error::WindowsError(windows_core::Error::from_hresult(hr)))?;
    let values = ElementStorage::with_capacity_untracked(value_plan.spec().clone(), entries.len())
        .map_err(|hr| crate::Error::WindowsError(windows_core::Error::from_hresult(hr)))?;
    let mut map_entries = MapEntries::new(keys, values);
    for (key, value) in entries {
        let key_input = key_plan.validate_input(key)?;
        let value_input = value_plan.validate_input(value)?;
        let resolved_key =
            unsafe { ResolvedNeedle::resolve(key_plan.spec(), key_input.as_borrowed()) }
                .map_err(|hr| crate::Error::WindowsError(windows_core::Error::from_hresult(hr)))?;
        if let Some(index) = unsafe { map_entries.find_key(resolved_key.as_ref()) } {
            let _displaced = map_entries
                .values
                .replace_from_validated(index, value_input)
                .map_err(|hr| crate::Error::WindowsError(windows_core::Error::from_hresult(hr)))?;
        } else {
            let new_index = map_entries.keys.len();
            if let Some(index) = map_entries.key_index.as_mut() {
                unsafe { index.ensure_capacity_for(new_index + 1, &map_entries.keys) }.map_err(
                    |hr| crate::Error::WindowsError(windows_core::Error::from_hresult(hr)),
                )?;
            } else if new_index + 1 > HASH_INDEX_THRESHOLD
                && map_entries.keys.supports_map_hash_index()
            {
                let target = entries.len().max(new_index + 1);
                map_entries.key_index = Some(
                    unsafe { MapKeyIndex::build_for_capacity(&map_entries.keys, target) }.map_err(
                        |hr| crate::Error::WindowsError(windows_core::Error::from_hresult(hr)),
                    )?,
                );
            }
            map_entries
                .keys
                .push_validated_with_identities(key_input, resolved_key.into_identities())
                .map_err(|hr| crate::Error::WindowsError(windows_core::Error::from_hresult(hr)))?;
            map_entries
                .values
                .push_validated(value_input)
                .map_err(|hr| crate::Error::WindowsError(windows_core::Error::from_hresult(hr)))?;
            if let Some(index) = &mut map_entries.key_index {
                unsafe { index.insert_index(&map_entries.keys, new_index) };
            }
        }
    }
    crate::apartment::ensure_winrt_apartment()?;

    Ok(new_map(
        map_entries,
        key_plan.spec().clone(),
        value_plan.spec().clone(),
        iids,
        vtables,
    ))
}

/// Create a checked `IMap<K, V>` COM object and wrap it with verified provenance
/// for its offset-0 `IIterable<IKeyValuePair<K, V>>` (`IInspectable`-rooted) vtable.
pub fn create_map_value_from_values(
    entries: &[(crate::WinRTValue, crate::WinRTValue)],
    key_type: &crate::TypeHandle,
    value_type: &crate::TypeHandle,
    iids: MapIids,
) -> crate::Result<crate::WinRTValue> {
    let iterable_iid = iids.iterable;
    let map = create_map_from_values(entries, key_type, value_type, iids)?;
    // Safety: `SingleThreadedMap` is a Rust `#[repr(C)]` struct whose offset-0
    // vtable is `ITERABLE_VTBL` (inheriting `IInspectableVtbl`) and `create_map_from_values`
    // validated `iids == key_type.table().map_iids(key_type, value_type)`.
    Ok(unsafe { crate::WinRTValue::object_from_verified_abi(map, iterable_iid, true) })
}

fn new_map(
    entries: MapEntries,
    key_spec: ElementSpec,
    value_spec: ElementSpec,
    iids: MapIids,
    vtables: Option<Arc<MapVtables>>,
) -> IUnknown {
    let map = Box::new(SingleThreadedMap {
        vtable_iterable: &SingleThreadedMap::ITERABLE_VTBL,
        vtable_map: vtables
            .as_ref()
            .map_or(&SingleThreadedMap::MAP_VTBL, |tables| &tables.map),
        ref_count: windows_core::imp::RefCount::new(1),
        entries: Mutex::new(entries),
        key_spec,
        value_spec,
        iids,
        vtables,
    });
    unsafe { IUnknown::from_raw(Box::into_raw(map) as *mut c_void) }
}

// ======================================================================
// Tests
// ======================================================================

#[cfg(test)]
#[path = "map_constructor_tests.rs"]
mod constructor_tests;

#[cfg(test)]
#[allow(unused_must_use)]
mod tests {
    use super::*;
    use crate::metadata_table::MetadataTable;

    #[test]
    fn test_map_basic_operations() {
        crate::test_apartment::initialize_mta();

        let table = MetadataTable::new();
        let iids = table.map_iids(&table.hstring(), &table.object());

        // Create empty map
        let map =
            create_map_from_values(&[], &table.hstring(), &table.object(), iids.clone()).unwrap();

        // QI to IMap
        let mut map_ptr = std::ptr::null_mut();
        unsafe { map.query(&iids.map, &mut map_ptr) }.ok().unwrap();
        assert!(!map_ptr.is_null());

        // Get size (should be 0)
        let vtbl = unsafe { *(map_ptr as *const *const MapVtbl) };
        let mut size: u32 = 0;
        unsafe { ((*vtbl).get_size)(map_ptr, &mut size) };
        assert_eq!(size, 0);

        let _ = unsafe { IUnknown::from_raw(map_ptr) };
    }

    #[test]
    fn test_map_iid_computation() {
        let table = MetadataTable::new();
        let iids = table.map_iids(&table.hstring(), &table.object());

        // All IIDs should be non-zero
        assert_ne!(iids.iterable, GUID::zeroed());
        assert_ne!(iids.map, GUID::zeroed());
        assert_ne!(iids.map_view, GUID::zeroed());
        assert_ne!(iids.kvp, GUID::zeroed());
        assert_ne!(iids.iterator, GUID::zeroed());

        // All should be different
        assert_ne!(iids.map, iids.map_view);
        assert_ne!(iids.map, iids.kvp);
        assert_ne!(iids.kvp, iids.iterator);
    }

    #[test]
    fn test_object_keys_compare_boxed_strings_by_value() {
        crate::test_apartment::initialize_mta();
        let table = MetadataTable::new();
        let iids = table.map_iids(&table.object(), &table.i32_type());
        let first =
            windows::Foundation::PropertyValue::CreateString(windows_core::h!("same")).unwrap();
        let second =
            windows::Foundation::PropertyValue::CreateString(windows_core::h!("same")).unwrap();
        let raw_map = create_map_from_values(
            &[(
                crate::WinRTValue::object(first.cast().unwrap()),
                crate::WinRTValue::I32(1),
            )],
            &table.object(),
            &table.i32_type(),
            iids.clone(),
        )
        .unwrap();
        let map: windows_collections::IMap<windows_core::IInspectable, i32> =
            raw_map.cast().unwrap();
        assert!(map.HasKey(&second).unwrap());
        assert_eq!(map.Lookup(&second).unwrap(), 1);
    }

    #[test]
    fn test_unsafe_create_map_uses_raw_pointer_identity_without_qi() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        #[repr(C)]
        struct NoQiCom {
            vtable: *const IInspectableVtbl,
            ref_count: windows_core::imp::RefCount,
            qi_calls: Arc<AtomicUsize>,
        }
        impl NoQiCom {
            const VTBL: IInspectableVtbl = IInspectableVtbl {
                base: windows_core::IUnknown_Vtbl {
                    QueryInterface: Self::qi,
                    AddRef: Self::add_ref,
                    Release: Self::release,
                },
                get_iids: Self::get_iids_n,
                get_runtime_class_name: Self::get_runtime_class_name_n,
                get_trust_level: Self::get_trust_level_n,
            };
            inspectable_stubs!(n);
            fn create(qi_calls: Arc<AtomicUsize>) -> IUnknown {
                let raw = Box::into_raw(Box::new(Self {
                    vtable: &Self::VTBL,
                    ref_count: windows_core::imp::RefCount::new(1),
                    qi_calls,
                }));
                unsafe { IUnknown::from_raw(raw.cast::<c_void>()) }
            }
            unsafe extern "system" fn qi(
                this: *mut c_void,
                _: *const GUID,
                ppv: *mut *mut c_void,
            ) -> HRESULT {
                if !ppv.is_null() {
                    *ppv = std::ptr::null_mut();
                }
                if !this.is_null() {
                    (&*(this as *const Self))
                        .qi_calls
                        .fetch_add(1, Ordering::SeqCst);
                }
                crate::com_helpers::E_NOINTERFACE
            }
            unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
                (&*(this as *const Self)).ref_count.add_ref()
            }
            unsafe extern "system" fn release(this: *mut c_void) -> u32 {
                let rem = (&*(this as *const Self)).ref_count.release();
                if rem == 0 {
                    drop(Box::from_raw(this as *mut Self));
                }
                rem
            }
        }

        crate::test_apartment::initialize_mta();
        let table = MetadataTable::new();
        let iids = table.map_iids(&table.object(), &table.object());
        let qi_calls = Arc::new(AtomicUsize::new(0));
        let k1 = NoQiCom::create(qi_calls.clone());
        let v1 = NoQiCom::create(qi_calls.clone());
        let k2 = NoQiCom::create(qi_calls.clone());

        let raw_map = unsafe { create_map(vec![(k1.clone(), v1.clone())], iids.clone()) };
        let mut map_ptr = std::ptr::null_mut();
        unsafe { raw_map.query(&iids.map, &mut map_ptr) }
            .ok()
            .unwrap();
        let map_guard = unsafe { IUnknown::from_raw(map_ptr) };
        let map_vtbl = unsafe { &**(map_ptr as *const *const MapVtbl) };

        let mut has = false;
        assert_eq!(
            unsafe { (map_vtbl.has_key)(map_ptr, k1.as_raw(), &mut has) },
            S_OK
        );
        assert!(has);
        assert_eq!(
            unsafe { (map_vtbl.has_key)(map_ptr, k2.as_raw(), &mut has) },
            S_OK
        );
        assert!(!has);

        // Distinct boxed strings do NOT match under raw-pointer `unsafe create_map`.
        let s1: IUnknown =
            windows::Foundation::PropertyValue::CreateString(windows_core::h!("raw"))
                .unwrap()
                .cast()
                .unwrap();
        let s2: IUnknown =
            windows::Foundation::PropertyValue::CreateString(windows_core::h!("raw"))
                .unwrap()
                .cast()
                .unwrap();
        let mut replaced = true;
        assert_eq!(
            unsafe { (map_vtbl.insert)(map_ptr, s1.as_raw(), v1.as_raw(), &mut replaced) },
            S_OK
        );
        assert!(!replaced);
        assert_eq!(
            unsafe { (map_vtbl.has_key)(map_ptr, s2.as_raw(), &mut has) },
            S_OK
        );
        assert!(!has);
        assert_eq!(unsafe { (map_vtbl.remove)(map_ptr, k1.as_raw()) }, S_OK);
        assert_eq!(qi_calls.load(Ordering::SeqCst), 0);
        drop((map_guard, raw_map, k1, v1, k2, s1, s2));
    }

    #[test]
    fn test_key_value_pair() {
        crate::test_apartment::initialize_mta();

        let table = MetadataTable::new();
        let iids = table.map_iids(&table.hstring(), &table.object());
        let key_spec = ElementPlan::new(&table.hstring()).unwrap().spec().clone();
        let value_spec = ElementPlan::new(&table.object()).unwrap().spec().clone();

        let uri =
            windows::Foundation::Uri::CreateUri(windows_core::h!("https://example.com")).unwrap();
        let key = windows_core::HSTRING::from("mykey");
        let key_raw: *mut c_void = unsafe { std::mem::transmute(key) };
        let val: IUnknown = uri.cast().unwrap();

        let kvp = SingleThreadedKeyValuePair::create(
            OwnedElement::word(key_raw as usize, key_spec),
            OwnedElement::word(val.into_raw() as usize, value_spec),
            iids.kvp,
        );

        // QI for IKeyValuePair
        let mut kvp_ptr = std::ptr::null_mut();
        unsafe { kvp.query(&iids.kvp, &mut kvp_ptr) }.ok().unwrap();
        assert!(!kvp_ptr.is_null());

        // Get key and value
        let vtbl = unsafe { *(kvp_ptr as *const *const KeyValuePairVtbl) };
        let mut key_ptr: *mut c_void = std::ptr::null_mut();
        let mut val_ptr: *mut c_void = std::ptr::null_mut();
        unsafe { ((*vtbl).get_key)(kvp_ptr, &mut key_ptr) };
        unsafe { ((*vtbl).get_value)(kvp_ptr, &mut val_ptr) };
        assert!(!key_ptr.is_null());
        assert!(!val_ptr.is_null());

        let key: windows_core::HSTRING = unsafe { std::mem::transmute(key_ptr) };
        assert_eq!(key, "mykey");
        let _ = unsafe { IUnknown::from_raw(val_ptr) };
        let _ = unsafe { IUnknown::from_raw(kvp_ptr) };
    }

    #[test]
    fn single_threaded_map_hash_index_large_hstring_and_scalar_preserve_order() {
        use windows_collections::{IMap, IMapView};
        use windows_core::HSTRING;

        crate::test_apartment::initialize_mta();
        let table = MetadataTable::new();

        // 1. IMap<HSTRING, i32> with 80 entries (> 64): exercise threshold crossing,
        //    rehashing, lookup, replacement, GetView snapshot, tail/middle/head removal,
        //    re-insertion, exact iteration order, and down-transition <= 16.
        let iids = table.map_iids(&table.hstring(), &table.i32_type());
        let raw_map =
            create_map_from_values(&[], &table.hstring(), &table.i32_type(), iids.clone()).unwrap();
        let map_obj = unsafe { &*(raw_map.as_raw() as *const SingleThreadedMap) };
        let map: IMap<HSTRING, i32> = raw_map.cast().unwrap();

        let mut expected: Vec<(String, i32)> = Vec::new();
        for i in 0..80 {
            let k = if i == 0 {
                String::new()
            } else {
                format!("key-{i:03}")
            };
            let v = i * 10;
            let replaced = map.Insert(&HSTRING::from(&k), v).unwrap();
            assert!(!replaced);
            expected.push((k, v));
            let has_index = map_obj.entries.lock().unwrap().key_index.is_some();
            assert_eq!(has_index, (i + 1) as usize > HASH_INDEX_THRESHOLD);
        }
        assert_eq!(map.Size().unwrap(), 80);

        for (k, v) in &expected {
            assert!(map.HasKey(&HSTRING::from(k)).unwrap());
            assert_eq!(map.Lookup(&HSTRING::from(k)).unwrap(), *v);
        }
        assert!(!map.HasKey(&HSTRING::from("missing-key")).unwrap());
        assert!(map.Lookup(&HSTRING::from("missing-key")).is_err());

        // Replace an existing entry in the middle: value updates, position MUST NOT move.
        assert!(map.Insert(&HSTRING::from("key-040"), 9999).unwrap());
        expected[40].1 = 9999;
        assert_eq!(map.Lookup(&HSTRING::from("key-040")).unwrap(), 9999);

        // Snapshot via GetView inherits the hash index and stays isolated from later mutations.
        let view: IMapView<HSTRING, i32> = map.GetView().unwrap();
        assert_eq!(view.Size().unwrap(), 80);
        assert_eq!(view.Lookup(&HSTRING::from("key-040")).unwrap(), 9999);
        assert_eq!(view.Lookup(&HSTRING::from("")).unwrap(), 0);
        assert_eq!(view.Lookup(&HSTRING::from("key-079")).unwrap(), 790);

        // Remove tail (exercises O(1) backward-shift deletion), middle, and head entries.
        map.Remove(&HSTRING::from("key-079")).unwrap();
        expected.pop();
        map.Remove(&HSTRING::from("key-025")).unwrap();
        expected.remove(25);
        map.Remove(&HSTRING::from("")).unwrap();
        expected.remove(0);

        // Re-inserting a removed key appends at the end.
        assert!(!map.Insert(&HSTRING::from("key-025"), 2525).unwrap());
        expected.push(("key-025".into(), 2525));

        assert_eq!(map.Size().unwrap(), expected.len() as u32);
        for (k, v) in &expected {
            assert_eq!(map.Lookup(&HSTRING::from(k)).unwrap(), *v);
        }
        assert!(!map.HasKey(&HSTRING::from("key-079")).unwrap());
        assert!(!map.HasKey(&HSTRING::from("")).unwrap());

        // Exact iteration order must match insertion order.
        let iterated: Vec<(String, i32)> = map
            .clone()
            .into_iter()
            .map(|pair| (pair.Key().unwrap().to_string(), pair.Value().unwrap()))
            .collect();
        assert_eq!(iterated, expected);

        // Snapshot view still has all original 80 entries intact.
        assert_eq!(view.Size().unwrap(), 80);
        assert!(view.HasKey(&HSTRING::from("key-079")).unwrap());
        assert!(view.HasKey(&HSTRING::from("")).unwrap());

        // Removing down to <= 16 drops the hash index cleanly while preserving lookups.
        while expected.len() > HASH_INDEX_THRESHOLD {
            let (k, _) = expected.pop().unwrap();
            map.Remove(&HSTRING::from(&k)).unwrap();
        }
        assert!(map_obj.entries.lock().unwrap().key_index.is_none());
        for (k, v) in &expected {
            assert_eq!(map.Lookup(&HSTRING::from(k)).unwrap(), *v);
        }
        map.Clear().unwrap();
        assert_eq!(map.Size().unwrap(), 0);
        assert!(map_obj.entries.lock().unwrap().key_index.is_none());

        // 2. Constructor with > 64 scalar i32 keys including duplicates (last value wins at first pos).
        let int_iids = table.map_iids(&table.i32_type(), &table.i32_type());
        let mut pairs: Vec<(crate::WinRTValue, crate::WinRTValue)> = (0..70)
            .map(|i| (crate::WinRTValue::I32(i * 3), crate::WinRTValue::I32(i)))
            .collect();
        pairs.push((crate::WinRTValue::I32(30), crate::WinRTValue::I32(777)));
        let int_raw =
            create_map_from_values(&pairs, &table.i32_type(), &table.i32_type(), int_iids).unwrap();
        let int_map: IMap<i32, i32> = int_raw.cast().unwrap();
        assert_eq!(int_map.Size().unwrap(), 70);
        assert_eq!(int_map.Lookup(30).unwrap(), 777);
        let int_iter: Vec<(i32, i32)> = int_map
            .into_iter()
            .map(|p| (p.Key().unwrap(), p.Value().unwrap()))
            .collect();
        assert_eq!(int_iter[10], (30, 777));
        assert_eq!(int_iter[69], (207, 69));

        // 3. Constructor with > 64 f64 keys: -0.0 == +0.0 coalescing and NaN != NaN!
        let f64_iids = table.map_iids(&table.f64_type(), &table.i32_type());
        let mut fpairs: Vec<(crate::WinRTValue, crate::WinRTValue)> = (1..=65)
            .map(|i| {
                (
                    crate::WinRTValue::F64(f64::from(i)),
                    crate::WinRTValue::I32(i),
                )
            })
            .collect();
        fpairs.push((crate::WinRTValue::F64(0.0), crate::WinRTValue::I32(100)));
        fpairs.push((crate::WinRTValue::F64(-0.0), crate::WinRTValue::I32(200)));
        fpairs.push((
            crate::WinRTValue::F64(f64::NAN),
            crate::WinRTValue::I32(300),
        ));
        let f64_raw =
            create_map_from_values(&fpairs, &table.f64_type(), &table.i32_type(), f64_iids)
                .unwrap();
        let f64_map: IMap<f64, i32> = f64_raw.cast().unwrap();
        assert_eq!(f64_map.Size().unwrap(), 67);
        assert_eq!(f64_map.Lookup(0.0).unwrap(), 200);
        assert_eq!(f64_map.Lookup(-0.0).unwrap(), 200);
        assert!(!f64_map.HasKey(f64::NAN).unwrap());
    }

    #[test]
    fn test_map_vtables_reject_null_pointers_with_e_pointer() {
        use crate::com_helpers::E_NOINTERFACE;

        crate::test_apartment::initialize_mta();
        let table = MetadataTable::new();
        let iids = table.map_iids(&table.i32_type(), &table.i32_type());
        let raw_map = create_map_from_values(
            &[(crate::WinRTValue::I32(1), crate::WinRTValue::I32(100))],
            &table.i32_type(),
            &table.i32_type(),
            iids.clone(),
        )
        .unwrap();

        unsafe fn check_inspectable_and_iunknown(ptr: *mut c_void, base: &IInspectableVtbl) {
            let sentinel = 0x1usize as *mut c_void;
            let bogus_iid = GUID::from_u128(0x11121314_1516_1718_191a_1b1c1d1e1f20);

            assert_eq!(
                (base.base.QueryInterface)(ptr, &IUnknown::IID, std::ptr::null_mut()),
                E_POINTER
            );
            let mut out = sentinel;
            assert_eq!(
                (base.base.QueryInterface)(ptr, std::ptr::null(), &mut out),
                E_POINTER
            );
            assert!(out.is_null());
            out = sentinel;
            assert_eq!(
                (base.base.QueryInterface)(std::ptr::null_mut(), &IUnknown::IID, &mut out),
                E_POINTER
            );
            assert!(out.is_null());
            out = sentinel;
            assert_eq!(
                (base.base.QueryInterface)(ptr, &bogus_iid, &mut out),
                E_NOINTERFACE
            );
            assert!(out.is_null());

            assert_eq!((base.base.AddRef)(std::ptr::null_mut()), 0);
            assert_eq!((base.base.Release)(std::ptr::null_mut()), 0);

            let mut count = 0u32;
            let mut iids_out = sentinel.cast::<GUID>();
            assert_eq!(
                (base.get_iids)(std::ptr::null_mut(), &mut count, &mut iids_out),
                E_POINTER
            );
            assert_eq!(
                (base.get_iids)(ptr, std::ptr::null_mut(), &mut iids_out),
                E_POINTER
            );
            assert_eq!(
                (base.get_iids)(ptr, &mut count, std::ptr::null_mut()),
                E_POINTER
            );

            let mut name_out = sentinel;
            assert_eq!(
                (base.get_runtime_class_name)(std::ptr::null_mut(), &mut name_out),
                E_POINTER
            );
            assert_eq!(
                (base.get_runtime_class_name)(ptr, std::ptr::null_mut()),
                E_POINTER
            );

            let mut level = 0i32;
            assert_eq!(
                (base.get_trust_level)(std::ptr::null_mut(), &mut level),
                E_POINTER
            );
            assert_eq!((base.get_trust_level)(ptr, std::ptr::null_mut()), E_POINTER);
        }

        // 1. IIterable on SingleThreadedMap
        let iter_ptr = raw_map.as_raw();
        let iter_vtbl = unsafe { &**(iter_ptr as *const *const IterableVtbl) };
        unsafe { check_inspectable_and_iunknown(iter_ptr, &iter_vtbl.base) };
        let mut out_ptr = std::ptr::null_mut();
        assert_eq!(
            unsafe { (iter_vtbl.first)(std::ptr::null_mut(), &mut out_ptr) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (iter_vtbl.first)(iter_ptr, std::ptr::null_mut()) },
            E_POINTER
        );

        // 2. IMap on SingleThreadedMap
        let mut map_ptr = std::ptr::null_mut();
        unsafe { raw_map.query(&iids.map, &mut map_ptr) }
            .ok()
            .unwrap();
        let map_guard = unsafe { IUnknown::from_raw(map_ptr) };
        let map_vtbl = unsafe { &**(map_ptr as *const *const MapVtbl) };
        unsafe { check_inspectable_and_iunknown(map_ptr, &map_vtbl.base) };
        let mut size = 0u32;
        let mut has = false;
        let mut replaced = false;
        let key1 = 1usize as *mut c_void;
        let val2 = 2usize as *mut c_void;
        assert_eq!(
            unsafe { (map_vtbl.lookup)(std::ptr::null_mut(), key1, &mut out_ptr) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (map_vtbl.lookup)(map_ptr, key1, std::ptr::null_mut()) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (map_vtbl.get_size)(std::ptr::null_mut(), &mut size) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (map_vtbl.get_size)(map_ptr, std::ptr::null_mut()) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (map_vtbl.has_key)(std::ptr::null_mut(), key1, &mut has) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (map_vtbl.has_key)(map_ptr, key1, std::ptr::null_mut()) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (map_vtbl.get_view)(std::ptr::null_mut(), &mut out_ptr) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (map_vtbl.get_view)(map_ptr, std::ptr::null_mut()) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (map_vtbl.insert)(std::ptr::null_mut(), key1, val2, &mut replaced) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (map_vtbl.insert)(map_ptr, key1, val2, std::ptr::null_mut()) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (map_vtbl.remove)(std::ptr::null_mut(), key1) },
            E_POINTER
        );
        assert_eq!(unsafe { (map_vtbl.clear)(std::ptr::null_mut()) }, E_POINTER);
        // Verify map state was not mutated by failed null-pointer calls.
        assert_eq!(unsafe { (map_vtbl.get_size)(map_ptr, &mut size) }, S_OK);
        assert_eq!(size, 1);

        // 3. SingleThreadedMapView (IMapView + IIterable)
        let mut view_ptr = std::ptr::null_mut();
        assert_eq!(unsafe { (map_vtbl.get_view)(map_ptr, &mut view_ptr) }, S_OK);
        let view_guard = unsafe { IUnknown::from_raw(view_ptr) };
        let view_vtbl = unsafe { &**(view_ptr as *const *const MapViewVtbl) };
        unsafe { check_inspectable_and_iunknown(view_ptr, &view_vtbl.base) };
        let mut first_half = std::ptr::null_mut();
        let mut second_half = std::ptr::null_mut();
        assert_eq!(
            unsafe { (view_vtbl.lookup)(std::ptr::null_mut(), key1, &mut out_ptr) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (view_vtbl.lookup)(view_ptr, key1, std::ptr::null_mut()) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (view_vtbl.get_size)(std::ptr::null_mut(), &mut size) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (view_vtbl.get_size)(view_ptr, std::ptr::null_mut()) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (view_vtbl.has_key)(std::ptr::null_mut(), key1, &mut has) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (view_vtbl.has_key)(view_ptr, key1, std::ptr::null_mut()) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (view_vtbl.split)(std::ptr::null_mut(), &mut first_half, &mut second_half) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (view_vtbl.split)(view_ptr, std::ptr::null_mut(), &mut second_half) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (view_vtbl.split)(view_ptr, &mut first_half, std::ptr::null_mut()) },
            E_POINTER
        );

        let mut view_iter_ptr = std::ptr::null_mut();
        unsafe { view_guard.query(&iids.iterable, &mut view_iter_ptr) }
            .ok()
            .unwrap();
        let view_iter_guard = unsafe { IUnknown::from_raw(view_iter_ptr) };
        let view_iter_vtbl = unsafe { &**(view_iter_ptr as *const *const IterableVtbl) };
        unsafe { check_inspectable_and_iunknown(view_iter_ptr, &view_iter_vtbl.base) };
        assert_eq!(
            unsafe { (view_iter_vtbl.first)(std::ptr::null_mut(), &mut out_ptr) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (view_iter_vtbl.first)(view_iter_ptr, std::ptr::null_mut()) },
            E_POINTER
        );

        // 4. SingleThreadedKeyValuePair
        let key_spec = ElementPlan::new(&table.i32_type()).unwrap().spec().clone();
        let kvp = SingleThreadedKeyValuePair::create(
            OwnedElement::word(1, key_spec.clone()),
            OwnedElement::word(100, key_spec),
            iids.kvp,
        );
        let kvp_ptr = kvp.as_raw();
        let kvp_vtbl = unsafe { &**(kvp_ptr as *const *const KeyValuePairVtbl) };
        unsafe { check_inspectable_and_iunknown(kvp_ptr, &kvp_vtbl.base) };
        assert_eq!(
            unsafe { (kvp_vtbl.get_key)(std::ptr::null_mut(), &mut out_ptr) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (kvp_vtbl.get_key)(kvp_ptr, std::ptr::null_mut()) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (kvp_vtbl.get_value)(std::ptr::null_mut(), &mut out_ptr) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (kvp_vtbl.get_value)(kvp_ptr, std::ptr::null_mut()) },
            E_POINTER
        );

        // 5. Libffi by-value dispatch paths (IMap<f64, i32> + IMapView<f64, i32>)
        let f64_iids = table.map_iids(&table.f64_type(), &table.i32_type());
        let f64_raw = create_map_from_values(
            &[(crate::WinRTValue::F64(1.25), crate::WinRTValue::I32(42))],
            &table.f64_type(),
            &table.i32_type(),
            f64_iids.clone(),
        )
        .unwrap();
        let mut f64_map_ptr = std::ptr::null_mut();
        unsafe { f64_raw.query(&f64_iids.map, &mut f64_map_ptr) }
            .ok()
            .unwrap();
        let f64_map_guard = unsafe { IUnknown::from_raw(f64_map_ptr) };
        let f64_map_vtbl = unsafe { &**(f64_map_ptr as *const *const MapVtbl) };
        let f64_lookup: unsafe extern "system" fn(*mut c_void, f64, *mut i32) -> HRESULT =
            unsafe { std::mem::transmute(f64_map_vtbl.lookup) };
        let f64_has_key: unsafe extern "system" fn(*mut c_void, f64, *mut bool) -> HRESULT =
            unsafe { std::mem::transmute(f64_map_vtbl.has_key) };
        let f64_insert: unsafe extern "system" fn(*mut c_void, f64, i32, *mut bool) -> HRESULT =
            unsafe { std::mem::transmute(f64_map_vtbl.insert) };
        let f64_remove: unsafe extern "system" fn(*mut c_void, f64) -> HRESULT =
            unsafe { std::mem::transmute(f64_map_vtbl.remove) };
        let mut val_out = 0i32;
        assert_eq!(
            unsafe { f64_lookup(std::ptr::null_mut(), 1.25, &mut val_out) },
            E_POINTER
        );
        assert_eq!(
            unsafe { f64_lookup(f64_map_ptr, 1.25, std::ptr::null_mut()) },
            E_POINTER
        );
        assert_eq!(
            unsafe { f64_has_key(std::ptr::null_mut(), 1.25, &mut has) },
            E_POINTER
        );
        assert_eq!(
            unsafe { f64_has_key(f64_map_ptr, 1.25, std::ptr::null_mut()) },
            E_POINTER
        );
        assert_eq!(
            unsafe { f64_insert(std::ptr::null_mut(), 1.25, 9, &mut replaced) },
            E_POINTER
        );
        assert_eq!(
            unsafe { f64_insert(f64_map_ptr, 1.25, 9, std::ptr::null_mut()) },
            E_POINTER
        );
        assert_eq!(unsafe { f64_remove(std::ptr::null_mut(), 1.25) }, E_POINTER);

        let k_f64 = 1.25f64;
        let v_i32 = 9i32;
        assert_eq!(
            unsafe {
                SingleThreadedMap::insert_from_libffi(
                    std::ptr::null_mut(),
                    (&k_f64 as *const f64).cast(),
                    (&v_i32 as *const i32).cast(),
                    &mut replaced,
                )
            },
            E_POINTER
        );
        assert_eq!(
            unsafe {
                SingleThreadedMap::insert_from_libffi(
                    f64_map_ptr,
                    std::ptr::null(),
                    (&v_i32 as *const i32).cast(),
                    &mut replaced,
                )
            },
            E_POINTER
        );
        assert_eq!(
            unsafe {
                SingleThreadedMap::insert_from_libffi(
                    f64_map_ptr,
                    (&k_f64 as *const f64).cast(),
                    std::ptr::null(),
                    &mut replaced,
                )
            },
            E_POINTER
        );
        assert_eq!(
            unsafe {
                SingleThreadedMap::insert_from_libffi(
                    f64_map_ptr,
                    (&k_f64 as *const f64).cast(),
                    (&v_i32 as *const i32).cast(),
                    std::ptr::null_mut(),
                )
            },
            E_POINTER
        );

        let mut f64_view_ptr = std::ptr::null_mut();
        assert_eq!(
            unsafe { (f64_map_vtbl.get_view)(f64_map_ptr, &mut f64_view_ptr) },
            S_OK
        );
        let f64_view_guard = unsafe { IUnknown::from_raw(f64_view_ptr) };
        let f64_view_vtbl = unsafe { &**(f64_view_ptr as *const *const MapViewVtbl) };
        let f64_view_lookup: unsafe extern "system" fn(*mut c_void, f64, *mut i32) -> HRESULT =
            unsafe { std::mem::transmute(f64_view_vtbl.lookup) };
        let f64_view_has_key: unsafe extern "system" fn(*mut c_void, f64, *mut bool) -> HRESULT =
            unsafe { std::mem::transmute(f64_view_vtbl.has_key) };
        assert_eq!(
            unsafe { f64_view_lookup(std::ptr::null_mut(), 1.25, &mut val_out) },
            E_POINTER
        );
        assert_eq!(
            unsafe { f64_view_lookup(f64_view_ptr, 1.25, std::ptr::null_mut()) },
            E_POINTER
        );
        assert_eq!(
            unsafe { f64_view_has_key(std::ptr::null_mut(), 1.25, &mut has) },
            E_POINTER
        );
        assert_eq!(
            unsafe { f64_view_has_key(f64_view_ptr, 1.25, std::ptr::null_mut()) },
            E_POINTER
        );

        drop((
            f64_view_guard,
            f64_map_guard,
            view_iter_guard,
            view_guard,
            map_guard,
        ));
    }

    #[test]
    fn test_object_map_canonical_iunknown_and_large_boxed_string_keys_stay_consistent() {
        use windows::Foundation::{IStringable, PropertyValue, Uri};
        use windows_collections::{IMap, IMapView};
        use windows_core::{HSTRING, IInspectable};

        crate::test_apartment::initialize_mta();
        let table = MetadataTable::new();
        let iids = table.map_iids(&table.object(), &table.i32_type());
        let raw_map =
            create_map_from_values(&[], &table.object(), &table.i32_type(), iids.clone()).unwrap();
        let map_obj = unsafe { &*(raw_map.as_raw() as *const SingleThreadedMap) };

        let mut map_ptr = std::ptr::null_mut();
        unsafe { raw_map.query(&iids.map, &mut map_ptr) }
            .ok()
            .unwrap();
        let map_guard = unsafe { IUnknown::from_raw(map_ptr) };
        let map_vtbl = unsafe { &**(map_ptr as *const *const MapVtbl) };
        let map: IMap<IInspectable, i32> = raw_map.cast().unwrap();

        // Insert > HASH_INDEX_THRESHOLD (40) boxed string keys + one Uri key.
        const BOXED_COUNT: i32 = 40;
        assert!(BOXED_COUNT as usize > HASH_INDEX_THRESHOLD);
        for i in 0..BOXED_COUNT {
            let key = PropertyValue::CreateString(&HSTRING::from(format!("res-{i:03}"))).unwrap();
            assert!(!map.Insert(&key, i * 10).unwrap());
        }

        let uri = Uri::CreateUri(windows_core::h!("https://example.com/map-id")).unwrap();
        let uri_stringable: IStringable = uri.cast().unwrap();
        assert_ne!(uri.as_raw(), uri_stringable.as_raw());
        let uri_inspectable: IInspectable = uri.cast().unwrap();
        assert!(!map.Insert(&uri_inspectable, 999).unwrap());
        assert_eq!(map.Size().unwrap(), (BOXED_COUNT + 1) as u32);

        // Invariant: Object keys MUST NOT activate MapKeyIndex even past HASH_INDEX_THRESHOLD.
        assert!(map_obj.entries.lock().unwrap().key_index.is_none());

        // Distinct boxed string instances match across HasKey, Lookup, Insert (replace), GetView.
        for i in 0..BOXED_COUNT {
            let fresh_key =
                PropertyValue::CreateString(&HSTRING::from(format!("res-{i:03}"))).unwrap();
            assert!(map.HasKey(&fresh_key).unwrap());
            assert_eq!(map.Lookup(&fresh_key).unwrap(), i * 10);
        }
        let replace_key = PropertyValue::CreateString(windows_core::h!("res-025")).unwrap();
        assert!(map.Insert(&replace_key, 25_000).unwrap());
        assert_eq!(map.Size().unwrap(), (BOXED_COUNT + 1) as u32);
        let check_key = PropertyValue::CreateString(windows_core::h!("res-025")).unwrap();
        assert_eq!(map.Lookup(&check_key).unwrap(), 25_000);

        // Canonical COM IUnknown identity via raw ABI with distinct IStringable interface pointer.
        let mut has = false;
        let mut looked_up = 0i32;
        let mut replaced = false;
        assert_eq!(
            unsafe { (map_vtbl.has_key)(map_ptr, uri_stringable.as_raw(), &mut has) },
            S_OK
        );
        assert!(has);
        assert_eq!(
            unsafe {
                (map_vtbl.lookup)(
                    map_ptr,
                    uri_stringable.as_raw(),
                    (&mut looked_up as *mut i32).cast(),
                )
            },
            S_OK
        );
        assert_eq!(looked_up, 999);
        assert_eq!(
            unsafe {
                (map_vtbl.insert)(
                    map_ptr,
                    uri_stringable.as_raw(),
                    1234usize as *mut c_void,
                    &mut replaced,
                )
            },
            S_OK
        );
        assert!(replaced);
        assert_eq!(map.Size().unwrap(), (BOXED_COUNT + 1) as u32);
        assert_eq!(map.Lookup(&uri_inspectable).unwrap(), 1234);

        // Snapshot GetView matches both fresh boxed strings and distinct IStringable pointer.
        let view: IMapView<IInspectable, i32> = map.GetView().unwrap();
        assert_eq!(view.Size().unwrap(), (BOXED_COUNT + 1) as u32);
        let view_key = PropertyValue::CreateString(windows_core::h!("res-025")).unwrap();
        assert!(view.HasKey(&view_key).unwrap());
        assert_eq!(view.Lookup(&view_key).unwrap(), 25_000);

        let mut view_ptr = std::ptr::null_mut();
        assert_eq!(unsafe { (map_vtbl.get_view)(map_ptr, &mut view_ptr) }, S_OK);
        let view_guard = unsafe { IUnknown::from_raw(view_ptr) };
        let view_vtbl = unsafe { &**(view_ptr as *const *const MapViewVtbl) };
        has = false;
        looked_up = 0;
        assert_eq!(
            unsafe { (view_vtbl.has_key)(view_ptr, uri_stringable.as_raw(), &mut has) },
            S_OK
        );
        assert!(has);
        assert_eq!(
            unsafe {
                (view_vtbl.lookup)(
                    view_ptr,
                    uri_stringable.as_raw(),
                    (&mut looked_up as *mut i32).cast(),
                )
            },
            S_OK
        );
        assert_eq!(looked_up, 1234);

        // Remove using distinct boxed string and distinct IStringable interface pointer.
        let remove_str_key = PropertyValue::CreateString(windows_core::h!("res-025")).unwrap();
        map.Remove(&remove_str_key).unwrap();
        assert!(!map.HasKey(&check_key).unwrap());
        assert_eq!(
            unsafe { (map_vtbl.remove)(map_ptr, uri_stringable.as_raw()) },
            S_OK
        );
        assert!(!map.HasKey(&uri_inspectable).unwrap());
        assert_eq!(map.Size().unwrap(), (BOXED_COUNT - 1) as u32);

        // Snapshot view remains isolated and intact.
        assert_eq!(view.Size().unwrap(), (BOXED_COUNT + 1) as u32);
        assert!(view.HasKey(&check_key).unwrap());
        assert!(view.HasKey(&uri_inspectable).unwrap());

        drop((view_guard, map_guard));
    }

    #[test]
    fn test_reentrant_query_interface_never_deadlocks_object_map() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::time::Duration;

        #[repr(C)]
        struct ReentrantDualMapKey {
            vtable_primary: *const IInspectableVtbl,
            vtable_secondary: *const IInspectableVtbl,
            ref_count: windows_core::imp::RefCount,
            on_qi: Box<dyn Fn() + Send + Sync>,
        }

        impl ReentrantDualMapKey {
            const PRIMARY_VTBL: IInspectableVtbl = IInspectableVtbl {
                base: windows_core::IUnknown_Vtbl {
                    QueryInterface: Self::qi_primary,
                    AddRef: Self::add_ref_primary,
                    Release: Self::release_primary,
                },
                get_iids: Self::get_iids_p,
                get_runtime_class_name: Self::get_runtime_class_name_p,
                get_trust_level: Self::get_trust_level_p,
            };

            const SECONDARY_VTBL: IInspectableVtbl = IInspectableVtbl {
                base: windows_core::IUnknown_Vtbl {
                    QueryInterface: Self::qi_secondary,
                    AddRef: Self::add_ref_secondary,
                    Release: Self::release_secondary,
                },
                get_iids: Self::get_iids_s,
                get_runtime_class_name: Self::get_runtime_class_name_s,
                get_trust_level: Self::get_trust_level_s,
            };

            inspectable_stubs!(p, s);

            fn create(on_qi: impl Fn() + Send + Sync + 'static) -> (IUnknown, *mut c_void) {
                let raw = Box::into_raw(Box::new(Self {
                    vtable_primary: &Self::PRIMARY_VTBL,
                    vtable_secondary: &Self::SECONDARY_VTBL,
                    ref_count: windows_core::imp::RefCount::new(1),
                    on_qi: Box::new(on_qi),
                }));
                let primary = raw.cast::<c_void>();
                let secondary = unsafe { (raw as *const *const c_void).add(1) as *mut c_void };
                (unsafe { IUnknown::from_raw(primary) }, secondary)
            }

            unsafe fn qi_common(
                me: &Self,
                identity: *mut c_void,
                iid: *const GUID,
                ppv: *mut *mut c_void,
            ) -> HRESULT {
                if !ppv.is_null() {
                    *ppv = std::ptr::null_mut();
                }
                if iid.is_null() || ppv.is_null() {
                    return E_POINTER;
                }
                (me.on_qi)();
                let iid = &*iid;
                if *iid == IUnknown::IID || *iid == windows_core::IInspectable::IID {
                    me.ref_count.add_ref();
                    *ppv = identity;
                    S_OK
                } else {
                    crate::com_helpers::E_NOINTERFACE
                }
            }

            unsafe extern "system" fn qi_primary(
                this: *mut c_void,
                iid: *const GUID,
                ppv: *mut *mut c_void,
            ) -> HRESULT {
                let me = &*(this as *const Self);
                Self::qi_common(me, this, iid, ppv)
            }

            unsafe extern "system" fn add_ref_primary(this: *mut c_void) -> u32 {
                (&*(this as *const Self)).ref_count.add_ref()
            }

            unsafe extern "system" fn release_primary(this: *mut c_void) -> u32 {
                let me = &*(this as *const Self);
                let rem = me.ref_count.release();
                if rem == 0 {
                    drop(Box::from_raw(this as *mut Self));
                }
                rem
            }

            unsafe extern "system" fn qi_secondary(
                this: *mut c_void,
                iid: *const GUID,
                ppv: *mut *mut c_void,
            ) -> HRESULT {
                let base = (this as *const *const c_void).sub(1) as *mut Self;
                Self::qi_common(&*base, base.cast::<c_void>(), iid, ppv)
            }

            unsafe extern "system" fn add_ref_secondary(this: *mut c_void) -> u32 {
                let base = (this as *const *const c_void).sub(1) as *const Self;
                (&*base).ref_count.add_ref()
            }

            unsafe extern "system" fn release_secondary(this: *mut c_void) -> u32 {
                let base = (this as *const *const c_void).sub(1) as *mut Self;
                let rem = (&*base).ref_count.release();
                if rem == 0 {
                    drop(Box::from_raw(base));
                }
                rem
            }
        }

        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            crate::test_apartment::initialize_mta();
            let table = MetadataTable::new();
            let iids = table.map_iids(&table.object(), &table.i32_type());
            let raw_map =
                create_map_from_values(&[], &table.object(), &table.i32_type(), iids.clone())
                    .unwrap();
            let mut map_ptr = std::ptr::null_mut();
            unsafe { raw_map.query(&iids.map, &mut map_ptr) }
                .ok()
                .unwrap();
            let map_guard = unsafe { IUnknown::from_raw(map_ptr) };
            let map_vtbl = unsafe { &**(map_ptr as *const *const MapVtbl) };

            let map_addr = map_ptr as usize;
            let reentered = Arc::new(AtomicUsize::new(0));
            let in_reentry = Arc::new(AtomicBool::new(false));
            let reentered_cb = reentered.clone();
            let in_reentry_cb = in_reentry.clone();
            let (key_primary, key_secondary) = ReentrantDualMapKey::create(move || {
                if in_reentry_cb.swap(true, Ordering::SeqCst) {
                    return;
                }
                let p = map_addr as *mut c_void;
                let vt = unsafe { &**(p as *const *const MapVtbl) };
                let mut sz = u32::MAX;
                assert_eq!(unsafe { (vt.get_size)(p, &mut sz) }, S_OK);
                let mut has = true;
                assert_eq!(
                    unsafe { (vt.has_key)(p, std::ptr::null_mut(), &mut has) },
                    S_OK
                );
                reentered_cb.fetch_add(1, Ordering::SeqCst);
                in_reentry_cb.store(false, Ordering::SeqCst);
            });
            assert_ne!(key_primary.as_raw(), key_secondary);

            // Insert via primary pointer.
            let mut replaced = true;
            assert_eq!(
                unsafe {
                    (map_vtbl.insert)(
                        map_ptr,
                        key_primary.as_raw(),
                        10usize as *mut c_void,
                        &mut replaced,
                    )
                },
                S_OK
            );
            assert!(!replaced);

            // HasKey via secondary pointer triggers reentrant QI without deadlocking.
            let mut has = false;
            assert_eq!(
                unsafe { (map_vtbl.has_key)(map_ptr, key_secondary, &mut has) },
                S_OK
            );
            assert!(has);
            let after_has_key = reentered.load(Ordering::SeqCst);
            assert!(after_has_key > 0);

            // Lookup via secondary pointer triggers reentrant QI and returns 10.
            let mut value_out = 0i32;
            assert_eq!(
                unsafe {
                    (map_vtbl.lookup)(map_ptr, key_secondary, (&mut value_out as *mut i32).cast())
                },
                S_OK
            );
            assert_eq!(value_out, 10);
            let after_lookup = reentered.load(Ordering::SeqCst);
            assert!(after_lookup > after_has_key);

            // Insert replacement via secondary pointer triggers reentrant QI and updates value.
            replaced = false;
            assert_eq!(
                unsafe {
                    (map_vtbl.insert)(
                        map_ptr,
                        key_secondary,
                        20usize as *mut c_void,
                        &mut replaced,
                    )
                },
                S_OK
            );
            assert!(replaced);
            let after_replace = reentered.load(Ordering::SeqCst);
            assert!(after_replace > after_lookup);

            let mut size = u32::MAX;
            assert_eq!(unsafe { (map_vtbl.get_size)(map_ptr, &mut size) }, S_OK);
            assert_eq!(size, 1);

            // Snapshot GetView lookup via secondary pointer succeeds without deadlock.
            let mut view_ptr = std::ptr::null_mut();
            assert_eq!(unsafe { (map_vtbl.get_view)(map_ptr, &mut view_ptr) }, S_OK);
            let view_guard = unsafe { IUnknown::from_raw(view_ptr) };
            let view_vtbl = unsafe { &**(view_ptr as *const *const MapViewVtbl) };
            value_out = 0;
            assert_eq!(
                unsafe {
                    (view_vtbl.lookup)(view_ptr, key_secondary, (&mut value_out as *mut i32).cast())
                },
                S_OK
            );
            assert_eq!(value_out, 20);

            // Remove via secondary pointer triggers reentrant QI and removes entry.
            assert_eq!(unsafe { (map_vtbl.remove)(map_ptr, key_secondary) }, S_OK);
            assert!(reentered.load(Ordering::SeqCst) > after_replace);
            assert_eq!(unsafe { (map_vtbl.get_size)(map_ptr, &mut size) }, S_OK);
            assert_eq!(size, 0);

            // Reentrant remove + insert during Insert and Lookup (anti-ABA):
            // Removing and freeing "stale-key" and inserting "fresh-key" from inside
            // QueryInterface must leave each entry with its own eagerly resolved identity.
            let stale_key =
                windows::Foundation::PropertyValue::CreateString(windows_core::h!("stale-key"))
                    .unwrap();
            replaced = true;
            assert_eq!(
                unsafe {
                    (map_vtbl.insert)(
                        map_ptr,
                        stale_key.as_raw(),
                        111usize as *mut c_void,
                        &mut replaced,
                    )
                },
                S_OK
            );
            assert!(!replaced);
            drop(stale_key); // Map holds the sole ref so Remove frees it.

            let mutated_on_insert = Arc::new(AtomicBool::new(false));
            let mutated_on_insert_cb = mutated_on_insert.clone();
            let (mut_key_primary, mut_key_secondary) = ReentrantDualMapKey::create(move || {
                if mutated_on_insert_cb.swap(true, Ordering::SeqCst) {
                    return;
                }
                let p = map_addr as *mut c_void;
                let vt = unsafe { &**(p as *const *const MapVtbl) };
                let rm =
                    windows::Foundation::PropertyValue::CreateString(windows_core::h!("stale-key"))
                        .unwrap();
                assert_eq!(unsafe { (vt.remove)(p, rm.as_raw()) }, S_OK);
                let fresh =
                    windows::Foundation::PropertyValue::CreateString(windows_core::h!("fresh-key"))
                        .unwrap();
                let mut inner_rep = true;
                assert_eq!(
                    unsafe {
                        (vt.insert)(p, fresh.as_raw(), 333usize as *mut c_void, &mut inner_rep)
                    },
                    S_OK
                );
                assert!(!inner_rep);
            });
            replaced = true;
            assert_eq!(
                unsafe {
                    (map_vtbl.insert)(
                        map_ptr,
                        mut_key_primary.as_raw(),
                        222usize as *mut c_void,
                        &mut replaced,
                    )
                },
                S_OK
            );
            assert!(!replaced);
            assert!(mutated_on_insert.load(Ordering::SeqCst));

            let check_stale =
                windows::Foundation::PropertyValue::CreateString(windows_core::h!("stale-key"))
                    .unwrap();
            let check_fresh =
                windows::Foundation::PropertyValue::CreateString(windows_core::h!("fresh-key"))
                    .unwrap();
            value_out = 0;
            assert_eq!(
                unsafe {
                    (map_vtbl.lookup)(
                        map_ptr,
                        check_stale.as_raw(),
                        (&mut value_out as *mut i32).cast(),
                    )
                },
                E_BOUNDS
            );
            assert_eq!(
                unsafe {
                    (map_vtbl.lookup)(
                        map_ptr,
                        check_fresh.as_raw(),
                        (&mut value_out as *mut i32).cast(),
                    )
                },
                S_OK
            );
            assert_eq!(value_out, 333);
            value_out = 0;
            assert_eq!(
                unsafe {
                    (map_vtbl.lookup)(
                        map_ptr,
                        mut_key_secondary,
                        (&mut value_out as *mut i32).cast(),
                    )
                },
                S_OK
            );
            assert_eq!(value_out, 222);

            // Reentrant mutation during Lookup: needle's QI updates the target entry's value
            // before Lookup acquires me.entries, and Lookup observes the post-mutation value.
            let mutated_on_lookup = Arc::new(AtomicBool::new(false));
            let mutated_on_lookup_cb = mutated_on_lookup.clone();
            let mut_target_addr = mut_key_primary.as_raw() as usize;
            let (lookup_mut_primary, lookup_mut_secondary) =
                ReentrantDualMapKey::create(move || {
                    if mutated_on_lookup_cb.swap(true, Ordering::SeqCst) {
                        return;
                    }
                    let p = map_addr as *mut c_void;
                    let vt = unsafe { &**(p as *const *const MapVtbl) };
                    let mut inner_rep = false;
                    assert_eq!(
                        unsafe {
                            (vt.insert)(
                                p,
                                mut_target_addr as *mut c_void,
                                444usize as *mut c_void,
                                &mut inner_rep,
                            )
                        },
                        S_OK
                    );
                    assert!(inner_rep);
                });
            value_out = 0;
            assert_eq!(
                unsafe {
                    (map_vtbl.lookup)(
                        map_ptr,
                        lookup_mut_secondary,
                        (&mut value_out as *mut i32).cast(),
                    )
                },
                E_BOUNDS
            );
            assert!(mutated_on_lookup.load(Ordering::SeqCst));
            assert_eq!(
                unsafe {
                    (map_vtbl.lookup)(
                        map_ptr,
                        mut_key_secondary,
                        (&mut value_out as *mut i32).cast(),
                    )
                },
                S_OK
            );
            assert_eq!(value_out, 444);

            drop((
                lookup_mut_primary,
                mut_key_primary,
                view_guard,
                key_primary,
                map_guard,
                raw_map,
            ));
            let _ = tx.send(());
        });

        rx.recv_timeout(Duration::from_secs(10))
            .expect("deadlock detected during reentrant QueryInterface on IMap");
        worker.join().expect("reentrancy worker panicked");
    }

    #[test]
    fn test_map_cached_identity_fast_path_avoids_qi_recursion() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        #[repr(C)]
        struct UnguardedMapKey {
            vtable: *const IInspectableVtbl,
            ref_count: windows_core::imp::RefCount,
            qi_calls: Arc<AtomicUsize>,
            map_ptr: AtomicUsize,
        }

        impl UnguardedMapKey {
            const VTBL: IInspectableVtbl = IInspectableVtbl {
                base: windows_core::IUnknown_Vtbl {
                    QueryInterface: Self::qi,
                    AddRef: Self::add_ref,
                    Release: Self::release,
                },
                get_iids: Self::get_iids_k,
                get_runtime_class_name: Self::get_runtime_class_name_k,
                get_trust_level: Self::get_trust_level_k,
            };
            inspectable_stubs!(k);

            fn create(qi_calls: Arc<AtomicUsize>) -> (IUnknown, *const Self) {
                let raw = Box::into_raw(Box::new(Self {
                    vtable: &Self::VTBL,
                    ref_count: windows_core::imp::RefCount::new(1),
                    qi_calls,
                    map_ptr: AtomicUsize::new(0),
                }));
                (unsafe { IUnknown::from_raw(raw.cast::<c_void>()) }, raw)
            }

            unsafe extern "system" fn qi(
                this: *mut c_void,
                iid: *const GUID,
                ppv: *mut *mut c_void,
            ) -> HRESULT {
                if !ppv.is_null() {
                    *ppv = std::ptr::null_mut();
                }
                if this.is_null() || iid.is_null() || ppv.is_null() {
                    return E_POINTER;
                }
                let me = &*(this as *const Self);
                me.qi_calls.fetch_add(1, Ordering::SeqCst);
                // Unguarded HasKey(self) + Lookup(self) inside QueryInterface.
                let mp = me.map_ptr.load(Ordering::SeqCst) as *mut c_void;
                if !mp.is_null() {
                    let vt = &**(mp as *const *const MapVtbl);
                    let mut has = false;
                    assert_eq!((vt.has_key)(mp, this, &mut has), S_OK);
                    assert!(has);
                    let mut val = 0i32;
                    assert_eq!((vt.lookup)(mp, this, (&mut val as *mut i32).cast()), S_OK);
                    assert_eq!(val, 99);
                }
                let iid = &*iid;
                if *iid == IUnknown::IID || *iid == windows_core::IInspectable::IID {
                    me.ref_count.add_ref();
                    *ppv = this;
                    S_OK
                } else {
                    crate::com_helpers::E_NOINTERFACE
                }
            }

            unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
                (&*(this as *const Self)).ref_count.add_ref()
            }

            unsafe extern "system" fn release(this: *mut c_void) -> u32 {
                let rem = (&*(this as *const Self)).ref_count.release();
                if rem == 0 {
                    drop(Box::from_raw(this as *mut Self));
                }
                rem
            }
        }

        crate::test_apartment::initialize_mta();
        let table = MetadataTable::new();
        let iids = table.map_iids(&table.object(), &table.i32_type());
        let raw_map =
            create_map_from_values(&[], &table.object(), &table.i32_type(), iids.clone()).unwrap();
        let mut map_ptr = std::ptr::null_mut();
        unsafe { raw_map.query(&iids.map, &mut map_ptr) }
            .ok()
            .unwrap();
        let map_guard = unsafe { IUnknown::from_raw(map_ptr) };
        let map_vtbl = unsafe { &**(map_ptr as *const *const MapVtbl) };

        let qi_calls = Arc::new(AtomicUsize::new(0));
        let (key, raw_key) = UnguardedMapKey::create(qi_calls.clone());

        let mut replaced = true;
        assert_eq!(
            unsafe {
                (map_vtbl.insert)(map_ptr, key.as_raw(), 77usize as *mut c_void, &mut replaced)
            },
            S_OK
        );
        assert!(!replaced);

        // Reset counter and verify HasKey / Lookup / Insert(replace) / GetView / Remove
        // on the stored key all execute with ZERO QueryInterface calls.
        qi_calls.store(0, Ordering::SeqCst);
        let mut has = false;
        assert_eq!(
            unsafe { (map_vtbl.has_key)(map_ptr, key.as_raw(), &mut has) },
            S_OK
        );
        assert!(has);
        let mut val = 0i32;
        assert_eq!(
            unsafe { (map_vtbl.lookup)(map_ptr, key.as_raw(), (&mut val as *mut i32).cast()) },
            S_OK
        );
        assert_eq!(val, 77);
        assert_eq!(
            unsafe {
                (map_vtbl.insert)(map_ptr, key.as_raw(), 88usize as *mut c_void, &mut replaced)
            },
            S_OK
        );
        assert!(replaced);

        let mut view_ptr = std::ptr::null_mut();
        assert_eq!(unsafe { (map_vtbl.get_view)(map_ptr, &mut view_ptr) }, S_OK);
        let view_guard = unsafe { IUnknown::from_raw(view_ptr) };
        let view_vtbl = unsafe { &**(view_ptr as *const *const MapViewVtbl) };
        has = false;
        val = 0;
        assert_eq!(
            unsafe { (view_vtbl.has_key)(view_ptr, key.as_raw(), &mut has) },
            S_OK
        );
        assert!(has);
        assert_eq!(
            unsafe { (view_vtbl.lookup)(view_ptr, key.as_raw(), (&mut val as *mut i32).cast()) },
            S_OK
        );
        assert_eq!(val, 88);

        assert_eq!(unsafe { (map_vtbl.remove)(map_ptr, key.as_raw()) }, S_OK);
        assert_eq!(qi_calls.load(Ordering::SeqCst), 0);

        // Re-insert with value 99, arm unguarded HasKey(self) + Lookup(self) inside QI,
        // and invoke QI directly: must complete with exactly 1 QI call and zero recursion.
        assert_eq!(
            unsafe {
                (map_vtbl.insert)(map_ptr, key.as_raw(), 99usize as *mut c_void, &mut replaced)
            },
            S_OK
        );
        assert!(!replaced);
        unsafe { (*raw_key).map_ptr.store(map_ptr as usize, Ordering::SeqCst) };
        qi_calls.store(0, Ordering::SeqCst);
        let mut unk_out = std::ptr::null_mut();
        assert_eq!(unsafe { key.query(&IUnknown::IID, &mut unk_out) }, S_OK);
        let _ = unsafe { IUnknown::from_raw(unk_out) };
        assert_eq!(qi_calls.load(Ordering::SeqCst), 1);

        unsafe { (*raw_key).map_ptr.store(0, Ordering::SeqCst) };
        drop((view_guard, key, map_guard, raw_map));
    }

    #[test]
    fn test_map_unstored_reentrant_probe_fails_fast_with_e_fail_without_recursion() {
        #[repr(C)]
        struct UnstoredSelfLookupKey {
            vtable: *const IInspectableVtbl,
            ref_count: windows_core::imp::RefCount,
            map_ptr: *mut c_void,
            nested_hrs: Arc<Mutex<Vec<HRESULT>>>,
        }

        impl UnstoredSelfLookupKey {
            const VTBL: IInspectableVtbl = IInspectableVtbl {
                base: windows_core::IUnknown_Vtbl {
                    QueryInterface: Self::qi,
                    AddRef: Self::add_ref,
                    Release: Self::release,
                },
                get_iids: Self::get_iids_u,
                get_runtime_class_name: Self::get_runtime_class_name_u,
                get_trust_level: Self::get_trust_level_u,
            };
            inspectable_stubs!(u);

            fn create(map_ptr: *mut c_void, nested_hrs: Arc<Mutex<Vec<HRESULT>>>) -> IUnknown {
                let raw = Box::into_raw(Box::new(Self {
                    vtable: &Self::VTBL,
                    ref_count: windows_core::imp::RefCount::new(1),
                    map_ptr,
                    nested_hrs,
                }));
                unsafe { IUnknown::from_raw(raw.cast::<c_void>()) }
            }

            unsafe extern "system" fn qi(
                this: *mut c_void,
                iid: *const GUID,
                ppv: *mut *mut c_void,
            ) -> HRESULT {
                if !ppv.is_null() {
                    *ppv = std::ptr::null_mut();
                }
                if this.is_null() || iid.is_null() || ppv.is_null() {
                    return E_POINTER;
                }
                let me = &*(this as *const Self);
                // Unguarded HasKey(self) while `self` is NOT yet stored in the non-empty map.
                let vt = &**(me.map_ptr as *const *const MapVtbl);
                let mut has = false;
                let nested = (vt.has_key)(me.map_ptr, this, &mut has);
                me.nested_hrs.lock().unwrap().push(nested);

                let iid = &*iid;
                if *iid == IUnknown::IID || *iid == windows_core::IInspectable::IID {
                    me.ref_count.add_ref();
                    *ppv = this;
                    S_OK
                } else {
                    crate::com_helpers::E_NOINTERFACE
                }
            }

            unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
                (&*(this as *const Self)).ref_count.add_ref()
            }

            unsafe extern "system" fn release(this: *mut c_void) -> u32 {
                let rem = (&*(this as *const Self)).ref_count.release();
                if rem == 0 {
                    drop(Box::from_raw(this as *mut Self));
                }
                rem
            }
        }

        crate::test_apartment::initialize_mta();
        let table = MetadataTable::new();
        let iids = table.map_iids(&table.object(), &table.i32_type());
        let seed =
            windows::Foundation::Uri::CreateUri(windows_core::h!("https://example.com/map-seed"))
                .unwrap();
        let raw_map = create_map_from_values(
            &[(
                crate::WinRTValue::object(seed.cast().unwrap()),
                crate::WinRTValue::I32(1),
            )],
            &table.object(),
            &table.i32_type(),
            iids.clone(),
        )
        .unwrap();
        let mut map_ptr = std::ptr::null_mut();
        unsafe { raw_map.query(&iids.map, &mut map_ptr) }
            .ok()
            .unwrap();
        let map_guard = unsafe { IUnknown::from_raw(map_ptr) };
        let map_vtbl = unsafe { &**(map_ptr as *const *const MapVtbl) };

        let nested_hrs = Arc::new(Mutex::new(Vec::new()));
        let key = UnstoredSelfLookupKey::create(map_ptr, nested_hrs.clone());

        // Insert into non-empty map triggers QI -> HasKey(self): active-probe guard must
        // fail the nested probe with E_FAIL (zero stack overflow) and let Insert succeed.
        let mut replaced = true;
        assert_eq!(
            unsafe {
                (map_vtbl.insert)(map_ptr, key.as_raw(), 42usize as *mut c_void, &mut replaced)
            },
            S_OK
        );
        assert!(!replaced);
        let recorded = nested_hrs.lock().unwrap().clone();
        assert!(!recorded.is_empty());
        assert!(recorded.iter().all(|&hr| hr == E_FAIL));

        // Once stored, HasKey(key) and Lookup(key) hit the cached fast path and succeed.
        let mut size = 0u32;
        assert_eq!(unsafe { (map_vtbl.get_size)(map_ptr, &mut size) }, S_OK);
        assert_eq!(size, 2);
        let mut has = false;
        assert_eq!(
            unsafe { (map_vtbl.has_key)(map_ptr, key.as_raw(), &mut has) },
            S_OK
        );
        assert!(has);
        let mut val = 0i32;
        assert_eq!(
            unsafe { (map_vtbl.lookup)(map_ptr, key.as_raw(), (&mut val as *mut i32).cast()) },
            S_OK
        );
        assert_eq!(val, 42);

        drop((key, map_guard, raw_map));
    }
}
