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
// Parallel contiguous key/value storage
// ======================================================================

struct MapEntries {
    keys: ElementStorage,
    values: ElementStorage,
}

impl MapEntries {
    #[inline]
    fn len(&self) -> usize {
        debug_assert_eq!(self.keys.len(), self.values.len());
        self.keys.len()
    }

    /// Clone keys and values while holding `me.entries` mutex. If cloning values
    /// fails after cloning keys succeeded, returns `Some(cloned_keys)` so the
    /// caller can drop it after releasing the mutex.
    fn try_clone_locked(&self) -> std::result::Result<Self, (HRESULT, Option<ElementStorage>)> {
        let keys = self.keys.try_clone().map_err(|hr| (hr, None))?;
        match self.values.try_clone() {
            Ok(values) => Ok(Self { keys, values }),
            Err(hr) => Err((hr, Some(keys))),
        }
    }

    fn take_all(&mut self) -> Self {
        Self {
            keys: self.keys.take_all(),
            values: self.values.take_all(),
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
        match entries.keys.find_map_key(key) {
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
        *result = entries.keys.find_map_key(key).is_some();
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
            match entries.keys.find_map_key(key) {
                Some(i) => {
                    let old_value = entries.values.replace_staged_infallible(i, staged_value);
                    *replaced = true;
                    (S_OK, Some(staged_key), None, Some(old_value))
                }
                None => {
                    if let Err(hr) = entries.keys.reserve_one() {
                        (hr, Some(staged_key), Some(staged_value), None)
                    } else if let Err(hr) = entries.values.reserve_one() {
                        (hr, Some(staged_key), Some(staged_value), None)
                    } else {
                        entries.keys.push_staged_reserved(staged_key);
                        entries.values.push_staged_reserved(staged_value);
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
            match entries.keys.find_map_key(key) {
                Some(i) => {
                    let removed_key = entries.keys.remove_with_slot(i, key_slot);
                    let removed_value = entries.values.remove_with_slot(i, value_slot);
                    (S_OK, Some((removed_key, removed_value)))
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
        match me.entries.keys.find_map_key(key) {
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
        *result = me.entries.keys.find_map_key(key).is_some();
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
    let entries = MapEntries {
        keys: ElementStorage::from_objects(keys),
        values: ElementStorage::from_objects(values),
    };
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

    let mut keys = ElementStorage::with_capacity(key_plan.spec().clone(), entries.len())
        .map_err(|hr| crate::Error::WindowsError(windows_core::Error::from_hresult(hr)))?;
    let mut values = ElementStorage::with_capacity(value_plan.spec().clone(), entries.len())
        .map_err(|hr| crate::Error::WindowsError(windows_core::Error::from_hresult(hr)))?;
    for (key, value) in entries {
        let key_input = key_plan.validate_input(key)?;
        let value_input = value_plan.validate_input(value)?;
        if let Some(index) = unsafe { keys.find_map_key(key_input.as_borrowed()) } {
            let _displaced = values
                .replace_from_validated(index, value_input)
                .map_err(|hr| crate::Error::WindowsError(windows_core::Error::from_hresult(hr)))?;
        } else {
            keys.push_validated(key_input)
                .map_err(|hr| crate::Error::WindowsError(windows_core::Error::from_hresult(hr)))?;
            values
                .push_validated(value_input)
                .map_err(|hr| crate::Error::WindowsError(windows_core::Error::from_hresult(hr)))?;
        }
    }
    crate::apartment::ensure_winrt_apartment()?;

    Ok(new_map(
        MapEntries { keys, values },
        key_plan.spec().clone(),
        value_plan.spec().clone(),
        iids,
        vtables,
    ))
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
}
