// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(unsafe_op_in_unsafe_fn)]
//! Shared `native_callback` closure vtable factory for WinRT collections.
//!
//! Caches immutable vtables containing libffi closures only for the by-value
//! slots whose ABI cannot use the single-word fast path:
//! - Vector / View: 6 slots (`IVector::{IndexOf, SetAt, InsertAt, Append}`,
//!   live `IVectorView::IndexOf`, snapshot `IVectorView::IndexOf`).
//! - Map / MapView: only the needed subset of 6 slots
//!   (`IMap::{Lookup, HasKey, Insert, Remove}`, `IMapView::{Lookup, HasKey}`).
//!   When `K` uses the word fast path and only `V` requires libffi, only
//!   `IMap::Insert` allocates a closure.
//!
//! Global caches store only immutable function-pointer tables and ABI keys;
//! they never retain `Arc<MetadataTable>` or collection instances.

use core::ffi::c_void;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use libffi::middle::Type;

use crate::collection_element::{BorrowedItem, ElementPlan, ElementSpec, LibffiElementAbi};
use crate::com_helpers::E_FAIL;
use crate::map::{MapViewVtbl, MapVtbl, SingleThreadedMap, SingleThreadedMapView};
use crate::native_callback::{CallbackAbiType, CallbackSignature, callback_code};
use crate::vector::{SingleThreadedVector, SingleThreadedVectorView, VectorViewVtbl, VectorVtbl};

fn preparation_error(message: String) -> crate::Error {
    windows_core::Error::new(E_FAIL, &message).into()
}

// ======================================================================
// Vector vtable cache
// ======================================================================

pub(crate) struct VectorVtables {
    pub(crate) vector: VectorVtbl,
    pub(crate) live: VectorViewVtbl,
    pub(crate) snapshot: VectorViewVtbl,
}

// Safety: Vtables hold only immutable function pointers whose executable pages
// and CIF/type graphs live in `native_callback::CLOSURES` for the process lifetime.
unsafe impl Send for VectorVtables {}
unsafe impl Sync for VectorVtables {}

static VECTOR_VTABLES: LazyLock<Mutex<HashMap<CallbackAbiType, Arc<VectorVtables>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

impl VectorVtables {
    pub(crate) fn for_spec(spec: &ElementSpec) -> crate::Result<Option<Arc<Self>>> {
        let Some(abi) = spec.libffi_abi() else {
            return Ok(None);
        };
        Self::for_abi(abi).map(Some)
    }

    pub(crate) fn for_abi(abi: &LibffiElementAbi) -> crate::Result<Arc<Self>> {
        let key = abi.callback_abi.clone();
        let mut tables = VECTOR_VTABLES
            .lock()
            .map_err(|_| preparation_error("vector vtable cache is poisoned".into()))?;
        if let Some(cached) = tables.get(&key) {
            return Ok(cached.clone());
        }
        let element = abi.as_callback_pair();
        let pointer = || (CallbackAbiType::Pointer, Type::pointer());
        let index = || (CallbackAbiType::U32, Type::u32());
        let lookup = CallbackSignature::hresult(vec![element.clone(), pointer(), pointer()]);
        let indexed = CallbackSignature::hresult(vec![index(), element.clone()]);
        let append = CallbackSignature::hresult(vec![element]);

        let vector = VectorVtbl {
            index_of: unsafe {
                std::mem::transmute(
                    callback_code(9, lookup.clone(), vector_dispatch).map_err(preparation_error)?,
                )
            },
            set_at: unsafe {
                std::mem::transmute(
                    callback_code(10, indexed.clone(), vector_dispatch)
                        .map_err(preparation_error)?,
                )
            },
            insert_at: unsafe {
                std::mem::transmute(
                    callback_code(11, indexed, vector_dispatch).map_err(preparation_error)?,
                )
            },
            append: unsafe {
                std::mem::transmute(
                    callback_code(13, append, vector_dispatch).map_err(preparation_error)?,
                )
            },
            ..SingleThreadedVector::VECTOR_VTBL
        };
        let live = VectorViewVtbl {
            index_of: unsafe {
                std::mem::transmute(
                    callback_code(8, lookup.clone(), live_vector_view_dispatch)
                        .map_err(preparation_error)?,
                )
            },
            ..SingleThreadedVector::VIEW_VTBL
        };
        let snapshot = VectorViewVtbl {
            index_of: unsafe {
                std::mem::transmute(
                    callback_code(8, lookup, snapshot_vector_view_dispatch)
                        .map_err(preparation_error)?,
                )
            },
            ..SingleThreadedVectorView::VIEW_VTBL
        };

        let table = Arc::new(Self {
            vector,
            live,
            snapshot,
        });
        tables.insert(key, table.clone());
        Ok(table)
    }
}

// ======================================================================
// Map vtable cache
// ======================================================================

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct MapVtableKey {
    key_abi: CallbackAbiType,
    value_abi: CallbackAbiType,
    key_libffi: bool,
    value_libffi: bool,
}

pub(crate) struct MapVtables {
    pub(crate) map: MapVtbl,
    pub(crate) view: MapViewVtbl,
}

// Safety: Vtables hold only immutable function pointers whose executable pages
// and CIF/type graphs live in `native_callback::CLOSURES` for the process lifetime.
unsafe impl Send for MapVtables {}
unsafe impl Sync for MapVtables {}

static MAP_VTABLES: LazyLock<Mutex<HashMap<MapVtableKey, Arc<MapVtables>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

impl MapVtables {
    pub(crate) fn for_plans(
        key_plan: &ElementPlan,
        value_plan: &ElementPlan,
    ) -> crate::Result<Option<Arc<Self>>> {
        let key_libffi = key_plan.spec().is_libffi();
        let value_libffi = value_plan.spec().is_libffi();
        if !key_libffi && !value_libffi {
            return Ok(None);
        }
        Self::for_abis(
            key_plan.arg_abi(),
            key_libffi,
            value_plan.arg_abi(),
            value_libffi,
        )
        .map(Some)
    }

    pub(crate) fn for_abis(
        key_abi: &LibffiElementAbi,
        key_libffi: bool,
        value_abi: &LibffiElementAbi,
        value_libffi: bool,
    ) -> crate::Result<Arc<Self>> {
        debug_assert!(key_libffi || value_libffi);
        let cache_key = MapVtableKey {
            key_abi: key_abi.callback_abi.clone(),
            value_abi: value_abi.callback_abi.clone(),
            key_libffi,
            value_libffi,
        };
        let mut tables = MAP_VTABLES
            .lock()
            .map_err(|_| preparation_error("map vtable cache is poisoned".into()))?;
        if let Some(cached) = tables.get(&cache_key) {
            return Ok(cached.clone());
        }

        let key_pair = key_abi.as_callback_pair();
        let value_pair = value_abi.as_callback_pair();
        let pointer = || (CallbackAbiType::Pointer, Type::pointer());

        let mut map = SingleThreadedMap::MAP_VTBL;
        let mut view = SingleThreadedMapView::VIEW_VTBL;

        // `IMap::Insert(this, K, V, *mut bool)` always needs a closure when
        // either K or V uses LibffiByValue.
        let insert_sig = CallbackSignature::hresult(vec![key_pair.clone(), value_pair, pointer()]);
        map.insert = unsafe {
            std::mem::transmute(
                callback_code(10, insert_sig, map_dispatch).map_err(preparation_error)?,
            )
        };

        // Key-taking slots need closures only when K itself uses LibffiByValue.
        if key_libffi {
            let key_and_out = CallbackSignature::hresult(vec![key_pair.clone(), pointer()]);
            let key_only = CallbackSignature::hresult(vec![key_pair]);
            map.lookup = unsafe {
                std::mem::transmute(
                    callback_code(6, key_and_out.clone(), map_dispatch)
                        .map_err(preparation_error)?,
                )
            };
            map.has_key = unsafe {
                std::mem::transmute(
                    callback_code(8, key_and_out.clone(), map_dispatch)
                        .map_err(preparation_error)?,
                )
            };
            map.remove = unsafe {
                std::mem::transmute(
                    callback_code(11, key_only, map_dispatch).map_err(preparation_error)?,
                )
            };
            view.lookup = unsafe {
                std::mem::transmute(
                    callback_code(6, key_and_out.clone(), map_view_dispatch)
                        .map_err(preparation_error)?,
                )
            };
            view.has_key = unsafe {
                std::mem::transmute(
                    callback_code(8, key_and_out, map_view_dispatch).map_err(preparation_error)?,
                )
            };
        }

        let table = Arc::new(Self { map, view });
        tables.insert(cache_key, table.clone());
        Ok(table)
    }
}

// ======================================================================
// libffi callback dispatchers
// ======================================================================

unsafe fn argument<T: Copy>(args: *const *const c_void, index: usize) -> T {
    (*args.add(index)).cast::<T>().read_unaligned()
}

unsafe fn vector_dispatch(
    slot: usize,
    _signature: &CallbackSignature,
    args: *const *const c_void,
    result: *mut c_void,
) {
    let this = argument(args, 0);
    // libffi presents every by-value element as the address of its complete
    // native storage, independent of register/HFA/indirect/stack lowering.
    let hr = match slot {
        9 => SingleThreadedVector::index_of_impl(
            this,
            BorrowedItem::Bytes((*args.add(1)).cast()),
            argument(args, 2),
            argument(args, 3),
        ),
        10 => SingleThreadedVector::set_at_impl(
            this,
            argument(args, 1),
            BorrowedItem::Bytes((*args.add(2)).cast()),
        ),
        11 => SingleThreadedVector::insert_at_impl(
            this,
            argument(args, 1),
            BorrowedItem::Bytes((*args.add(2)).cast()),
        ),
        13 => SingleThreadedVector::append_impl(this, BorrowedItem::Bytes((*args.add(1)).cast())),
        _ => unreachable!("unpublished vector callback slot"),
    };
    result.cast::<i32>().write(hr.0);
}

unsafe fn live_vector_view_dispatch(
    _slot: usize,
    _signature: &CallbackSignature,
    args: *const *const c_void,
    result: *mut c_void,
) {
    let hr = SingleThreadedVector::view_index_of_impl(
        argument(args, 0),
        BorrowedItem::Bytes((*args.add(1)).cast()),
        argument(args, 2),
        argument(args, 3),
    );
    result.cast::<i32>().write(hr.0);
}

unsafe fn snapshot_vector_view_dispatch(
    _slot: usize,
    _signature: &CallbackSignature,
    args: *const *const c_void,
    result: *mut c_void,
) {
    let hr = SingleThreadedVectorView::index_of_impl(
        argument(args, 0),
        BorrowedItem::Bytes((*args.add(1)).cast()),
        argument(args, 2),
        argument(args, 3),
    );
    result.cast::<i32>().write(hr.0);
}

unsafe fn map_dispatch(
    slot: usize,
    _signature: &CallbackSignature,
    args: *const *const c_void,
    result: *mut c_void,
) {
    let this = argument(args, 0);
    let hr = match slot {
        6 => SingleThreadedMap::lookup_impl(
            this,
            BorrowedItem::Bytes((*args.add(1)).cast()),
            argument(args, 2),
        ),
        8 => SingleThreadedMap::has_key_impl(
            this,
            BorrowedItem::Bytes((*args.add(1)).cast()),
            argument(args, 2),
        ),
        10 => SingleThreadedMap::insert_from_libffi(
            this,
            *args.add(1),
            *args.add(2),
            argument(args, 3),
        ),
        11 => SingleThreadedMap::remove_impl(this, BorrowedItem::Bytes((*args.add(1)).cast())),
        _ => unreachable!("unpublished map callback slot"),
    };
    result.cast::<i32>().write(hr.0);
}

unsafe fn map_view_dispatch(
    slot: usize,
    _signature: &CallbackSignature,
    args: *const *const c_void,
    result: *mut c_void,
) {
    let this = argument(args, 0);
    let hr = match slot {
        6 => SingleThreadedMapView::lookup_impl(
            this,
            BorrowedItem::Bytes((*args.add(1)).cast()),
            argument(args, 2),
        ),
        8 => SingleThreadedMapView::has_key_impl(
            this,
            BorrowedItem::Bytes((*args.add(1)).cast()),
            argument(args, 2),
        ),
        _ => unreachable!("unpublished map view callback slot"),
    };
    result.cast::<i32>().write(hr.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vector_vtables_are_cached_without_retaining_metadata() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<VectorVtables>();
        assert_send_sync::<MapVtables>();

        let table = crate::MetadataTable::new();
        let typ = table.struct_type("Test.CachedPod", &vec![table.f64_type(); 3]);
        let plan = ElementPlan::new(&typ).unwrap();
        let first = VectorVtables::for_spec(plan.spec()).unwrap().unwrap();
        let second = VectorVtables::for_spec(plan.spec()).unwrap().unwrap();
        assert!(Arc::ptr_eq(&first, &second));

        let other = crate::MetadataTable::new();
        let equivalent = other.struct_type("Test.CachedPod", &vec![other.f64_type(); 3]);
        let eq_plan = ElementPlan::new(&equivalent).unwrap();
        assert!(Arc::ptr_eq(
            &first,
            &VectorVtables::for_spec(eq_plan.spec()).unwrap().unwrap()
        ));

        let weak = Arc::downgrade(&table);
        drop(plan);
        drop(typ);
        drop(table);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn concurrent_vtable_preparation_shares_one_immutable_table() {
        const WORKERS: usize = 8;
        let barrier = Arc::new(std::sync::Barrier::new(WORKERS));
        let workers = (0..WORKERS)
            .map(|_| {
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    let table = crate::MetadataTable::new();
                    let weak = Arc::downgrade(&table);
                    let typ = table.struct_type("Test.ConcurrentPod", &vec![table.f64_type(); 3]);
                    let plan = ElementPlan::new(&typ).unwrap();
                    barrier.wait();
                    let vtables = VectorVtables::for_spec(plan.spec()).unwrap().unwrap();
                    let map_vtables = MapVtables::for_plans(&plan, &plan).unwrap().unwrap();
                    drop(plan);
                    drop(typ);
                    drop(table);
                    assert!(weak.upgrade().is_none());
                    (vtables, map_vtables)
                })
            })
            .collect::<Vec<_>>();
        let results = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>();
        for (vec_vtbl, map_vtbl) in &results[1..] {
            assert!(Arc::ptr_eq(&results[0].0, vec_vtbl));
            assert!(Arc::ptr_eq(&results[0].1, map_vtbl));
        }
    }

    #[test]
    fn same_size_structs_with_different_field_abis_do_not_share_callbacks() {
        let floating = crate::MetadataTable::new();
        let floating_type = floating.struct_type("Test.SameSizePod", &vec![floating.f64_type(); 2]);
        let integer = crate::MetadataTable::new();
        let integer_type = integer.struct_type("Test.SameSizePod", &vec![integer.u64_type(); 2]);
        assert_eq!(floating_type.size_of(), integer_type.size_of());
        assert_eq!(floating_type.align_of(), integer_type.align_of());

        let floating_plan = ElementPlan::new(&floating_type).unwrap();
        let integer_plan = ElementPlan::new(&integer_type).unwrap();
        let floating_vtbl = VectorVtables::for_spec(floating_plan.spec())
            .unwrap()
            .unwrap();
        let integer_vtbl = VectorVtables::for_spec(integer_plan.spec())
            .unwrap()
            .unwrap();
        assert!(!Arc::ptr_eq(&floating_vtbl, &integer_vtbl));
        assert_ne!(
            floating_vtbl.vector.append as usize,
            integer_vtbl.vector.append as usize
        );
        assert_ne!(
            floating_vtbl.live.index_of as usize,
            integer_vtbl.live.index_of as usize
        );
        assert_ne!(
            floating_vtbl.snapshot.index_of as usize,
            integer_vtbl.snapshot.index_of as usize
        );

        let i32_plan = ElementPlan::new(&floating.i32_type()).unwrap();
        let float_map = MapVtables::for_plans(&floating_plan, &i32_plan)
            .unwrap()
            .unwrap();
        let int_map = MapVtables::for_plans(&integer_plan, &i32_plan)
            .unwrap()
            .unwrap();
        assert!(!Arc::ptr_eq(&float_map, &int_map));
        assert_ne!(float_map.map.lookup as usize, int_map.map.lookup as usize);
        assert_ne!(float_map.map.insert as usize, int_map.map.insert as usize);
        assert_ne!(float_map.view.lookup as usize, int_map.view.lookup as usize);
    }

    #[test]
    fn map_with_word_key_and_libffi_value_only_replaces_insert_slot() {
        let table = crate::MetadataTable::new();
        let key_plan = ElementPlan::new(&table.i32_type()).unwrap();
        let value_plan = ElementPlan::new(&table.guid_type()).unwrap();
        let vtables = MapVtables::for_plans(&key_plan, &value_plan)
            .unwrap()
            .unwrap();

        // Only IMap::Insert should be a libffi closure; all key-only slots stay static.
        assert_ne!(
            vtables.map.insert as usize,
            SingleThreadedMap::MAP_VTBL.insert as usize
        );
        assert_eq!(
            vtables.map.lookup as usize,
            SingleThreadedMap::MAP_VTBL.lookup as usize
        );
        assert_eq!(
            vtables.map.has_key as usize,
            SingleThreadedMap::MAP_VTBL.has_key as usize
        );
        assert_eq!(
            vtables.map.remove as usize,
            SingleThreadedMap::MAP_VTBL.remove as usize
        );
        assert_eq!(
            vtables.view.lookup as usize,
            SingleThreadedMapView::VIEW_VTBL.lookup as usize
        );
        assert_eq!(
            vtables.view.has_key as usize,
            SingleThreadedMapView::VIEW_VTBL.has_key as usize
        );
    }
}
