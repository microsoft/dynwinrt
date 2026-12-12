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
    BorrowedItem, ElementPlan, ElementSpec, ElementStorage, OwnedElement, RemovalSlot,
    StagedElement, vec_with_capacity,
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
                    let candidate_hash = keys
                        .hash_map_key_at(candidate as usize, &self.hash_state)
                        .expect("indexed entry must be hashable");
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

    #[inline]
    unsafe fn find_key(&self, needle: BorrowedItem) -> Option<usize> {
        if let Some(index) = &self.key_index {
            index.find(&self.keys, needle)
        } else {
            self.keys.find_map_key(needle)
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
    ) -> (OwnedElement, OwnedElement) {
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
            ElementStorage::try_from_objects(pairs)?,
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
            ElementStorage::try_from_objects(pairs)?,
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
        if result.is_null() {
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
        if result.is_null() {
            return E_POINTER;
        }
        let me = Self::from_map_ptr(this);
        let entries = lock_or!(me.entries, E_FAIL);
        match entries.find_key(key) {
            Some(i) => match entries.values.write_out(i, result.cast::<u8>()) {
                Ok(()) => S_OK,
                Err(hr) => hr,
            },
            None => E_BOUNDS,
        }
    }

    unsafe extern "system" fn get_size(this: *mut c_void, result: *mut u32) -> HRESULT {
        if result.is_null() {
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
        if result.is_null() {
            return E_POINTER;
        }
        let me = Self::from_map_ptr(this);
        let entries = lock_or!(me.entries, E_FAIL);
        *result = entries.find_key(key).is_some();
        S_OK
    }

    unsafe extern "system" fn get_view(this: *mut c_void, result: *mut *mut c_void) -> HRESULT {
        if result.is_null() {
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
        if replaced.is_null() {
            return E_POINTER;
        }
        let Some(_keep_alive) = Self::retain_mutation(this) else {
            return E_POINTER;
        };
        let me = Self::from_map_ptr(this);
        let staged_key = match StagedElement::stage(&me.key_spec, key) {
            Ok(staged) => staged,
            Err(hr) => return hr,
        };
        let staged_value = match StagedElement::stage(&me.value_spec, value) {
            Ok(staged) => staged,
            Err(hr) => {
                drop(staged_key);
                return hr;
            }
        };
        let (hr, unused_key, unused_value, displaced) = {
            let mut entries = lock_or!(me.entries, E_FAIL);
            match entries.find_key(key) {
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
        let Some(_keep_alive) = Self::retain_mutation(this) else {
            return E_POINTER;
        };
        let me = Self::from_map_ptr(this);
        let key_slot = match RemovalSlot::prepare(&me.key_spec) {
            Ok(slot) => slot,
            Err(hr) => return hr,
        };
        let value_slot = match RemovalSlot::prepare(&me.value_spec) {
            Ok(slot) => slot,
            Err(hr) => return hr,
        };
        let (hr, removed) = {
            let mut entries = lock_or!(me.entries, E_FAIL);
            match entries.find_key(key) {
                Some(i) => {
                    let pair = entries.remove_with_slots(i, key_slot, value_slot);
                    (S_OK, Some(pair))
                }
                None => (E_BOUNDS, None),
            }
        };
        drop(removed);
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
        if result.is_null() {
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
        if result.is_null() {
            return E_POINTER;
        }
        let me = Self::from_view_ptr(this);
        match me.entries.find_key(key) {
            Some(i) => match me.entries.values.write_out(i, result.cast::<u8>()) {
                Ok(()) => S_OK,
                Err(hr) => hr,
            },
            None => E_BOUNDS,
        }
    }

    unsafe extern "system" fn get_size(this: *mut c_void, result: *mut u32) -> HRESULT {
        if result.is_null() {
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
        if result.is_null() {
            return E_POINTER;
        }
        let me = Self::from_view_ptr(this);
        *result = me.entries.find_key(key).is_some();
        S_OK
    }

    unsafe extern "system" fn split(
        _this: *mut c_void,
        first: *mut *mut c_void,
        second: *mut *mut c_void,
    ) -> HRESULT {
        if first.is_null() || second.is_null() {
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
        if result.is_null() {
            return E_POINTER;
        }
        let me = &*(this as *const Self);
        match me.key.write_out(result.cast::<u8>()) {
            Ok(()) => S_OK,
            Err(hr) => hr,
        }
    }

    unsafe extern "system" fn get_value(this: *mut c_void, result: *mut *mut c_void) -> HRESULT {
        if result.is_null() {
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
/// Prefer [`create_map_from_values`] for checked construction.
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
        ElementStorage::from_objects(keys),
        ElementStorage::from_objects(values),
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
/// ignoring padding (`HSTRING` by content, COM fields by pointer identity,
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
    let values = ElementStorage::with_capacity(value_plan.spec().clone(), entries.len())
        .map_err(|hr| crate::Error::WindowsError(windows_core::Error::from_hresult(hr)))?;
    let mut map_entries = MapEntries::new(keys, values);
    for (key, value) in entries {
        let key_input = key_plan.validate_input(key)?;
        let value_input = value_plan.validate_input(value)?;
        if let Some(index) = unsafe { map_entries.find_key(key_input.as_borrowed()) } {
            let _displaced = map_entries
                .values
                .replace_from_validated(index, value_input)
                .map_err(|hr| crate::Error::WindowsError(windows_core::Error::from_hresult(hr)))?;
        } else {
            let new_index = map_entries.keys.len();
            if map_entries.key_index.is_some() {
                unsafe {
                    map_entries
                        .key_index
                        .as_mut()
                        .unwrap()
                        .ensure_capacity_for(new_index + 1, &map_entries.keys)
                }
                .map_err(|hr| crate::Error::WindowsError(windows_core::Error::from_hresult(hr)))?;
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
                .push_validated(key_input)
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
        let first =
            windows::Foundation::PropertyValue::CreateString(windows_core::h!("same")).unwrap();
        let second =
            windows::Foundation::PropertyValue::CreateString(windows_core::h!("same")).unwrap();
        let stored: IUnknown = first.cast().unwrap();
        let search: IUnknown = second.cast().unwrap();
        let keys = ElementStorage::from_objects(vec![stored]);

        assert_eq!(
            unsafe { keys.find_map_key(BorrowedItem::Word(search.as_raw() as usize)) },
            Some(0)
        );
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
}
