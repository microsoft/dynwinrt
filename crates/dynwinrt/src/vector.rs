// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(unsafe_op_in_unsafe_fn)]
//! Dynamic WinRT IVector<T> / IIterable<T> / IVectorView<T> / IIterator<T> implementation.
//!
//! Creates COM objects at runtime that implement the WinRT collection interfaces,
//! allowing JS callers to construct vectors and pass them to WinRT APIs.

use core::ffi::c_void;
use std::collections::HashMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicI64, Ordering},
};
use windows_core::{GUID, HRESULT, IUnknown, Interface};

use crate::collection_element::{
    BorrowedItem, ElementPlan, ElementSpec, ElementStorage, RemovalSlot, ResolvedNeedle,
    StagedElement,
};
use crate::collection_vtables::VectorVtables;
use crate::com_helpers::{E_BOUNDS, E_FAIL, E_NOTIMPL, E_POINTER, IInspectableVtbl, S_OK};
#[allow(unused_imports)]
use crate::com_helpers::{dual_vtable_com, inspectable_stubs, lock_or, single_vtable_com};

// ======================================================================
// IIDs for collection PIIDs
// ======================================================================

/// All IIDs needed for an IVector<T> collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VectorIids {
    pub iterable: GUID,
    pub vector: GUID,
    pub vector_view: GUID,
    pub observable_vector: GUID,
    pub vector_changed_handler: GUID,
    pub iterator: GUID,
}

// ======================================================================
// COM vtable layouts (matching WinRT ABI)
// ======================================================================

/// IIterable<T> vtable: IInspectable + First()
#[repr(C)]
struct IterableVtbl {
    base: IInspectableVtbl,
    first: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
}

/// IVector<T> vtable: IInspectable + 12 methods.
///
/// By-value slots are typed for the word/reference fast path. When `ElementSpec`
/// uses `LibffiByValue`, `VectorVtables` replaces those 4 slots with libffi
/// closures matching the native WinRT element signature.
#[repr(C)]
pub(crate) struct VectorVtbl {
    pub(crate) base: IInspectableVtbl,
    pub(crate) get_at: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT,
    pub(crate) get_size: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
    pub(crate) get_view: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    pub(crate) index_of:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut u32, *mut bool) -> HRESULT,
    pub(crate) set_at: unsafe extern "system" fn(*mut c_void, u32, *mut c_void) -> HRESULT,
    pub(crate) insert_at: unsafe extern "system" fn(*mut c_void, u32, *mut c_void) -> HRESULT,
    pub(crate) remove_at: unsafe extern "system" fn(*mut c_void, u32) -> HRESULT,
    pub(crate) append: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    pub(crate) remove_at_end: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    pub(crate) clear: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    pub(crate) get_many:
        unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void, *mut u32) -> HRESULT,
    pub(crate) replace_all:
        unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void) -> HRESULT,
}

/// IVectorView<T> vtable: IInspectable + 4 methods.
#[repr(C)]
pub(crate) struct VectorViewVtbl {
    pub(crate) base: IInspectableVtbl,
    pub(crate) get_at: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT,
    pub(crate) get_size: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
    pub(crate) index_of:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut u32, *mut bool) -> HRESULT,
    pub(crate) get_many:
        unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void, *mut u32) -> HRESULT,
}

/// IObservableVector<T> vtable: IInspectable + VectorChanged add/remove.
#[repr(C)]
struct ObservableVectorVtbl {
    base: IInspectableVtbl,
    add_vector_changed: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HRESULT,
    remove_vector_changed: unsafe extern "system" fn(*mut c_void, i64) -> HRESULT,
}

/// IIterator<T> vtable: IInspectable + 4 methods
#[repr(C)]
struct IteratorVtbl {
    base: IInspectableVtbl,
    get_current: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    get_has_current: unsafe extern "system" fn(*mut c_void, *mut bool) -> HRESULT,
    move_next: unsafe extern "system" fn(*mut c_void, *mut bool) -> HRESULT,
    get_many: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void, *mut u32) -> HRESULT,
}

const IID_IVECTOR_CHANGED_EVENT_ARGS: GUID =
    GUID::from_u128(0x575933df_34fe_4480_af15_07691f3d5d9b);
const COLLECTION_CHANGE_RESET: i32 = 0;
const COLLECTION_CHANGE_ITEM_INSERTED: i32 = 1;
const COLLECTION_CHANGE_ITEM_REMOVED: i32 = 2;
const COLLECTION_CHANGE_ITEM_CHANGED: i32 = 3;

#[repr(C)]
struct VectorChangedEventArgsVtbl {
    base: IInspectableVtbl,
    get_collection_change: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT,
    get_index: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
}

#[repr(C)]
struct VectorChangedEventArgs {
    vtable: *const VectorChangedEventArgsVtbl,
    ref_count: windows_core::imp::RefCount,
    collection_change: i32,
    index: u32,
}

impl VectorChangedEventArgs {
    const VTBL: VectorChangedEventArgsVtbl = VectorChangedEventArgsVtbl {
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
        get_collection_change: Self::get_collection_change,
        get_index: Self::get_index,
    };

    fn create(collection_change: i32, index: u32) -> IUnknown {
        let args = Box::new(Self {
            vtable: &Self::VTBL,
            ref_count: windows_core::imp::RefCount::new(1),
            collection_change,
            index,
        });
        unsafe { IUnknown::from_raw(Box::into_raw(args) as *mut c_void) }
    }

    single_vtable_com!(|_me: &Self| IID_IVECTOR_CHANGED_EVENT_ARGS);
    inspectable_stubs!(stub);

    unsafe extern "system" fn get_collection_change(
        this: *mut c_void,
        result: *mut i32,
    ) -> HRESULT {
        if this.is_null() || result.is_null() {
            return E_POINTER;
        }
        *result = Self::from_ptr(this).collection_change;
        S_OK
    }

    unsafe extern "system" fn get_index(this: *mut c_void, result: *mut u32) -> HRESULT {
        if this.is_null() || result.is_null() {
            return E_POINTER;
        }
        *result = Self::from_ptr(this).index;
        S_OK
    }

    unsafe fn from_ptr(this: *mut c_void) -> &'static Self {
        &*(this as *const Self)
    }
}

// ======================================================================
// SingleThreadedVector
// ======================================================================

/// A dynamically-constructed observable WinRT vector COM object.
///
/// Word-sized values, `HSTRING`s, and COM references use the `Vec<usize>` fast
/// path. All `LibffiByValue` elements (multi-word/HFA/indirect POD structs,
/// top-level `f32`/`f64`/`GUID`, x86 `i64`/`u64`) live in a single contiguous
/// `Layout`-aligned byte buffer with cached libffi by-value vtable closures.
///
/// Implements four interfaces:
/// - IIterable<T>: First() for iteration
/// - IVector<T>: mutable collection operations
/// - IVectorView<T>: read-only live view over the same data
/// - IObservableVector<T>: change notifications for native controls
#[repr(C)]
pub(crate) struct SingleThreadedVector {
    vtable_iterable: *const IterableVtbl,
    vtable_vector: *const VectorVtbl,
    vtable_view: *const VectorViewVtbl,
    vtable_observable: *const ObservableVectorVtbl,
    ref_count: windows_core::imp::RefCount,
    items: Mutex<ElementStorage>,
    handlers: Mutex<HashMap<i64, IUnknown>>,
    next_token: AtomicI64,
    spec: ElementSpec,
    iids: VectorIids,
    vtables: Option<Arc<VectorVtables>>,
}

unsafe impl Send for SingleThreadedVector {}
unsafe impl Sync for SingleThreadedVector {}

impl SingleThreadedVector {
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

    pub(crate) const VECTOR_VTBL: VectorVtbl = VectorVtbl {
        base: IInspectableVtbl {
            base: windows_core::IUnknown_Vtbl {
                QueryInterface: Self::qi_vector,
                AddRef: Self::add_ref_vector,
                Release: Self::release_vector,
            },
            get_iids: Self::get_iids_vector,
            get_runtime_class_name: Self::get_runtime_class_name_vector,
            get_trust_level: Self::get_trust_level_vector,
        },
        get_at: Self::get_at,
        get_size: Self::get_size,
        get_view: Self::get_view,
        index_of: Self::index_of,
        set_at: Self::set_at,
        insert_at: Self::insert_at,
        remove_at: Self::remove_at,
        append: Self::append,
        remove_at_end: Self::remove_at_end,
        clear: Self::clear,
        get_many: Self::get_many,
        replace_all: Self::replace_all,
    };

    pub(crate) const VIEW_VTBL: VectorViewVtbl = VectorViewVtbl {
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
        get_at: Self::view_get_at,
        get_size: Self::view_get_size,
        index_of: Self::view_index_of,
        get_many: Self::view_get_many,
    };

    const OBSERVABLE_VTBL: ObservableVectorVtbl = ObservableVectorVtbl {
        base: IInspectableVtbl {
            base: windows_core::IUnknown_Vtbl {
                QueryInterface: Self::qi_observable,
                AddRef: Self::add_ref_observable,
                Release: Self::release_observable,
            },
            get_iids: Self::get_iids_observable,
            get_runtime_class_name: Self::get_runtime_class_name_observable,
            get_trust_level: Self::get_trust_level_observable,
        },
        add_vector_changed: Self::add_vector_changed,
        remove_vector_changed: Self::remove_vector_changed,
    };

    // Mutable observable vectors can store arbitrary non-agile items or
    // VectorChanged handlers, so never advertise IAgileObject or FTM IMarshal.
    quad_vtable_com!(
        iterable,
        vector,
        view,
        observable,
        vector,
        vector_view,
        observable_vector,
        agile: |_me: &Self| false
    );
    inspectable_stubs!(iterable, vector, view, observable);

    // ------------------------------------------------------------------
    // IIterable<T>
    // ------------------------------------------------------------------

    unsafe extern "system" fn first(this: *mut c_void, result: *mut *mut c_void) -> HRESULT {
        if this.is_null() || result.is_null() {
            return E_POINTER;
        }
        let me = Self::from_iterable_ptr(this);
        let snapshot = {
            let items = lock_or!(me.items, E_FAIL);
            match items.try_clone_without_identities() {
                Ok(snapshot) => snapshot,
                Err(hr) => return hr,
            }
        };
        let iter = SingleThreadedIterator::create(
            snapshot,
            me.iids.iterator,
            !me.spec.contains_com_references(),
        );
        *result = iter.into_raw();
        S_OK
    }

    // ------------------------------------------------------------------
    // IObservableVector<T>
    // ------------------------------------------------------------------

    fn observable_ptr(&self) -> *mut c_void {
        unsafe { (self as *const Self as *const *const c_void).add(3) as *mut c_void }
    }

    // Keep the owner alive across the entire mutation or lock-free COM probe,
    // including element retention/release, QI/IPropertyValue callbacks, event
    // callbacks, and handler destruction.
    unsafe fn retain_mutation(this: *mut c_void) -> Option<IUnknown> {
        IUnknown::from_raw_borrowed(&this).map(Clone::clone)
    }

    unsafe fn find_position(
        &self,
        this: *mut c_void,
        needle: BorrowedItem,
    ) -> std::result::Result<Option<usize>, HRESULT> {
        {
            let items = self.items.lock().map_err(|_| E_FAIL)?;
            if let Some(pos) = items.try_position_cached(needle) {
                return Ok(pos);
            }
        }
        let Some(_keep_alive) = Self::retain_mutation(this) else {
            return Err(E_POINTER);
        };
        let resolved = ResolvedNeedle::resolve(&self.spec, needle)?;
        let items = self.items.lock().map_err(|_| E_FAIL)?;
        Ok(items.position(resolved.as_ref()))
    }

    fn notify_changed(&self, collection_change: i32, index: u32) -> HRESULT {
        let handlers: Vec<IUnknown> = match self.handlers.lock() {
            Ok(handlers) => handlers.values().cloned().collect(),
            Err(_) => return E_FAIL,
        };
        if handlers.is_empty() {
            return S_OK;
        }

        let args = VectorChangedEventArgs::create(collection_change, index);
        let sender = self.observable_ptr();
        let mut first_error = S_OK;
        for handler in handlers {
            let function = unsafe {
                let vtable = *(handler.as_raw() as *const *const *mut c_void);
                *vtable.add(3)
            };
            let invoke: unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                *mut c_void,
            ) -> HRESULT = unsafe { std::mem::transmute(function) };
            let result = unsafe { invoke(handler.as_raw(), sender, args.as_raw()) };
            if result.is_err() && first_error.is_ok() {
                first_error = result;
            }
        }
        first_error
    }

    unsafe extern "system" fn add_vector_changed(
        this: *mut c_void,
        handler: *mut c_void,
        token: *mut i64,
    ) -> HRESULT {
        if this.is_null() || handler.is_null() || token.is_null() {
            return E_POINTER;
        }
        let me = Self::from_observable_ptr(this);
        let borrowed = match IUnknown::from_raw_borrowed(&handler) {
            Some(handler) => handler,
            None => return E_POINTER,
        };
        let next = me.next_token.fetch_add(1, Ordering::Relaxed);
        let prev = { lock_or!(me.handlers, E_FAIL).insert(next, borrowed.clone()) };
        drop(prev);
        *token = next;
        S_OK
    }

    unsafe extern "system" fn remove_vector_changed(this: *mut c_void, token: i64) -> HRESULT {
        if this.is_null() {
            return E_POINTER;
        }
        let me = Self::from_observable_ptr(this);
        let removed = { lock_or!(me.handlers, E_FAIL).remove(&token) };
        drop(removed);
        S_OK
    }

    // ------------------------------------------------------------------
    // IVector<T>
    // ------------------------------------------------------------------

    unsafe extern "system" fn get_at(
        this: *mut c_void,
        index: u32,
        result: *mut *mut c_void,
    ) -> HRESULT {
        if this.is_null() || result.is_null() {
            return E_POINTER;
        }
        let me = Self::from_vector_ptr(this);
        let items = lock_or!(me.items, E_FAIL);
        if (index as usize) >= items.len() {
            return E_BOUNDS;
        }
        match items.write_out(index as usize, result.cast::<u8>()) {
            Ok(()) => S_OK,
            Err(hr) => hr,
        }
    }

    unsafe extern "system" fn get_size(this: *mut c_void, result: *mut u32) -> HRESULT {
        if this.is_null() || result.is_null() {
            return E_POINTER;
        }
        let me = Self::from_vector_ptr(this);
        *result = lock_or!(me.items, E_FAIL).len() as u32;
        S_OK
    }

    unsafe extern "system" fn get_view(this: *mut c_void, result: *mut *mut c_void) -> HRESULT {
        if this.is_null() || result.is_null() {
            return E_POINTER;
        }
        let me = Self::from_vector_ptr(this);
        let snapshot = {
            let items = lock_or!(me.items, E_FAIL);
            match items.try_clone() {
                Ok(snapshot) => snapshot,
                Err(hr) => return hr,
            }
        };
        let view = SingleThreadedVectorView::create_view_interface(
            snapshot,
            me.spec.clone(),
            me.iids.clone(),
            me.vtables.clone(),
        );
        *result = view.into_raw();
        S_OK
    }

    unsafe extern "system" fn index_of(
        this: *mut c_void,
        value: *mut c_void,
        index: *mut u32,
        found: *mut bool,
    ) -> HRESULT {
        Self::index_of_impl(this, BorrowedItem::Word(value as usize), index, found)
    }

    pub(crate) unsafe fn index_of_impl(
        this: *mut c_void,
        needle: BorrowedItem,
        index: *mut u32,
        found: *mut bool,
    ) -> HRESULT {
        if this.is_null() || index.is_null() || found.is_null() || needle.is_null_bytes() {
            return E_POINTER;
        }
        let me = Self::from_vector_ptr(this);
        // Empty-only aggregates lower to one pointer, but have no value storage.
        if me.spec.is_empty_only() {
            return E_NOTIMPL;
        }
        match me.find_position(this, needle) {
            Ok(Some(pos)) => {
                *index = pos as u32;
                *found = true;
                S_OK
            }
            Ok(None) => {
                *index = 0;
                *found = false;
                S_OK
            }
            Err(hr) => hr,
        }
    }

    unsafe extern "system" fn set_at(this: *mut c_void, index: u32, value: *mut c_void) -> HRESULT {
        Self::set_at_impl(this, index, BorrowedItem::Word(value as usize))
    }

    pub(crate) unsafe fn set_at_impl(this: *mut c_void, index: u32, item: BorrowedItem) -> HRESULT {
        if this.is_null() || item.is_null_bytes() {
            return E_POINTER;
        }
        let Some(_keep_alive) = Self::retain_mutation(this) else {
            return E_POINTER;
        };
        let me = Self::from_vector_ptr(this);
        if me.spec.is_empty_only() {
            let items = lock_or!(me.items, E_FAIL);
            return if (index as usize) >= items.len() {
                E_BOUNDS
            } else {
                E_NOTIMPL
            };
        }
        let staged = match StagedElement::stage(&me.spec, item) {
            Ok(staged) => staged,
            Err(hr) => return hr,
        };
        let (hr, unused, displaced) = {
            let mut items = lock_or!(me.items, E_FAIL);
            if (index as usize) >= items.len() {
                (E_BOUNDS, Some(staged), None)
            } else {
                let old = items.replace_staged_infallible(index as usize, staged);
                (S_OK, None, Some(old))
            }
        };
        drop((unused, displaced));
        if hr.is_err() {
            return hr;
        }
        me.notify_changed(COLLECTION_CHANGE_ITEM_CHANGED, index)
    }

    unsafe extern "system" fn insert_at(
        this: *mut c_void,
        index: u32,
        value: *mut c_void,
    ) -> HRESULT {
        Self::insert_at_impl(this, index, BorrowedItem::Word(value as usize))
    }

    pub(crate) unsafe fn insert_at_impl(
        this: *mut c_void,
        index: u32,
        item: BorrowedItem,
    ) -> HRESULT {
        if this.is_null() || item.is_null_bytes() {
            return E_POINTER;
        }
        let Some(_keep_alive) = Self::retain_mutation(this) else {
            return E_POINTER;
        };
        let me = Self::from_vector_ptr(this);
        if me.spec.is_empty_only() {
            let items = lock_or!(me.items, E_FAIL);
            return if (index as usize) > items.len() {
                E_BOUNDS
            } else {
                E_NOTIMPL
            };
        }
        let staged = match StagedElement::stage(&me.spec, item) {
            Ok(staged) => staged,
            Err(hr) => return hr,
        };
        let (hr, unused) = {
            let mut items = lock_or!(me.items, E_FAIL);
            if (index as usize) > items.len() {
                (E_BOUNDS, Some(staged))
            } else if let Err(hr) = items.reserve_one() {
                (hr, Some(staged))
            } else {
                items.insert_staged_reserved(index as usize, staged);
                (S_OK, None)
            }
        };
        drop(unused);
        if hr.is_err() {
            return hr;
        }
        me.notify_changed(COLLECTION_CHANGE_ITEM_INSERTED, index)
    }

    unsafe extern "system" fn remove_at(this: *mut c_void, index: u32) -> HRESULT {
        let Some(_keep_alive) = Self::retain_mutation(this) else {
            return E_POINTER;
        };
        let me = Self::from_vector_ptr(this);
        let slot = match RemovalSlot::prepare(&me.spec) {
            Ok(slot) => slot,
            Err(hr) => return hr,
        };
        let (hr, removed) = {
            let mut items = lock_or!(me.items, E_FAIL);
            if (index as usize) >= items.len() {
                (E_BOUNDS, None)
            } else {
                (S_OK, Some(items.remove_with_slot(index as usize, slot)))
            }
        };
        drop(removed);
        if hr.is_err() {
            return hr;
        }
        me.notify_changed(COLLECTION_CHANGE_ITEM_REMOVED, index)
    }

    unsafe extern "system" fn append(this: *mut c_void, value: *mut c_void) -> HRESULT {
        Self::append_impl(this, BorrowedItem::Word(value as usize))
    }

    pub(crate) unsafe fn append_impl(this: *mut c_void, item: BorrowedItem) -> HRESULT {
        if this.is_null() || item.is_null_bytes() {
            return E_POINTER;
        }
        let Some(_keep_alive) = Self::retain_mutation(this) else {
            return E_POINTER;
        };
        let me = Self::from_vector_ptr(this);
        if me.spec.is_empty_only() {
            return E_NOTIMPL;
        }
        let staged = match StagedElement::stage(&me.spec, item) {
            Ok(staged) => staged,
            Err(hr) => return hr,
        };
        let (result, unused) = {
            let mut items = lock_or!(me.items, E_FAIL);
            if let Err(hr) = items.reserve_one() {
                (Err(hr), Some(staged))
            } else {
                let index = items.len() as u32;
                items.push_staged_reserved(staged);
                (Ok(index), None)
            }
        };
        drop(unused);
        let index = match result {
            Ok(index) => index,
            Err(hr) => return hr,
        };
        me.notify_changed(COLLECTION_CHANGE_ITEM_INSERTED, index)
    }

    unsafe extern "system" fn remove_at_end(this: *mut c_void) -> HRESULT {
        let Some(_keep_alive) = Self::retain_mutation(this) else {
            return E_POINTER;
        };
        let me = Self::from_vector_ptr(this);
        let slot = match RemovalSlot::prepare(&me.spec) {
            Ok(slot) => slot,
            Err(hr) => return hr,
        };
        let (result, removed) = {
            let mut items = lock_or!(me.items, E_FAIL);
            if items.is_empty() {
                (Err(E_BOUNDS), None)
            } else {
                let index = (items.len() - 1) as u32;
                let removed = items.pop_with_slot(slot);
                (Ok(index), removed)
            }
        };
        drop(removed);
        let index = match result {
            Ok(index) => index,
            Err(hr) => return hr,
        };
        me.notify_changed(COLLECTION_CHANGE_ITEM_REMOVED, index)
    }

    unsafe extern "system" fn clear(this: *mut c_void) -> HRESULT {
        let Some(_keep_alive) = Self::retain_mutation(this) else {
            return E_POINTER;
        };
        let me = Self::from_vector_ptr(this);
        let old_items = lock_or!(me.items, E_FAIL).take_all();
        drop(old_items);
        me.notify_changed(COLLECTION_CHANGE_RESET, 0)
    }

    unsafe extern "system" fn get_many(
        this: *mut c_void,
        start_index: u32,
        capacity: u32,
        items_out: *mut *mut c_void,
        actual: *mut u32,
    ) -> HRESULT {
        if this.is_null() || actual.is_null() || (capacity > 0 && items_out.is_null()) {
            return E_POINTER;
        }
        let me = Self::from_vector_ptr(this);
        let items = lock_or!(me.items, E_FAIL);
        let start = start_index as usize;
        if start > items.len() {
            *actual = 0;
            return S_OK;
        }
        let count = std::cmp::min(capacity as usize, items.len() - start);
        if count > 0
            && let Err(hr) = items.write_many_out(start, count, items_out.cast::<u8>())
        {
            *actual = 0;
            return hr;
        }
        *actual = count as u32;
        S_OK
    }

    unsafe extern "system" fn replace_all(
        this: *mut c_void,
        count: u32,
        values: *const *mut c_void,
    ) -> HRESULT {
        if this.is_null() || (count > 0 && values.is_null()) {
            return E_POINTER;
        }
        let Some(_keep_alive) = Self::retain_mutation(this) else {
            return E_POINTER;
        };
        let me = Self::from_vector_ptr(this);
        if count > 0 && me.spec.is_empty_only() {
            return E_NOTIMPL;
        }
        let replacement = if count == 0 {
            match ElementStorage::with_capacity(me.spec.clone(), 0) {
                Ok(storage) => storage,
                Err(hr) => return hr,
            }
        } else {
            match ElementStorage::from_abi_array(
                me.spec.clone(),
                count as usize,
                values.cast::<u8>(),
            ) {
                Ok(storage) => storage,
                Err(hr) => return hr,
            }
        };
        let old_items = {
            let mut items = lock_or!(me.items, E_FAIL);
            std::mem::replace(&mut *items, replacement)
        };
        drop(old_items);
        me.notify_changed(COLLECTION_CHANGE_RESET, 0)
    }

    // ------------------------------------------------------------------
    // IVectorView<T> — live read-only view over the same items
    // ------------------------------------------------------------------

    unsafe extern "system" fn view_get_at(
        this: *mut c_void,
        index: u32,
        result: *mut *mut c_void,
    ) -> HRESULT {
        if this.is_null() || result.is_null() {
            return E_POINTER;
        }
        let me = Self::from_view_ptr(this);
        let items = lock_or!(me.items, E_FAIL);
        if (index as usize) >= items.len() {
            return E_BOUNDS;
        }
        match items.write_out(index as usize, result.cast::<u8>()) {
            Ok(()) => S_OK,
            Err(hr) => hr,
        }
    }

    unsafe extern "system" fn view_get_size(this: *mut c_void, result: *mut u32) -> HRESULT {
        if this.is_null() || result.is_null() {
            return E_POINTER;
        }
        let me = Self::from_view_ptr(this);
        *result = lock_or!(me.items, E_FAIL).len() as u32;
        S_OK
    }

    unsafe extern "system" fn view_index_of(
        this: *mut c_void,
        value: *mut c_void,
        index: *mut u32,
        found: *mut bool,
    ) -> HRESULT {
        Self::view_index_of_impl(this, BorrowedItem::Word(value as usize), index, found)
    }

    pub(crate) unsafe fn view_index_of_impl(
        this: *mut c_void,
        needle: BorrowedItem,
        index: *mut u32,
        found: *mut bool,
    ) -> HRESULT {
        if this.is_null() || index.is_null() || found.is_null() || needle.is_null_bytes() {
            return E_POINTER;
        }
        let me = Self::from_view_ptr(this);
        if me.spec.is_empty_only() {
            return E_NOTIMPL;
        }
        match me.find_position(this, needle) {
            Ok(Some(pos)) => {
                *index = pos as u32;
                *found = true;
                S_OK
            }
            Ok(None) => {
                *index = 0;
                *found = false;
                S_OK
            }
            Err(hr) => hr,
        }
    }

    unsafe extern "system" fn view_get_many(
        this: *mut c_void,
        start_index: u32,
        capacity: u32,
        items_out: *mut *mut c_void,
        actual: *mut u32,
    ) -> HRESULT {
        if this.is_null() || actual.is_null() || (capacity > 0 && items_out.is_null()) {
            return E_POINTER;
        }
        let me = Self::from_view_ptr(this);
        let items = lock_or!(me.items, E_FAIL);
        let start = start_index as usize;
        if start > items.len() {
            *actual = 0;
            return S_OK;
        }
        let count = std::cmp::min(capacity as usize, items.len() - start);
        if count > 0
            && let Err(hr) = items.write_many_out(start, count, items_out.cast::<u8>())
        {
            *actual = 0;
            return hr;
        }
        *actual = count as u32;
        S_OK
    }
}

// `Mutex<ElementStorage>` drops its inner `ElementStorage` unconditionally,
// including if the mutex was poisoned.

// ======================================================================
// SingleThreadedVectorView
// ======================================================================

#[repr(C)]
pub(crate) struct SingleThreadedVectorView {
    vtable_iterable: *const IterableVtbl,
    vtable_view: *const VectorViewVtbl,
    ref_count: windows_core::imp::RefCount,
    items: ElementStorage,
    spec: ElementSpec,
    iids: VectorIids,
    vtables: Option<Arc<VectorVtables>>,
}

unsafe impl Send for SingleThreadedVectorView {}
unsafe impl Sync for SingleThreadedVectorView {}

impl SingleThreadedVectorView {
    const ITERABLE_VTBL: IterableVtbl = IterableVtbl {
        base: IInspectableVtbl {
            base: windows_core::IUnknown_Vtbl {
                QueryInterface: Self::qi_iterable,
                AddRef: Self::add_ref_iterable,
                Release: Self::release_iterable,
            },
            get_iids: Self::get_iids_stub,
            get_runtime_class_name: Self::get_runtime_class_name_stub,
            get_trust_level: Self::get_trust_level_stub,
        },
        first: Self::first,
    };

    pub(crate) const VIEW_VTBL: VectorViewVtbl = VectorViewVtbl {
        base: IInspectableVtbl {
            base: windows_core::IUnknown_Vtbl {
                QueryInterface: Self::qi_view,
                AddRef: Self::add_ref_view,
                Release: Self::release_view,
            },
            get_iids: Self::get_iids_stub2,
            get_runtime_class_name: Self::get_runtime_class_name_stub2,
            get_trust_level: Self::get_trust_level_stub2,
        },
        get_at: Self::get_at,
        get_size: Self::get_size,
        index_of: Self::index_of,
        get_many: Self::get_many,
    };

    fn create(
        items: ElementStorage,
        spec: ElementSpec,
        iids: VectorIids,
        vtables: Option<Arc<VectorVtables>>,
    ) -> IUnknown {
        let view = Box::new(Self {
            vtable_iterable: &Self::ITERABLE_VTBL,
            vtable_view: vtables
                .as_ref()
                .map_or(&Self::VIEW_VTBL, |tables| &tables.snapshot),
            ref_count: windows_core::imp::RefCount::new(1),
            items,
            spec,
            iids,
            vtables,
        });
        unsafe { IUnknown::from_raw(Box::into_raw(view) as *mut c_void) }
    }

    fn create_view_interface(
        items: ElementStorage,
        spec: ElementSpec,
        iids: VectorIids,
        vtables: Option<Arc<VectorVtables>>,
    ) -> IUnknown {
        let identity = Self::create(items, spec, iids, vtables).into_raw();
        // Safety: `SingleThreadedVectorView` is `#[repr(C)]` with `vtable_iterable` at
        // offset 0 and `vtable_view` (`IVectorView<T>`) at offset 1; `release_view`
        // recovers the base pointer before dropping `Box<SingleThreadedVectorView>`.
        let view_ptr = unsafe { (identity as *const *const c_void).add(1) as *mut c_void };
        unsafe { IUnknown::from_raw(view_ptr) }
    }

    dual_vtable_com!(
        iterable,
        view,
        vector_view,
        agile: |me: &Self| !me.spec.contains_com_references()
    );
    inspectable_stubs!(stub, stub2);

    // -- IIterable<T> --

    unsafe extern "system" fn first(this: *mut c_void, result: *mut *mut c_void) -> HRESULT {
        if this.is_null() || result.is_null() {
            return E_POINTER;
        }
        let me = Self::from_iterable_ptr(this);
        let snapshot = match me.items.try_clone_without_identities() {
            Ok(snapshot) => snapshot,
            Err(hr) => return hr,
        };
        let iter = SingleThreadedIterator::create(
            snapshot,
            me.iids.iterator,
            !me.spec.contains_com_references(),
        );
        *result = iter.into_raw();
        S_OK
    }

    // -- IVectorView<T> --

    unsafe extern "system" fn get_at(
        this: *mut c_void,
        index: u32,
        result: *mut *mut c_void,
    ) -> HRESULT {
        if this.is_null() || result.is_null() {
            return E_POINTER;
        }
        let me = Self::from_view_ptr(this);
        if (index as usize) >= me.items.len() {
            return E_BOUNDS;
        }
        match me.items.write_out(index as usize, result.cast::<u8>()) {
            Ok(()) => S_OK,
            Err(hr) => hr,
        }
    }

    unsafe extern "system" fn get_size(this: *mut c_void, result: *mut u32) -> HRESULT {
        if this.is_null() || result.is_null() {
            return E_POINTER;
        }
        let me = Self::from_view_ptr(this);
        *result = me.items.len() as u32;
        S_OK
    }

    unsafe extern "system" fn index_of(
        this: *mut c_void,
        value: *mut c_void,
        index: *mut u32,
        found: *mut bool,
    ) -> HRESULT {
        Self::index_of_impl(this, BorrowedItem::Word(value as usize), index, found)
    }

    pub(crate) unsafe fn index_of_impl(
        this: *mut c_void,
        needle: BorrowedItem,
        index: *mut u32,
        found: *mut bool,
    ) -> HRESULT {
        if this.is_null() || index.is_null() || found.is_null() || needle.is_null_bytes() {
            return E_POINTER;
        }
        let me = Self::from_view_ptr(this);
        if me.spec.is_empty_only() {
            return E_NOTIMPL;
        }
        if let Some(pos) = me.items.try_position_cached(needle) {
            if let Some(pos) = pos {
                *index = pos as u32;
                *found = true;
            } else {
                *index = 0;
                *found = false;
            }
            return S_OK;
        }
        let _keep_alive = IUnknown::from_raw_borrowed(&this).map(Clone::clone);
        let resolved = match ResolvedNeedle::resolve(&me.spec, needle) {
            Ok(resolved) => resolved,
            Err(hr) => return hr,
        };
        if let Some(pos) = me.items.position(resolved.as_ref()) {
            *index = pos as u32;
            *found = true;
        } else {
            *index = 0;
            *found = false;
        }
        S_OK
    }

    unsafe extern "system" fn get_many(
        this: *mut c_void,
        start_index: u32,
        capacity: u32,
        items_out: *mut *mut c_void,
        actual: *mut u32,
    ) -> HRESULT {
        if this.is_null() || actual.is_null() || (capacity > 0 && items_out.is_null()) {
            return E_POINTER;
        }
        let me = Self::from_view_ptr(this);
        let start = start_index as usize;
        if start > me.items.len() {
            *actual = 0;
            return S_OK;
        }
        let count = std::cmp::min(capacity as usize, me.items.len() - start);
        if count > 0
            && let Err(hr) = me
                .items
                .write_many_out(start, count, items_out.cast::<u8>())
        {
            *actual = 0;
            return hr;
        }
        *actual = count as u32;
        S_OK
    }
}

// ======================================================================
// SingleThreadedIterator
// ======================================================================

#[repr(C)]
pub(crate) struct SingleThreadedIterator {
    vtable: *const IteratorVtbl,
    ref_count: windows_core::imp::RefCount,
    items: ElementStorage,
    cursor: Mutex<usize>,
    iid_iterator: GUID,
    agile: bool,
}

unsafe impl Send for SingleThreadedIterator {}
unsafe impl Sync for SingleThreadedIterator {}

impl SingleThreadedIterator {
    const VTBL: IteratorVtbl = IteratorVtbl {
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
        get_current: Self::get_current,
        get_has_current: Self::get_has_current,
        move_next: Self::move_next,
        get_many: Self::get_many,
    };

    pub(crate) fn create(items: ElementStorage, iid_iterator: GUID, agile: bool) -> IUnknown {
        let iter = Box::new(Self {
            vtable: &Self::VTBL,
            ref_count: windows_core::imp::RefCount::new(1),
            items,
            cursor: Mutex::new(0),
            iid_iterator,
            agile,
        });
        unsafe { IUnknown::from_raw(Box::into_raw(iter) as *mut c_void) }
    }

    single_vtable_com!(|me: &Self| me.iid_iterator, agile: |me: &Self| me.agile);
    inspectable_stubs!(stub);

    unsafe extern "system" fn get_current(this: *mut c_void, result: *mut *mut c_void) -> HRESULT {
        if this.is_null() || result.is_null() {
            return E_POINTER;
        }
        let me = &*(this as *const Self);
        let cursor = *lock_or!(me.cursor, E_FAIL);
        if cursor >= me.items.len() {
            return E_BOUNDS;
        }
        match me.items.write_out(cursor, result.cast::<u8>()) {
            Ok(()) => S_OK,
            Err(hr) => hr,
        }
    }

    unsafe extern "system" fn get_has_current(this: *mut c_void, result: *mut bool) -> HRESULT {
        if this.is_null() || result.is_null() {
            return E_POINTER;
        }
        let me = &*(this as *const Self);
        *result = *lock_or!(me.cursor, E_FAIL) < me.items.len();
        S_OK
    }

    unsafe extern "system" fn move_next(this: *mut c_void, result: *mut bool) -> HRESULT {
        if this.is_null() || result.is_null() {
            return E_POINTER;
        }
        let me = &*(this as *const Self);
        let mut cursor = lock_or!(me.cursor, E_FAIL);
        if *cursor < me.items.len() {
            *cursor += 1;
        }
        *result = *cursor < me.items.len();
        S_OK
    }

    unsafe extern "system" fn get_many(
        this: *mut c_void,
        capacity: u32,
        items_out: *mut *mut c_void,
        actual: *mut u32,
    ) -> HRESULT {
        if this.is_null() || actual.is_null() || (capacity > 0 && items_out.is_null()) {
            return E_POINTER;
        }
        let me = &*(this as *const Self);
        let mut cursor = lock_or!(me.cursor, E_FAIL);
        let remaining = me.items.len().saturating_sub(*cursor);
        let count = std::cmp::min(capacity as usize, remaining);
        if count > 0
            && let Err(hr) = me
                .items
                .write_many_out(*cursor, count, items_out.cast::<u8>())
        {
            *actual = 0;
            return hr;
        }
        *cursor += count;
        *actual = count as u32;
        S_OK
    }
}

// ======================================================================
// Public API
// ======================================================================

struct BuiltVectorStorage {
    storage: ElementStorage,
    spec: ElementSpec,
    vtables: Option<Arc<VectorVtables>>,
}

fn build_vector_storage_from_values(
    items: &[crate::WinRTValue],
    element_type: &crate::TypeHandle,
    iids: &VectorIids,
) -> crate::Result<BuiltVectorStorage> {
    let plan = ElementPlan::new(element_type)?;
    if *iids != element_type.table().try_vector_iids(element_type)? {
        return Err(crate::Error::InvalidCollectionValue(
            "collection IIDs matching the declared element type",
        ));
    }
    let vtables = VectorVtables::for_spec(plan.spec())?;
    let mut storage = ElementStorage::with_capacity(plan.spec().clone(), items.len())
        .map_err(|hr| crate::Error::WindowsError(windows_core::Error::from_hresult(hr)))?;
    for item in items {
        let validated = plan.validate_input(item)?;
        storage
            .push_validated(validated)
            .map_err(|hr| crate::Error::WindowsError(windows_core::Error::from_hresult(hr)))?;
    }
    crate::apartment::ensure_winrt_apartment()?;
    Ok(BuiltVectorStorage {
        storage,
        spec: plan.spec().clone(),
        vtables,
    })
}

/// Create an IVector<T> COM object from WinRTValue items.
///
/// Validates the complete IID set, exact element types, native argument ABI,
/// and ownership before publication. Supports all WinRT scalar types (including
/// `f32`, `f64`, `GUID`, and x86 `i64`/`u64`), `HSTRING`, COM references, and
/// validated structs of any size (both POD and non-POD recursively containing
/// `HSTRING` and/or COM references) across x64, ARM64, and i686.
/// Struct fields compare by value, ignoring padding (`HSTRING` by content, COM
/// references by canonical `IUnknown` identity plus boxed `IPropertyValue`
/// string equivalence, floating values numerically with `+0 == -0` and
/// `NaN != NaN`).
pub fn create_vector_from_values(
    items: &[crate::WinRTValue],
    element_type: &crate::TypeHandle,
    iids: VectorIids,
) -> crate::Result<IUnknown> {
    let built = build_vector_storage_from_values(items, element_type, &iids)?;
    Ok(new_vector(built.storage, built.spec, iids, built.vtables))
}

/// Create an `IVector<T>` COM object from `WinRTValue` items and wrap it with
/// verified provenance for its offset-0 `IIterable<T>` (`IInspectable`-rooted) vtable.
pub fn create_vector_value_from_values(
    items: &[crate::WinRTValue],
    element_type: &crate::TypeHandle,
    iids: VectorIids,
) -> crate::Result<crate::WinRTValue> {
    let iterable_iid = iids.iterable;
    let vector = create_vector_from_values(items, element_type, iids)?;
    // Safety: `SingleThreadedVector` is a Rust `#[repr(C)]` struct whose offset-0
    // vtable is `ITERABLE_VTBL` (inheriting `IInspectableVtbl`) and `create_vector_from_values`
    // validated `iids == element_type.table().try_vector_iids(element_type)?`.
    Ok(unsafe { crate::WinRTValue::object_from_verified_abi(vector, iterable_iid, true) })
}

/// Directly construct an immutable, read-only `IVectorView<T>` snapshot
/// (`SingleThreadedVectorView`) from validated items in one step, without
/// allocating an intermediate mutable `SingleThreadedVector`.
///
/// The returned `IUnknown` points directly to the `IVectorView<T>` vtable
/// (matching `SingleThreadedVector::get_view`), supports `QueryInterface` for
/// `iids.vector_view`, `iids.iterable`, `IInspectable`, and `IUnknown`, and
/// rejects `QueryInterface` for `iids.vector` and `iids.observable_vector`.
pub fn create_vector_view_from_values(
    items: &[crate::WinRTValue],
    element_type: &crate::TypeHandle,
    iids: VectorIids,
) -> crate::Result<IUnknown> {
    let built = build_vector_storage_from_values(items, element_type, &iids)?;
    Ok(SingleThreadedVectorView::create_view_interface(
        built.storage,
        built.spec,
        iids,
        built.vtables,
    ))
}

/// Directly construct an immutable `IVectorView<T>` COM object and wrap it with
/// verified provenance (`known_iid = iids.vector_view`, `is_inspectable = true`).
pub fn create_vector_view_value_from_values(
    items: &[crate::WinRTValue],
    element_type: &crate::TypeHandle,
    iids: VectorIids,
) -> crate::Result<crate::WinRTValue> {
    let vector_view_iid = iids.vector_view;
    let view = create_vector_view_from_values(items, element_type, iids)?;
    // Safety: `create_vector_view_from_values` returns the offset-1 `VIEW_VTBL`
    // (`IVectorView<T>`, inheriting `IInspectableVtbl`) pointer after validating
    // `iids == element_type.table().try_vector_iids(element_type)?`.
    Ok(unsafe { crate::WinRTValue::object_from_verified_abi(view, vector_view_iid, true) })
}

/// Create an IVector<T> COM object from a Vec of IUnknown items (reference types).
///
/// This metadata-free constructor compares COM pointers strictly by raw pointer
/// identity without invoking `QueryInterface` or `IPropertyValue`. Prefer
/// [`create_vector_from_values`] for checked construction and canonical
/// `IUnknown` + boxed-string equality.
///
/// # Safety
///
/// All IIDs must be the complete collection IID set for the same COM-reference
/// element type, never a scalar, HSTRING, or struct. Each item must already be
/// adjusted to that element's interface (IInspectable for Object). The collection
/// transfers these owned references and returns that same interface view.
pub unsafe fn create_vector(items: Vec<IUnknown>, iids: VectorIids) -> IUnknown {
    let spec = ElementSpec::raw_object();
    let storage = ElementStorage::from_objects_untracked(items);
    new_vector(storage, spec, iids, None)
}

/// Create an IVector<T> COM object from raw POD value bytes.
///
/// This metadata-free constructor compares packed bytes, including padding,
/// rather than typed struct fields. Prefer [`create_vector_from_values`] for
/// checked construction and metadata-directed value equality.
///
/// # Safety
///
/// All IIDs, `elem_size`, and bytes must describe exactly the same native POD
/// type. Bytes must contain valid initialized values, with no owned fields.
/// By-value arguments must lower to one integer word on this target (never an
/// ARM64 HFA). Empty large values are allowed only when by-value T lowers to a
/// single indirect pointer: x64 aggregates, or ARM64 non-HFA aggregates >16 bytes.
/// No large values may subsequently be stored; their value-taking methods reject.
///
/// # Panics
///
/// Panics for unsupported sizes or any item whose length differs from `elem_size`.
pub unsafe fn create_value_vector(
    items: Vec<Vec<u8>>,
    elem_size: usize,
    iids: VectorIids,
) -> IUnknown {
    let spec = ElementSpec::raw_value(elem_size, items.is_empty());
    assert!(
        items.iter().all(|bytes| bytes.len() == elem_size),
        "create_value_vector: every item must match the declared element size"
    );
    let packed: Vec<usize> = items
        .iter()
        .map(|bytes| {
            let mut val: usize = 0;
            unsafe {
                std::ptr::copy_nonoverlapping(
                    bytes.as_ptr(),
                    &mut val as *mut usize as *mut u8,
                    elem_size,
                );
            }
            val
        })
        .collect();
    let storage = ElementStorage::from_raw_words(packed, spec.clone());
    new_vector(storage, spec, iids, None)
}

fn new_vector(
    items: ElementStorage,
    spec: ElementSpec,
    iids: VectorIids,
    vtables: Option<Arc<VectorVtables>>,
) -> IUnknown {
    let vector = Box::new(SingleThreadedVector {
        vtable_iterable: &SingleThreadedVector::ITERABLE_VTBL,
        vtable_vector: vtables
            .as_ref()
            .map_or(&SingleThreadedVector::VECTOR_VTBL, |tables| &tables.vector),
        vtable_view: vtables
            .as_ref()
            .map_or(&SingleThreadedVector::VIEW_VTBL, |tables| &tables.live),
        vtable_observable: &SingleThreadedVector::OBSERVABLE_VTBL,
        ref_count: windows_core::imp::RefCount::new(1),
        items: Mutex::new(items),
        handlers: Mutex::new(HashMap::new()),
        next_token: AtomicI64::new(1),
        spec,
        iids,
        vtables,
    });
    unsafe { IUnknown::from_raw(Box::into_raw(vector) as *mut c_void) }
}

// ======================================================================
// Tests
// ======================================================================

#[cfg(test)]
#[path = "vector_bulk_tests.rs"]
mod bulk_tests;

#[cfg(test)]
#[path = "vector_abi_tests.rs"]
mod abi_tests;

#[cfg(test)]
#[path = "vector_owned_struct_tests.rs"]
mod owned_struct_tests;

#[cfg(test)]
#[allow(unused_must_use)]
mod tests {
    use super::*;
    fn checked_object_vector(items: Vec<IUnknown>, iids: VectorIids) -> IUnknown {
        let table = crate::MetadataTable::new();
        let values = items
            .into_iter()
            .map(crate::WinRTValue::object)
            .collect::<Vec<_>>();
        create_vector_from_values(&values, &table.object(), iids).unwrap()
    }
    use crate::metadata_table::MetadataTable;

    #[test]
    fn test_vector_basic_operations() {
        // Create a vector of IUnknown items using Uri objects
        crate::test_apartment::initialize_mta();

        let table = MetadataTable::new();
        let iids = table.vector_iids(&table.object());

        // Create Uri objects as test items
        let uri1 =
            windows::Foundation::Uri::CreateUri(windows_core::h!("https://example.com/1")).unwrap();
        let uri2 =
            windows::Foundation::Uri::CreateUri(windows_core::h!("https://example.com/2")).unwrap();
        let uri3 =
            windows::Foundation::Uri::CreateUri(windows_core::h!("https://example.com/3")).unwrap();

        let items: Vec<IUnknown> = vec![
            uri1.cast().unwrap(),
            uri2.cast().unwrap(),
            uri3.cast().unwrap(),
        ];

        let vector = checked_object_vector(items, iids.clone());

        // Test QI for IVector
        let mut vec_ptr = std::ptr::null_mut();
        unsafe { vector.query(&iids.vector, &mut vec_ptr) }
            .ok()
            .unwrap();
        assert!(!vec_ptr.is_null());

        // Test QI for IIterable
        let mut iter_ptr = std::ptr::null_mut();
        unsafe { vector.query(&iids.iterable, &mut iter_ptr) }
            .ok()
            .unwrap();
        assert!(!iter_ptr.is_null());

        // Test get_Size via raw vtable call
        let vec_obj = unsafe { IUnknown::from_raw(vec_ptr) };
        let vtbl = unsafe { *(vec_ptr as *const *const VectorVtbl) };
        let mut size: u32 = 0;
        let hr = unsafe { ((*vtbl).get_size)(vec_ptr, &mut size) };
        assert_eq!(hr, S_OK);
        assert_eq!(size, 3);

        // Test get_At
        let mut item_ptr: *mut c_void = std::ptr::null_mut();
        let hr = unsafe { ((*vtbl).get_at)(vec_ptr, 0, &mut item_ptr) };
        assert_eq!(hr, S_OK);
        assert!(!item_ptr.is_null());
        // Release the item
        let _ = unsafe { IUnknown::from_raw(item_ptr) };

        // Test get_At out of bounds
        let hr = unsafe { ((*vtbl).get_at)(vec_ptr, 10, &mut item_ptr) };
        assert_eq!(hr, E_BOUNDS);

        // Release vector interface ref
        drop(vec_obj);
        // Release iterable interface ref
        let _ = unsafe { IUnknown::from_raw(iter_ptr) };
    }

    #[test]
    fn test_observable_vector_notifications() {
        use std::sync::Arc;

        crate::test_apartment::initialize_mta();
        let table = MetadataTable::new();
        let object_type = table.object();
        let iids = table.vector_iids(&object_type);
        let vector = checked_object_vector(Vec::new(), iids.clone());
        let changes = Arc::new(Mutex::new(Vec::<(i32, u32)>::new()));
        let callback_changes = changes.clone();
        let args_type = table.interface(IID_IVECTOR_CHANGED_EVENT_ARGS);
        let handler = crate::delegate::create_delegate(
            iids.vector_changed_handler,
            vec![table.object(), args_type],
            Box::new(move |args| {
                let event_args = args[1].as_object().unwrap();
                let mut raw_args = std::ptr::null_mut();
                unsafe {
                    event_args
                        .query(&IID_IVECTOR_CHANGED_EVENT_ARGS, &mut raw_args)
                        .ok()
                        .unwrap();
                }
                let args_object = unsafe { IUnknown::from_raw(raw_args) };
                let vtable =
                    unsafe { *(args_object.as_raw() as *const *const VectorChangedEventArgsVtbl) };
                let mut change = -1;
                let mut index = u32::MAX;
                assert_eq!(
                    unsafe { ((*vtable).get_collection_change)(args_object.as_raw(), &mut change) },
                    S_OK,
                );
                assert_eq!(
                    unsafe { ((*vtable).get_index)(args_object.as_raw(), &mut index,) },
                    S_OK,
                );
                callback_changes.lock().unwrap().push((change, index));
                S_OK
            }),
        );

        let mut observable_ptr = std::ptr::null_mut();
        unsafe {
            vector
                .query(&iids.observable_vector, &mut observable_ptr)
                .ok()
                .unwrap();
        }
        let observable = unsafe { IUnknown::from_raw(observable_ptr) };
        let observable_vtable =
            unsafe { *(observable.as_raw() as *const *const ObservableVectorVtbl) };
        let mut token = 0i64;
        assert_eq!(
            unsafe {
                ((*observable_vtable).add_vector_changed)(
                    observable.as_raw(),
                    handler.as_raw(),
                    &mut token,
                )
            },
            S_OK,
        );

        let mut vector_ptr = std::ptr::null_mut();
        unsafe {
            vector.query(&iids.vector, &mut vector_ptr).ok().unwrap();
        }
        let mutable = unsafe { IUnknown::from_raw(vector_ptr) };
        let vector_vtable = unsafe { *(mutable.as_raw() as *const *const VectorVtbl) };
        let uri = |suffix: &str| {
            windows::Foundation::Uri::CreateUri(&windows_core::HSTRING::from(format!(
                "https://example.com/{suffix}",
            )))
            .unwrap()
            .cast::<IUnknown>()
            .unwrap()
        };
        let first = uri("first");
        let second = uri("second");
        let inserted = uri("inserted");

        assert_eq!(
            unsafe { ((*vector_vtable).append)(mutable.as_raw(), first.as_raw(),) },
            S_OK,
        );
        assert_eq!(
            unsafe { ((*vector_vtable).set_at)(mutable.as_raw(), 0, second.as_raw(),) },
            S_OK,
        );
        assert_eq!(
            unsafe { ((*vector_vtable).insert_at)(mutable.as_raw(), 0, inserted.as_raw(),) },
            S_OK,
        );
        assert_eq!(
            unsafe { ((*vector_vtable).remove_at)(mutable.as_raw(), 1,) },
            S_OK,
        );
        assert_eq!(unsafe { ((*vector_vtable).clear)(mutable.as_raw()) }, S_OK,);

        assert_eq!(
            changes.lock().unwrap().as_slice(),
            [
                (COLLECTION_CHANGE_ITEM_INSERTED, 0),
                (COLLECTION_CHANGE_ITEM_CHANGED, 0),
                (COLLECTION_CHANGE_ITEM_INSERTED, 0),
                (COLLECTION_CHANGE_ITEM_REMOVED, 1),
                (COLLECTION_CHANGE_RESET, 0),
            ],
        );

        assert_eq!(
            unsafe { ((*observable_vtable).remove_vector_changed)(observable.as_raw(), token,) },
            S_OK,
        );
        let after_remove = uri("after-remove");
        assert_eq!(
            unsafe { ((*vector_vtable).append)(mutable.as_raw(), after_remove.as_raw(),) },
            S_OK,
        );
        assert_eq!(changes.lock().unwrap().len(), 5);
    }

    #[test]
    fn test_observable_vector_allows_reentrant_unsubscribe_and_mutation() {
        use std::sync::{
            Arc,
            atomic::{AtomicI64, AtomicUsize, Ordering},
        };

        crate::test_apartment::initialize_mta();
        let table = MetadataTable::new();
        let iids = table.vector_iids(&table.object());
        let vector = checked_object_vector(Vec::new(), iids.clone());
        let mut observable_ptr = std::ptr::null_mut();
        let mut vector_ptr = std::ptr::null_mut();
        unsafe {
            vector
                .query(&iids.observable_vector, &mut observable_ptr)
                .ok()
                .unwrap();
            vector.query(&iids.vector, &mut vector_ptr).ok().unwrap();
        }
        let observable = unsafe { IUnknown::from_raw(observable_ptr) };
        let mutable = unsafe { IUnknown::from_raw(vector_ptr) };
        let observable_raw = observable.as_raw() as usize;
        let vector_raw = mutable.as_raw() as usize;
        let token = Arc::new(AtomicI64::new(0));
        let callback_token = token.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let callback_calls = calls.clone();
        let reentrant_item =
            windows::Foundation::Uri::CreateUri(windows_core::h!("https://example.com/reentrant"))
                .unwrap()
                .cast::<IUnknown>()
                .unwrap();
        let reentrant_raw = reentrant_item.as_raw() as usize;
        let handler = crate::delegate::create_delegate(
            iids.vector_changed_handler,
            vec![
                table.object(),
                table.interface(IID_IVECTOR_CHANGED_EVENT_ARGS),
            ],
            Box::new(move |_args| {
                callback_calls.fetch_add(1, Ordering::SeqCst);
                let observable_ptr = observable_raw as *mut c_void;
                let observable_vtable =
                    unsafe { *(observable_ptr as *const *const ObservableVectorVtbl) };
                assert_eq!(
                    unsafe {
                        ((*observable_vtable).remove_vector_changed)(
                            observable_ptr,
                            callback_token.load(Ordering::SeqCst),
                        )
                    },
                    S_OK,
                );

                let vector_ptr = vector_raw as *mut c_void;
                let vector_vtable = unsafe { *(vector_ptr as *const *const VectorVtbl) };
                assert_eq!(
                    unsafe { ((*vector_vtable).append)(vector_ptr, reentrant_raw as *mut c_void,) },
                    S_OK,
                );
                S_OK
            }),
        );
        let observable_vtable =
            unsafe { *(observable.as_raw() as *const *const ObservableVectorVtbl) };
        let mut raw_token = 0i64;
        assert_eq!(
            unsafe {
                ((*observable_vtable).add_vector_changed)(
                    observable.as_raw(),
                    handler.as_raw(),
                    &mut raw_token,
                )
            },
            S_OK,
        );
        token.store(raw_token, Ordering::SeqCst);

        let initial =
            windows::Foundation::Uri::CreateUri(windows_core::h!("https://example.com/initial"))
                .unwrap()
                .cast::<IUnknown>()
                .unwrap();
        let vector_vtable = unsafe { *(mutable.as_raw() as *const *const VectorVtbl) };
        assert_eq!(
            unsafe { ((*vector_vtable).append)(mutable.as_raw(), initial.as_raw(),) },
            S_OK,
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let mut size = 0u32;
        assert_eq!(
            unsafe { ((*vector_vtable).get_size)(mutable.as_raw(), &mut size,) },
            S_OK,
        );
        assert_eq!(size, 2);
    }

    #[test]
    fn test_invalid_collection_value_returns_error() {
        let table = MetadataTable::new();
        let element_type = table.hstring();
        let iids = table.vector_iids(&element_type);
        let result = create_vector_from_values(&[crate::WinRTValue::I32(1)], &element_type, iids);

        assert!(matches!(
            result,
            Err(crate::Error::InvalidCollectionValue("HSTRING"))
        ));
    }

    #[test]
    fn test_nonempty_large_struct_vector() {
        let table = MetadataTable::new();
        let rect = table.struct_type(
            "Windows.Graphics.RectInt32",
            &[
                table.i32_type(),
                table.i32_type(),
                table.i32_type(),
                table.i32_type(),
            ],
        );
        let iids = table.vector_iids(&rect);
        let mut data = rect.default_value();
        data.set_field(0, 10i32);
        data.set_field(1, 20i32);
        data.set_field(2, 30i32);
        data.set_field(3, 40i32);
        let item = crate::WinRTValue::Struct(data);

        let object = create_vector_from_values(&[item], &rect, iids).unwrap();
        let vector: windows_collections::IVector<windows::Graphics::RectInt32> =
            object.cast().unwrap();
        assert_eq!(vector.Size().unwrap(), 1);
        assert_eq!(
            vector.GetAt(0).unwrap(),
            windows::Graphics::RectInt32 {
                X: 10,
                Y: 20,
                Width: 30,
                Height: 40,
            }
        );
    }

    #[test]
    fn test_vector_iid_computation() {
        use windows::Foundation::Collections::{IObservableVector, VectorChangedEventHandler};
        use windows_core::HSTRING;

        let table = MetadataTable::new();

        // IVector<String> IID should match the known PIID computation
        let iids = table.vector_iids(&table.hstring());

        // Verify all IIDs are non-zero (they should be computed from SHA-1)
        assert_ne!(iids.iterable, GUID::zeroed());
        assert_ne!(iids.vector, GUID::zeroed());
        assert_ne!(iids.vector_view, GUID::zeroed());
        assert_ne!(iids.observable_vector, GUID::zeroed());
        assert_ne!(iids.vector_changed_handler, GUID::zeroed());
        assert_eq!(iids.observable_vector, IObservableVector::<HSTRING>::IID,);
        assert_eq!(
            iids.vector_changed_handler,
            VectorChangedEventHandler::<HSTRING>::IID,
        );
        assert_ne!(iids.iterator, GUID::zeroed());

        // All should be different from each other
        assert_ne!(iids.iterable, iids.vector);
        assert_ne!(iids.vector, iids.vector_view);
        assert_ne!(iids.vector_view, iids.iterator);
    }

    #[test]
    fn test_vector_append_and_clear() {
        crate::test_apartment::initialize_mta();

        let table = MetadataTable::new();
        let iids = table.vector_iids(&table.object());

        // Start with empty vector
        let vector = checked_object_vector(Vec::new(), iids.clone());

        // QI to IVector
        let mut vec_ptr = std::ptr::null_mut();
        unsafe { vector.query(&iids.vector, &mut vec_ptr) }
            .ok()
            .unwrap();
        let vtbl = unsafe { *(vec_ptr as *const *const VectorVtbl) };

        // Size should be 0
        let mut size: u32 = 0;
        unsafe { ((*vtbl).get_size)(vec_ptr, &mut size) };
        assert_eq!(size, 0);

        // Append an item
        let uri =
            windows::Foundation::Uri::CreateUri(windows_core::h!("https://example.com")).unwrap();
        let unk: IUnknown = uri.cast().unwrap();
        let raw = unk.clone().into_raw();
        unsafe { ((*vtbl).append)(vec_ptr, raw) };

        // Size should now be 1
        unsafe { ((*vtbl).get_size)(vec_ptr, &mut size) };
        assert_eq!(size, 1);

        // Clear
        unsafe { ((*vtbl).clear)(vec_ptr) };
        unsafe { ((*vtbl).get_size)(vec_ptr, &mut size) };
        assert_eq!(size, 0);

        let _ = unsafe { IUnknown::from_raw(vec_ptr) };
    }

    #[test]
    fn test_vector_iterator() {
        crate::test_apartment::initialize_mta();

        let table = MetadataTable::new();
        let iids = table.vector_iids(&table.object());

        let uri1 =
            windows::Foundation::Uri::CreateUri(windows_core::h!("https://example.com/1")).unwrap();
        let uri2 =
            windows::Foundation::Uri::CreateUri(windows_core::h!("https://example.com/2")).unwrap();

        let items: Vec<IUnknown> = vec![uri1.cast().unwrap(), uri2.cast().unwrap()];

        let vector = checked_object_vector(items, iids.clone());

        // QI to IIterable
        let mut iter_iface_ptr = std::ptr::null_mut();
        unsafe { vector.query(&iids.iterable, &mut iter_iface_ptr) }
            .ok()
            .unwrap();
        let iterable_vtbl = unsafe { *(iter_iface_ptr as *const *const IterableVtbl) };

        // Call First()
        let mut iterator_ptr: *mut c_void = std::ptr::null_mut();
        unsafe { ((*iterable_vtbl).first)(iter_iface_ptr, &mut iterator_ptr) };
        assert!(!iterator_ptr.is_null());

        let iter_vtbl = unsafe { *(iterator_ptr as *const *const IteratorVtbl) };

        // HasCurrent should be true
        let mut has_current = false;
        unsafe { ((*iter_vtbl).get_has_current)(iterator_ptr, &mut has_current) };
        assert!(has_current);

        // MoveNext
        let mut has_next = false;
        unsafe { ((*iter_vtbl).move_next)(iterator_ptr, &mut has_next) };
        assert!(has_next); // second item

        unsafe { ((*iter_vtbl).move_next)(iterator_ptr, &mut has_next) };
        assert!(!has_next); // past end

        let _ = unsafe { IUnknown::from_raw(iterator_ptr) };
        let _ = unsafe { IUnknown::from_raw(iter_iface_ptr) };
    }

    #[test]
    fn test_vector_qi_vector_view() {
        // DynVector must support QI for IVectorView (like C++/WinRT's single_threaded_vector)
        crate::test_apartment::initialize_mta();

        let table = MetadataTable::new();
        let iids = table.vector_iids(&table.object());

        let uri =
            windows::Foundation::Uri::CreateUri(windows_core::h!("https://example.com")).unwrap();
        let items: Vec<IUnknown> = vec![uri.cast().unwrap()];
        let vector = checked_object_vector(items, iids.clone());

        // QI for IVectorView should succeed
        let mut view_ptr = std::ptr::null_mut();
        unsafe { vector.query(&iids.vector_view, &mut view_ptr) }
            .ok()
            .unwrap();
        assert!(!view_ptr.is_null());

        // Read through IVectorView vtable
        let vtbl = unsafe { *(view_ptr as *const *const VectorViewVtbl) };
        let mut size: u32 = 0;
        let hr = unsafe { ((*vtbl).get_size)(view_ptr, &mut size) };
        assert_eq!(hr, S_OK);
        assert_eq!(size, 1);

        // GetAt through IVectorView
        let mut item_ptr: *mut c_void = std::ptr::null_mut();
        let hr = unsafe { ((*vtbl).get_at)(view_ptr, 0, &mut item_ptr) };
        assert_eq!(hr, S_OK);
        assert!(!item_ptr.is_null());
        let _ = unsafe { IUnknown::from_raw(item_ptr) };

        let _ = unsafe { IUnknown::from_raw(view_ptr) };
    }

    #[test]
    fn test_vector_get_view_returns_vector_view_ptr() {
        // get_view() must return an IVectorView pointer, not IIterable.
        // This was the root cause of ImageObjectExtractor E_NOINTERFACE.
        crate::test_apartment::initialize_mta();

        let table = MetadataTable::new();
        let iids = table.vector_iids(&table.object());

        let uri =
            windows::Foundation::Uri::CreateUri(windows_core::h!("https://example.com")).unwrap();
        let items: Vec<IUnknown> = vec![uri.cast().unwrap()];
        let vector = checked_object_vector(items, iids.clone());

        // QI to IVector to call get_view
        let mut vec_ptr = std::ptr::null_mut();
        unsafe { vector.query(&iids.vector, &mut vec_ptr) }
            .ok()
            .unwrap();
        let vtbl = unsafe { *(vec_ptr as *const *const VectorVtbl) };

        // Call get_view
        let mut view_ptr: *mut c_void = std::ptr::null_mut();
        let hr = unsafe { ((*vtbl).get_view)(vec_ptr, &mut view_ptr) };
        assert_eq!(hr, S_OK);
        assert!(!view_ptr.is_null());

        // The returned pointer MUST be usable as IVectorView directly (no QI needed)
        let view_vtbl = unsafe { *(view_ptr as *const *const VectorViewVtbl) };
        let mut size: u32 = 0;
        let hr = unsafe { ((*view_vtbl).get_size)(view_ptr, &mut size) };
        assert_eq!(hr, S_OK);
        assert_eq!(size, 1);

        // QI the view for IUnknown should also work (identity pointer)
        let view_unk = unsafe { IUnknown::from_raw_borrowed(&view_ptr) }.unwrap();
        let mut unk_ptr: *mut c_void = std::ptr::null_mut();
        let hr = unsafe { view_unk.query(&IUnknown::IID, &mut unk_ptr) };
        assert_eq!(hr, S_OK);
        assert!(!unk_ptr.is_null());

        // Release all
        let _ = unsafe { IUnknown::from_raw(unk_ptr) };
        let _ = unsafe { IUnknown::from_raw(view_ptr) };
        let _ = unsafe { IUnknown::from_raw(vec_ptr) };
    }

    #[test]
    fn test_vector_get_view_ref_counting() {
        // Verify ref counting: get_view returns ref=1, Release frees correctly.
        crate::test_apartment::initialize_mta();

        let table = MetadataTable::new();
        let iids = table.vector_iids(&table.object());

        let vector = checked_object_vector(Vec::new(), iids.clone());

        let mut vec_ptr = std::ptr::null_mut();
        unsafe { vector.query(&iids.vector, &mut vec_ptr) }
            .ok()
            .unwrap();
        let vtbl = unsafe { *(vec_ptr as *const *const VectorVtbl) };

        // Call get_view twice — each should return an independent VectorView
        let mut view1: *mut c_void = std::ptr::null_mut();
        let mut view2: *mut c_void = std::ptr::null_mut();
        unsafe { ((*vtbl).get_view)(vec_ptr, &mut view1) };
        unsafe { ((*vtbl).get_view)(vec_ptr, &mut view2) };
        assert!(!view1.is_null());
        assert!(!view2.is_null());
        assert_ne!(view1, view2); // Different snapshots

        // Both should work independently
        let vtbl1 = unsafe { *(view1 as *const *const VectorViewVtbl) };
        let vtbl2 = unsafe { *(view2 as *const *const VectorViewVtbl) };
        let mut s1: u32 = 99;
        let mut s2: u32 = 99;
        unsafe { ((*vtbl1).get_size)(view1, &mut s1) };
        unsafe { ((*vtbl2).get_size)(view2, &mut s2) };
        assert_eq!(s1, 0);
        assert_eq!(s2, 0);

        // Release both via the view pointer — should not crash (no use-after-free).
        // IUnknown::from_raw takes ownership; drop calls Release through the vtable at *view_ptr.
        // Since view_ptr is the IVectorView vtable (second slot), Release goes through
        // dual_vtable_com's release_view, which correctly finds the base and frees.
        drop(unsafe { IUnknown::from_raw(view1) });
        drop(unsafe { IUnknown::from_raw(view2) });
        let _ = unsafe { IUnknown::from_raw(vec_ptr) };
    }

    /// P2: Value-type vector with elem_size < pointer size (e.g. i32 = 4 bytes).
    /// Verifies that get_at writes only elem_size bytes, not a full pointer-width.
    #[test]
    fn test_value_vector_small_elem_size() {
        let table = MetadataTable::new();
        let iids = table.vector_iids(&table.i32_type());

        // Pack i32 values into usize slots
        let items: Vec<Vec<u8>> = vec![42i32.to_ne_bytes().to_vec(), 99i32.to_ne_bytes().to_vec()];

        // Initialized i32 bytes and the complete matching IID set have word ABI on all targets.
        let vector = unsafe { create_value_vector(items, 4, iids.clone()) };

        // QI to IVector
        let mut vec_ptr = std::ptr::null_mut();
        unsafe { vector.query(&iids.vector, &mut vec_ptr) }
            .ok()
            .unwrap();
        let vtbl = unsafe { *(vec_ptr as *const *const VectorVtbl) };

        // get_at should write exactly 4 bytes (i32), not 8 bytes (usize).
        // We test by placing a sentinel in the upper 4 bytes.
        let mut out_buf: [u8; 8] = [0xCC; 8]; // sentinel pattern
        let hr = unsafe { ((*vtbl).get_at)(vec_ptr, 0, out_buf.as_mut_ptr() as *mut *mut c_void) };
        assert_eq!(hr, S_OK);

        // First 4 bytes should be the value 42
        let val = i32::from_ne_bytes([out_buf[0], out_buf[1], out_buf[2], out_buf[3]]);
        assert_eq!(val, 42);

        // Upper 4 bytes should be untouched (sentinel 0xCC)
        assert_eq!(out_buf[4], 0xCC, "write_item_out wrote beyond elem_size");
        assert_eq!(out_buf[5], 0xCC);
        assert_eq!(out_buf[6], 0xCC);
        assert_eq!(out_buf[7], 0xCC);

        // Second element
        let mut out_buf2: [u8; 8] = [0xDD; 8];
        let hr = unsafe { ((*vtbl).get_at)(vec_ptr, 1, out_buf2.as_mut_ptr() as *mut *mut c_void) };
        assert_eq!(hr, S_OK);
        let val2 = i32::from_ne_bytes([out_buf2[0], out_buf2[1], out_buf2[2], out_buf2[3]]);
        assert_eq!(val2, 99);
        assert_eq!(out_buf2[4], 0xDD, "write_item_out wrote beyond elem_size");

        let _ = unsafe { IUnknown::from_raw(vec_ptr) };
    }

    /// P1: Verify that vector COM objects are actually thread-safe (Mutex, not RefCell).
    /// Accessing from multiple threads should not panic.
    #[test]
    fn test_vector_thread_safety() {
        crate::test_apartment::initialize_mta();

        let table = MetadataTable::new();
        let iids = table.vector_iids(&table.object());

        let uri =
            windows::Foundation::Uri::CreateUri(windows_core::h!("https://example.com")).unwrap();
        let items: Vec<IUnknown> = vec![uri.cast().unwrap()];
        let vector = checked_object_vector(items, iids.clone());

        // QI to IVector from main thread
        let mut vec_ptr = std::ptr::null_mut();
        unsafe { vector.query(&iids.vector, &mut vec_ptr) }
            .ok()
            .unwrap();

        // Access from another thread — with RefCell this would panic
        let vtbl = unsafe { *(vec_ptr as *const *const VectorVtbl) };
        let vec_ptr_usize = vec_ptr as usize;
        let vtbl_usize = vtbl as usize;
        let handle = std::thread::spawn(move || {
            let vp = vec_ptr_usize as *mut c_void;
            let vt = vtbl_usize as *const VectorVtbl;
            let mut size: u32 = 0;
            let hr = unsafe { ((*vt).get_size)(vp, &mut size) };
            assert_eq!(hr, S_OK);
            assert_eq!(size, 1);
        });
        handle.join().expect("Thread should not panic");

        let _ = unsafe { IUnknown::from_raw(vec_ptr) };
    }

    #[test]
    fn test_vector_vtables_reject_null_pointers_with_e_pointer() {
        use crate::com_helpers::E_NOINTERFACE;

        crate::test_apartment::initialize_mta();
        let table = MetadataTable::new();
        let iids = table.vector_iids(&table.i32_type());
        let raw_vector = create_vector_from_values(
            &[crate::WinRTValue::I32(10), crate::WinRTValue::I32(20)],
            &table.i32_type(),
            iids.clone(),
        )
        .unwrap();

        unsafe fn check_inspectable_and_iunknown(ptr: *mut c_void, base: &IInspectableVtbl) {
            let sentinel = 0x1usize as *mut c_void;
            let bogus_iid = GUID::from_u128(0x01020304_0506_0708_090a_0b0c0d0e0f10);

            // QueryInterface null checks and *ppv zeroing.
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

            // AddRef / Release with null `this` must return 0 without dereferencing.
            assert_eq!((base.base.AddRef)(std::ptr::null_mut()), 0);
            assert_eq!((base.base.Release)(std::ptr::null_mut()), 0);

            // IInspectable stubs null checks.
            let mut count = 99u32;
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

            let mut level = 99i32;
            assert_eq!(
                (base.get_trust_level)(std::ptr::null_mut(), &mut level),
                E_POINTER
            );
            assert_eq!((base.get_trust_level)(ptr, std::ptr::null_mut()), E_POINTER);
        }

        // 1. IIterable on SingleThreadedVector
        let iter_ptr = raw_vector.as_raw();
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

        // 2. IVector on SingleThreadedVector
        let mut vec_ptr = std::ptr::null_mut();
        unsafe { raw_vector.query(&iids.vector, &mut vec_ptr) }
            .ok()
            .unwrap();
        let vec_guard = unsafe { IUnknown::from_raw(vec_ptr) };
        let vec_vtbl = unsafe { &**(vec_ptr as *const *const VectorVtbl) };
        unsafe { check_inspectable_and_iunknown(vec_ptr, &vec_vtbl.base) };
        let mut size = 0u32;
        let mut idx = 0u32;
        let mut found = false;
        let mut actual = 0u32;
        let mut buf = [std::ptr::null_mut(); 2];
        assert_eq!(
            unsafe { (vec_vtbl.get_at)(std::ptr::null_mut(), 0, &mut out_ptr) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (vec_vtbl.get_at)(vec_ptr, 0, std::ptr::null_mut()) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (vec_vtbl.get_size)(std::ptr::null_mut(), &mut size) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (vec_vtbl.get_size)(vec_ptr, std::ptr::null_mut()) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (vec_vtbl.get_view)(std::ptr::null_mut(), &mut out_ptr) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (vec_vtbl.get_view)(vec_ptr, std::ptr::null_mut()) },
            E_POINTER
        );
        assert_eq!(
            unsafe {
                (vec_vtbl.index_of)(
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &mut idx,
                    &mut found,
                )
            },
            E_POINTER
        );
        assert_eq!(
            unsafe {
                (vec_vtbl.index_of)(
                    vec_ptr,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &mut found,
                )
            },
            E_POINTER
        );
        assert_eq!(
            unsafe {
                (vec_vtbl.index_of)(
                    vec_ptr,
                    std::ptr::null_mut(),
                    &mut idx,
                    std::ptr::null_mut(),
                )
            },
            E_POINTER
        );
        assert_eq!(
            unsafe { (vec_vtbl.set_at)(std::ptr::null_mut(), 0, std::ptr::null_mut()) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (vec_vtbl.insert_at)(std::ptr::null_mut(), 0, std::ptr::null_mut()) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (vec_vtbl.remove_at)(std::ptr::null_mut(), 0) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (vec_vtbl.append)(std::ptr::null_mut(), std::ptr::null_mut()) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (vec_vtbl.remove_at_end)(std::ptr::null_mut()) },
            E_POINTER
        );
        assert_eq!(unsafe { (vec_vtbl.clear)(std::ptr::null_mut()) }, E_POINTER);
        assert_eq!(
            unsafe {
                (vec_vtbl.get_many)(std::ptr::null_mut(), 0, 2, buf.as_mut_ptr(), &mut actual)
            },
            E_POINTER
        );
        assert_eq!(
            unsafe { (vec_vtbl.get_many)(vec_ptr, 0, 2, std::ptr::null_mut(), &mut actual) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (vec_vtbl.get_many)(vec_ptr, 0, 2, buf.as_mut_ptr(), std::ptr::null_mut()) },
            E_POINTER
        );
        // Zero capacity with null buffer is valid and sets *actual = 0.
        actual = 77;
        assert_eq!(
            unsafe { (vec_vtbl.get_many)(vec_ptr, 0, 0, std::ptr::null_mut(), &mut actual) },
            S_OK
        );
        assert_eq!(actual, 0);
        assert_eq!(
            unsafe { (vec_vtbl.replace_all)(std::ptr::null_mut(), 0, std::ptr::null()) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (vec_vtbl.replace_all)(vec_ptr, 1, std::ptr::null()) },
            E_POINTER
        );
        // Verify failed calls did not mutate vector state.
        assert_eq!(unsafe { (vec_vtbl.get_size)(vec_ptr, &mut size) }, S_OK);
        assert_eq!(size, 2);

        // 3. Live IVectorView on SingleThreadedVector
        let mut live_view_ptr = std::ptr::null_mut();
        unsafe { raw_vector.query(&iids.vector_view, &mut live_view_ptr) }
            .ok()
            .unwrap();
        let live_view_guard = unsafe { IUnknown::from_raw(live_view_ptr) };
        let live_vtbl = unsafe { &**(live_view_ptr as *const *const VectorViewVtbl) };
        unsafe { check_inspectable_and_iunknown(live_view_ptr, &live_vtbl.base) };
        assert_eq!(
            unsafe { (live_vtbl.get_at)(std::ptr::null_mut(), 0, &mut out_ptr) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (live_vtbl.get_at)(live_view_ptr, 0, std::ptr::null_mut()) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (live_vtbl.get_size)(std::ptr::null_mut(), &mut size) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (live_vtbl.get_size)(live_view_ptr, std::ptr::null_mut()) },
            E_POINTER
        );
        assert_eq!(
            unsafe {
                (live_vtbl.index_of)(
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &mut idx,
                    &mut found,
                )
            },
            E_POINTER
        );
        assert_eq!(
            unsafe {
                (live_vtbl.index_of)(
                    live_view_ptr,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &mut found,
                )
            },
            E_POINTER
        );
        assert_eq!(
            unsafe {
                (live_vtbl.index_of)(
                    live_view_ptr,
                    std::ptr::null_mut(),
                    &mut idx,
                    std::ptr::null_mut(),
                )
            },
            E_POINTER
        );
        assert_eq!(
            unsafe {
                (live_vtbl.get_many)(std::ptr::null_mut(), 0, 2, buf.as_mut_ptr(), &mut actual)
            },
            E_POINTER
        );
        assert_eq!(
            unsafe { (live_vtbl.get_many)(live_view_ptr, 0, 2, std::ptr::null_mut(), &mut actual) },
            E_POINTER
        );
        assert_eq!(
            unsafe {
                (live_vtbl.get_many)(live_view_ptr, 0, 2, buf.as_mut_ptr(), std::ptr::null_mut())
            },
            E_POINTER
        );

        // 4. IObservableVector on SingleThreadedVector
        let mut obs_ptr = std::ptr::null_mut();
        unsafe { raw_vector.query(&iids.observable_vector, &mut obs_ptr) }
            .ok()
            .unwrap();
        let obs_guard = unsafe { IUnknown::from_raw(obs_ptr) };
        let obs_vtbl = unsafe { &**(obs_ptr as *const *const ObservableVectorVtbl) };
        unsafe { check_inspectable_and_iunknown(obs_ptr, &obs_vtbl.base) };
        let mut token = 0i64;
        assert_eq!(
            unsafe { (obs_vtbl.add_vector_changed)(std::ptr::null_mut(), obs_ptr, &mut token) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (obs_vtbl.add_vector_changed)(obs_ptr, std::ptr::null_mut(), &mut token) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (obs_vtbl.add_vector_changed)(obs_ptr, obs_ptr, std::ptr::null_mut()) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (obs_vtbl.remove_vector_changed)(std::ptr::null_mut(), 1) },
            E_POINTER
        );

        // 5. Snapshot SingleThreadedVectorView (IIterable + IVectorView)
        let mut snap_view_ptr = std::ptr::null_mut();
        assert_eq!(
            unsafe { (vec_vtbl.get_view)(vec_ptr, &mut snap_view_ptr) },
            S_OK
        );
        let snap_view_guard = unsafe { IUnknown::from_raw(snap_view_ptr) };
        let snap_vtbl = unsafe { &**(snap_view_ptr as *const *const VectorViewVtbl) };
        unsafe { check_inspectable_and_iunknown(snap_view_ptr, &snap_vtbl.base) };
        assert_eq!(
            unsafe { (snap_vtbl.get_at)(std::ptr::null_mut(), 0, &mut out_ptr) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (snap_vtbl.get_at)(snap_view_ptr, 0, std::ptr::null_mut()) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (snap_vtbl.get_size)(std::ptr::null_mut(), &mut size) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (snap_vtbl.get_size)(snap_view_ptr, std::ptr::null_mut()) },
            E_POINTER
        );
        assert_eq!(
            unsafe {
                (snap_vtbl.index_of)(
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &mut idx,
                    &mut found,
                )
            },
            E_POINTER
        );
        assert_eq!(
            unsafe {
                (snap_vtbl.index_of)(
                    snap_view_ptr,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &mut found,
                )
            },
            E_POINTER
        );
        assert_eq!(
            unsafe {
                (snap_vtbl.index_of)(
                    snap_view_ptr,
                    std::ptr::null_mut(),
                    &mut idx,
                    std::ptr::null_mut(),
                )
            },
            E_POINTER
        );
        assert_eq!(
            unsafe {
                (snap_vtbl.get_many)(std::ptr::null_mut(), 0, 2, buf.as_mut_ptr(), &mut actual)
            },
            E_POINTER
        );
        assert_eq!(
            unsafe { (snap_vtbl.get_many)(snap_view_ptr, 0, 2, std::ptr::null_mut(), &mut actual) },
            E_POINTER
        );
        assert_eq!(
            unsafe {
                (snap_vtbl.get_many)(snap_view_ptr, 0, 2, buf.as_mut_ptr(), std::ptr::null_mut())
            },
            E_POINTER
        );

        let mut snap_iter_ptr = std::ptr::null_mut();
        unsafe { snap_view_guard.query(&iids.iterable, &mut snap_iter_ptr) }
            .ok()
            .unwrap();
        let snap_iter_guard = unsafe { IUnknown::from_raw(snap_iter_ptr) };
        let snap_iter_vtbl = unsafe { &**(snap_iter_ptr as *const *const IterableVtbl) };
        unsafe { check_inspectable_and_iunknown(snap_iter_ptr, &snap_iter_vtbl.base) };
        assert_eq!(
            unsafe { (snap_iter_vtbl.first)(std::ptr::null_mut(), &mut out_ptr) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (snap_iter_vtbl.first)(snap_iter_ptr, std::ptr::null_mut()) },
            E_POINTER
        );

        // 6. SingleThreadedIterator
        let mut it_ptr = std::ptr::null_mut();
        assert_eq!(unsafe { (iter_vtbl.first)(iter_ptr, &mut it_ptr) }, S_OK);
        let it_guard = unsafe { IUnknown::from_raw(it_ptr) };
        let it_vtbl = unsafe { &**(it_ptr as *const *const IteratorVtbl) };
        unsafe { check_inspectable_and_iunknown(it_ptr, &it_vtbl.base) };
        assert_eq!(
            unsafe { (it_vtbl.get_current)(std::ptr::null_mut(), &mut out_ptr) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (it_vtbl.get_current)(it_ptr, std::ptr::null_mut()) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (it_vtbl.get_has_current)(std::ptr::null_mut(), &mut found) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (it_vtbl.get_has_current)(it_ptr, std::ptr::null_mut()) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (it_vtbl.move_next)(std::ptr::null_mut(), &mut found) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (it_vtbl.move_next)(it_ptr, std::ptr::null_mut()) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (it_vtbl.get_many)(std::ptr::null_mut(), 2, buf.as_mut_ptr(), &mut actual) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (it_vtbl.get_many)(it_ptr, 2, std::ptr::null_mut(), &mut actual) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (it_vtbl.get_many)(it_ptr, 2, buf.as_mut_ptr(), std::ptr::null_mut()) },
            E_POINTER
        );

        // 7. VectorChangedEventArgs
        let event_args = VectorChangedEventArgs::create(COLLECTION_CHANGE_ITEM_INSERTED, 1);
        let args_ptr = event_args.as_raw();
        let args_vtbl = unsafe { &**(args_ptr as *const *const VectorChangedEventArgsVtbl) };
        unsafe { check_inspectable_and_iunknown(args_ptr, &args_vtbl.base) };
        let mut change = 0i32;
        assert_eq!(
            unsafe { (args_vtbl.get_collection_change)(std::ptr::null_mut(), &mut change) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (args_vtbl.get_collection_change)(args_ptr, std::ptr::null_mut()) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (args_vtbl.get_index)(std::ptr::null_mut(), &mut idx) },
            E_POINTER
        );
        assert_eq!(
            unsafe { (args_vtbl.get_index)(args_ptr, std::ptr::null_mut()) },
            E_POINTER
        );

        // 8. Libffi by-value dispatch paths (IVector<f64> + live/snapshot IVectorView<f64>)
        let f64_iids = table.vector_iids(&table.f64_type());
        let f64_raw = create_vector_from_values(
            &[crate::WinRTValue::F64(1.5)],
            &table.f64_type(),
            f64_iids.clone(),
        )
        .unwrap();
        let mut f64_vec_ptr = std::ptr::null_mut();
        unsafe { f64_raw.query(&f64_iids.vector, &mut f64_vec_ptr) }
            .ok()
            .unwrap();
        let f64_vec_guard = unsafe { IUnknown::from_raw(f64_vec_ptr) };
        let f64_vec_vtbl = unsafe { &**(f64_vec_ptr as *const *const VectorVtbl) };
        let f64_index_of: unsafe extern "system" fn(
            *mut c_void,
            f64,
            *mut u32,
            *mut bool,
        ) -> HRESULT = unsafe { std::mem::transmute(f64_vec_vtbl.index_of) };
        let f64_set_at: unsafe extern "system" fn(*mut c_void, u32, f64) -> HRESULT =
            unsafe { std::mem::transmute(f64_vec_vtbl.set_at) };
        let f64_insert_at: unsafe extern "system" fn(*mut c_void, u32, f64) -> HRESULT =
            unsafe { std::mem::transmute(f64_vec_vtbl.insert_at) };
        let f64_append: unsafe extern "system" fn(*mut c_void, f64) -> HRESULT =
            unsafe { std::mem::transmute(f64_vec_vtbl.append) };
        assert_eq!(
            unsafe { f64_index_of(std::ptr::null_mut(), 1.5, &mut idx, &mut found) },
            E_POINTER
        );
        assert_eq!(
            unsafe { f64_index_of(f64_vec_ptr, 1.5, std::ptr::null_mut(), &mut found) },
            E_POINTER
        );
        assert_eq!(
            unsafe { f64_index_of(f64_vec_ptr, 1.5, &mut idx, std::ptr::null_mut()) },
            E_POINTER
        );
        assert_eq!(
            unsafe { f64_set_at(std::ptr::null_mut(), 0, 2.5) },
            E_POINTER
        );
        assert_eq!(
            unsafe { f64_insert_at(std::ptr::null_mut(), 0, 2.5) },
            E_POINTER
        );
        assert_eq!(unsafe { f64_append(std::ptr::null_mut(), 2.5) }, E_POINTER);
        assert_eq!(
            unsafe {
                SingleThreadedVector::index_of_impl(
                    f64_vec_ptr,
                    BorrowedItem::Bytes(std::ptr::null()),
                    &mut idx,
                    &mut found,
                )
            },
            E_POINTER
        );
        assert_eq!(
            unsafe {
                SingleThreadedVector::set_at_impl(
                    f64_vec_ptr,
                    0,
                    BorrowedItem::Bytes(std::ptr::null()),
                )
            },
            E_POINTER
        );
        assert_eq!(
            unsafe {
                SingleThreadedVector::insert_at_impl(
                    f64_vec_ptr,
                    0,
                    BorrowedItem::Bytes(std::ptr::null()),
                )
            },
            E_POINTER
        );
        assert_eq!(
            unsafe {
                SingleThreadedVector::append_impl(
                    f64_vec_ptr,
                    BorrowedItem::Bytes(std::ptr::null()),
                )
            },
            E_POINTER
        );

        let mut f64_live_ptr = std::ptr::null_mut();
        unsafe { f64_raw.query(&f64_iids.vector_view, &mut f64_live_ptr) }
            .ok()
            .unwrap();
        let f64_live_guard = unsafe { IUnknown::from_raw(f64_live_ptr) };
        let f64_live_vtbl = unsafe { &**(f64_live_ptr as *const *const VectorViewVtbl) };
        let f64_live_index_of: unsafe extern "system" fn(
            *mut c_void,
            f64,
            *mut u32,
            *mut bool,
        ) -> HRESULT = unsafe { std::mem::transmute(f64_live_vtbl.index_of) };
        assert_eq!(
            unsafe { f64_live_index_of(std::ptr::null_mut(), 1.5, &mut idx, &mut found) },
            E_POINTER
        );
        assert_eq!(
            unsafe { f64_live_index_of(f64_live_ptr, 1.5, std::ptr::null_mut(), &mut found) },
            E_POINTER
        );
        assert_eq!(
            unsafe { f64_live_index_of(f64_live_ptr, 1.5, &mut idx, std::ptr::null_mut()) },
            E_POINTER
        );

        let mut f64_snap_ptr = std::ptr::null_mut();
        assert_eq!(
            unsafe { (f64_vec_vtbl.get_view)(f64_vec_ptr, &mut f64_snap_ptr) },
            S_OK
        );
        let f64_snap_guard = unsafe { IUnknown::from_raw(f64_snap_ptr) };
        let f64_snap_vtbl = unsafe { &**(f64_snap_ptr as *const *const VectorViewVtbl) };
        let f64_snap_index_of: unsafe extern "system" fn(
            *mut c_void,
            f64,
            *mut u32,
            *mut bool,
        ) -> HRESULT = unsafe { std::mem::transmute(f64_snap_vtbl.index_of) };
        assert_eq!(
            unsafe { f64_snap_index_of(std::ptr::null_mut(), 1.5, &mut idx, &mut found) },
            E_POINTER
        );
        assert_eq!(
            unsafe { f64_snap_index_of(f64_snap_ptr, 1.5, std::ptr::null_mut(), &mut found) },
            E_POINTER
        );
        assert_eq!(
            unsafe { f64_snap_index_of(f64_snap_ptr, 1.5, &mut idx, std::ptr::null_mut()) },
            E_POINTER
        );

        drop((
            f64_snap_guard,
            f64_live_guard,
            f64_vec_guard,
            it_guard,
            snap_iter_guard,
            snap_view_guard,
            obs_guard,
            live_view_guard,
            vec_guard,
        ));
    }

    #[test]
    fn test_object_vector_index_of_uses_canonical_iunknown_and_boxed_string_equality() {
        use windows::Foundation::{IStringable, PropertyValue, Uri};

        crate::test_apartment::initialize_mta();
        let table = MetadataTable::new();
        let iids = table.vector_iids(&table.object());

        let uri = Uri::CreateUri(windows_core::h!("https://example.com/vector-id")).unwrap();
        let uri_stringable: IStringable = uri.cast().unwrap();
        assert_ne!(uri.as_raw(), uri_stringable.as_raw());

        let boxed_str_stored = PropertyValue::CreateString(windows_core::h!("res-key")).unwrap();
        let boxed_str_lookup = PropertyValue::CreateString(windows_core::h!("res-key")).unwrap();
        assert_ne!(boxed_str_stored.as_raw(), boxed_str_lookup.as_raw());

        let boxed_int_stored = PropertyValue::CreateInt32(7).unwrap();
        let boxed_int_other = PropertyValue::CreateInt32(7).unwrap();
        assert_ne!(boxed_int_stored.as_raw(), boxed_int_other.as_raw());

        let raw_vector = create_vector_from_values(
            &[
                crate::WinRTValue::object(uri.cast().unwrap()),
                crate::WinRTValue::object(boxed_str_stored.cast().unwrap()),
                crate::WinRTValue::object(boxed_int_stored.cast().unwrap()),
            ],
            &table.object(),
            iids.clone(),
        )
        .unwrap();

        let mut vec_ptr = std::ptr::null_mut();
        let mut live_ptr = std::ptr::null_mut();
        unsafe {
            raw_vector.query(&iids.vector, &mut vec_ptr).ok().unwrap();
            raw_vector
                .query(&iids.vector_view, &mut live_ptr)
                .ok()
                .unwrap();
        }
        let vec_guard = unsafe { IUnknown::from_raw(vec_ptr) };
        let live_guard = unsafe { IUnknown::from_raw(live_ptr) };
        let vec_vtbl = unsafe { &**(vec_ptr as *const *const VectorVtbl) };
        let live_vtbl = unsafe { &**(live_ptr as *const *const VectorViewVtbl) };

        let mut snap_ptr = std::ptr::null_mut();
        assert_eq!(unsafe { (vec_vtbl.get_view)(vec_ptr, &mut snap_ptr) }, S_OK);
        let snap_guard = unsafe { IUnknown::from_raw(snap_ptr) };
        let snap_vtbl = unsafe { &**(snap_ptr as *const *const VectorViewVtbl) };

        for (label, found_idx_fn) in [
            (
                "IVector",
                Box::new(|needle: *mut c_void| {
                    let mut idx = u32::MAX;
                    let mut found = false;
                    assert_eq!(
                        unsafe { (vec_vtbl.index_of)(vec_ptr, needle, &mut idx, &mut found) },
                        S_OK
                    );
                    (found, idx)
                }) as Box<dyn Fn(*mut c_void) -> (bool, u32)>,
            ),
            (
                "live IVectorView",
                Box::new(|needle: *mut c_void| {
                    let mut idx = u32::MAX;
                    let mut found = false;
                    assert_eq!(
                        unsafe { (live_vtbl.index_of)(live_ptr, needle, &mut idx, &mut found) },
                        S_OK
                    );
                    (found, idx)
                }),
            ),
            (
                "snapshot IVectorView",
                Box::new(|needle: *mut c_void| {
                    let mut idx = u32::MAX;
                    let mut found = false;
                    assert_eq!(
                        unsafe { (snap_vtbl.index_of)(snap_ptr, needle, &mut idx, &mut found) },
                        S_OK
                    );
                    (found, idx)
                }),
            ),
        ] {
            assert_eq!(
                found_idx_fn(uri_stringable.as_raw()),
                (true, 0),
                "{label} canonical IUnknown"
            );
            assert_eq!(
                found_idx_fn(boxed_str_lookup.as_raw()),
                (true, 1),
                "{label} boxed string"
            );
            assert_eq!(
                found_idx_fn(boxed_int_stored.as_raw()),
                (true, 2),
                "{label} same boxed int"
            );
            assert_eq!(
                found_idx_fn(boxed_int_other.as_raw()),
                (false, 0),
                "{label} distinct boxed int"
            );
        }

        drop((snap_guard, live_guard, vec_guard));
    }

    #[test]
    fn test_reentrant_query_interface_never_deadlocks_vector_or_com_struct_vector() {
        use std::sync::atomic::{AtomicBool, AtomicUsize};
        use std::time::Duration;

        #[repr(C)]
        struct ReentrantDualCom {
            vtable_primary: *const IInspectableVtbl,
            vtable_secondary: *const IInspectableVtbl,
            ref_count: windows_core::imp::RefCount,
            on_qi: Box<dyn Fn() + Send + Sync>,
        }

        impl ReentrantDualCom {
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

            // 1. IVector<Object> + live & snapshot IVectorView<Object>
            let iids = table.vector_iids(&table.object());
            let raw_vec = create_vector_from_values(&[], &table.object(), iids.clone()).unwrap();
            let mut vec_ptr = std::ptr::null_mut();
            let mut live_ptr = std::ptr::null_mut();
            unsafe {
                raw_vec.query(&iids.vector, &mut vec_ptr).ok().unwrap();
                raw_vec
                    .query(&iids.vector_view, &mut live_ptr)
                    .ok()
                    .unwrap();
            }
            let vec_guard = unsafe { IUnknown::from_raw(vec_ptr) };
            let live_guard = unsafe { IUnknown::from_raw(live_ptr) };
            let vec_vtbl = unsafe { &**(vec_ptr as *const *const VectorVtbl) };
            let live_vtbl = unsafe { &**(live_ptr as *const *const VectorViewVtbl) };

            let vec_addr = vec_ptr as usize;
            let reentered = Arc::new(AtomicUsize::new(0));
            let in_reentry = Arc::new(AtomicBool::new(false));
            let reentered_cb = reentered.clone();
            let in_reentry_cb = in_reentry.clone();
            let (obj_primary, obj_secondary) = ReentrantDualCom::create(move || {
                if in_reentry_cb.swap(true, Ordering::SeqCst) {
                    return;
                }
                let p = vec_addr as *mut c_void;
                let vt = unsafe { &**(p as *const *const VectorVtbl) };
                let mut sz = u32::MAX;
                assert_eq!(unsafe { (vt.get_size)(p, &mut sz) }, S_OK);
                let mut idx = u32::MAX;
                let mut found = true;
                assert_eq!(
                    unsafe { (vt.index_of)(p, std::ptr::null_mut(), &mut idx, &mut found) },
                    S_OK
                );
                reentered_cb.fetch_add(1, Ordering::SeqCst);
                in_reentry_cb.store(false, Ordering::SeqCst);
            });
            assert_ne!(obj_primary.as_raw(), obj_secondary);

            let other =
                windows::Foundation::Uri::CreateUri(windows_core::h!("https://example.com/other"))
                    .unwrap();
            let other_unk: IUnknown = other.cast().unwrap();

            assert_eq!(
                unsafe { (vec_vtbl.append)(vec_ptr, obj_primary.as_raw()) },
                S_OK
            );
            let mut idx = u32::MAX;
            let mut found = false;
            assert_eq!(
                unsafe { (vec_vtbl.index_of)(vec_ptr, obj_secondary, &mut idx, &mut found) },
                S_OK
            );
            assert!(found);
            assert_eq!(idx, 0);
            assert!(
                reentered.load(Ordering::SeqCst) > 0,
                "reentrant QueryInterface callback must have executed"
            );

            // InsertAt(0, other), SetAt(1, primary): obj_secondary is not stored yet,
            // so IndexOf(secondary) resolves needle outside lock (triggering reentrant QI)
            // and returns index 1 on both IVector and live IVectorView.
            assert_eq!(
                unsafe { (vec_vtbl.insert_at)(vec_ptr, 0, other_unk.as_raw()) },
                S_OK
            );
            assert_eq!(
                unsafe { (vec_vtbl.set_at)(vec_ptr, 1, obj_primary.as_raw()) },
                S_OK
            );

            let before_live = reentered.load(Ordering::SeqCst);
            idx = u32::MAX;
            found = false;
            assert_eq!(
                unsafe { (vec_vtbl.index_of)(vec_ptr, obj_secondary, &mut idx, &mut found) },
                S_OK
            );
            assert_eq!((found, idx), (true, 1));
            assert!(reentered.load(Ordering::SeqCst) > before_live);

            let before_view = reentered.load(Ordering::SeqCst);
            idx = u32::MAX;
            found = false;
            assert_eq!(
                unsafe { (live_vtbl.index_of)(live_ptr, obj_secondary, &mut idx, &mut found) },
                S_OK
            );
            assert_eq!((found, idx), (true, 1));
            assert!(reentered.load(Ordering::SeqCst) > before_view);

            // Now Append(secondary) -> [other, primary, secondary].
            // IndexOf(secondary) hits the cached identity fast path with ZERO QI calls
            // and still returns the lowest matching index (1, not 2).
            assert_eq!(unsafe { (vec_vtbl.append)(vec_ptr, obj_secondary) }, S_OK);
            let before_cached = reentered.load(Ordering::SeqCst);
            idx = u32::MAX;
            found = false;
            assert_eq!(
                unsafe { (vec_vtbl.index_of)(vec_ptr, obj_secondary, &mut idx, &mut found) },
                S_OK
            );
            assert_eq!((found, idx), (true, 1));
            assert_eq!(reentered.load(Ordering::SeqCst), before_cached);

            let mut snap_ptr = std::ptr::null_mut();
            assert_eq!(unsafe { (vec_vtbl.get_view)(vec_ptr, &mut snap_ptr) }, S_OK);
            let snap_guard = unsafe { IUnknown::from_raw(snap_ptr) };
            let snap_vtbl = unsafe { &**(snap_ptr as *const *const VectorViewVtbl) };
            idx = u32::MAX;
            found = false;
            assert_eq!(
                unsafe { (snap_vtbl.index_of)(snap_ptr, obj_secondary, &mut idx, &mut found) },
                S_OK
            );
            assert_eq!((found, idx), (true, 1));
            assert_eq!(reentered.load(Ordering::SeqCst), before_cached);

            // 2. COM-bearing struct IVector<TaggedComStruct> via libffi by-value IndexOf
            #[repr(C)]
            #[derive(Clone, Copy)]
            struct TaggedComStruct {
                obj: *mut c_void,
                tag: i32,
            }
            let struct_ty = table.struct_type(
                "Tests.ReentrantTaggedCom",
                &[table.object(), table.i32_type()],
            );
            assert_eq!(struct_ty.size_of(), size_of::<TaggedComStruct>());
            let struct_iids = table.vector_iids(&struct_ty);
            let svec_raw = create_vector_from_values(&[], &struct_ty, struct_iids.clone()).unwrap();
            let mut svec_ptr = std::ptr::null_mut();
            unsafe { svec_raw.query(&struct_iids.vector, &mut svec_ptr) }
                .ok()
                .unwrap();
            let svec_guard = unsafe { IUnknown::from_raw(svec_ptr) };
            let svec_vtbl = unsafe { &**(svec_ptr as *const *const VectorVtbl) };

            let svec_addr = svec_ptr as usize;
            let struct_reentered = Arc::new(AtomicUsize::new(0));
            let struct_reentered_cb = struct_reentered.clone();
            let struct_in_reentry = Arc::new(AtomicBool::new(false));
            let struct_in_reentry_cb = struct_in_reentry.clone();
            let (sobj_primary, sobj_secondary) = ReentrantDualCom::create(move || {
                if struct_in_reentry_cb.swap(true, Ordering::SeqCst) {
                    return;
                }
                let p = svec_addr as *mut c_void;
                let vt = unsafe { &**(p as *const *const VectorVtbl) };
                let mut sz = u32::MAX;
                assert_eq!(unsafe { (vt.get_size)(p, &mut sz) }, S_OK);
                struct_reentered_cb.fetch_add(1, Ordering::SeqCst);
                struct_in_reentry_cb.store(false, Ordering::SeqCst);
            });
            let s_append: unsafe extern "system" fn(*mut c_void, TaggedComStruct) -> HRESULT =
                unsafe { std::mem::transmute(svec_vtbl.append) };
            let s_index_of: unsafe extern "system" fn(
                *mut c_void,
                TaggedComStruct,
                *mut u32,
                *mut bool,
            ) -> HRESULT = unsafe { std::mem::transmute(svec_vtbl.index_of) };

            assert_eq!(
                unsafe {
                    s_append(
                        svec_ptr,
                        TaggedComStruct {
                            obj: sobj_primary.as_raw(),
                            tag: 42,
                        },
                    )
                },
                S_OK
            );
            idx = u32::MAX;
            found = false;
            assert_eq!(
                unsafe {
                    s_index_of(
                        svec_ptr,
                        TaggedComStruct {
                            obj: sobj_secondary,
                            tag: 42,
                        },
                        &mut idx,
                        &mut found,
                    )
                },
                S_OK
            );
            assert_eq!((found, idx), (true, 0));
            assert!(struct_reentered.load(Ordering::SeqCst) > 0);

            idx = u32::MAX;
            found = true;
            assert_eq!(
                unsafe {
                    s_index_of(
                        svec_ptr,
                        TaggedComStruct {
                            obj: sobj_secondary,
                            tag: 99,
                        },
                        &mut idx,
                        &mut found,
                    )
                },
                S_OK
            );
            assert_eq!((found, idx), (false, 0));

            // 3. Reentrant mutation during Append / IndexOf (remove old entry + append new entry
            //    from inside QueryInterface) must never deadlock or poison identities.
            let mut_vec_raw =
                create_vector_from_values(&[], &table.object(), iids.clone()).unwrap();
            let mut mut_vec_ptr = std::ptr::null_mut();
            unsafe { mut_vec_raw.query(&iids.vector, &mut mut_vec_ptr) }
                .ok()
                .unwrap();
            let mut_vec_guard = unsafe { IUnknown::from_raw(mut_vec_ptr) };
            let mut_vec_vtbl = unsafe { &**(mut_vec_ptr as *const *const VectorVtbl) };

            let stale = windows::Foundation::PropertyValue::CreateString(windows_core::h!("alpha"))
                .unwrap();
            assert_eq!(
                unsafe { (mut_vec_vtbl.append)(mut_vec_ptr, stale.as_raw()) },
                S_OK
            );
            drop(stale); // Vector holds the sole reference so RemoveAt(0) frees it.

            let mut_vec_addr = mut_vec_ptr as usize;
            let mutated_once = Arc::new(AtomicBool::new(false));
            let mutated_once_cb = mutated_once.clone();
            let (mut_primary, mut_secondary) = ReentrantDualCom::create(move || {
                if mutated_once_cb.swap(true, Ordering::SeqCst) {
                    return;
                }
                let p = mut_vec_addr as *mut c_void;
                let vt = unsafe { &**(p as *const *const VectorVtbl) };
                assert_eq!(unsafe { (vt.remove_at)(p, 0) }, S_OK);
                let fresh =
                    windows::Foundation::PropertyValue::CreateString(windows_core::h!("beta"))
                        .unwrap();
                assert_eq!(unsafe { (vt.append)(p, fresh.as_raw()) }, S_OK);
            });
            assert_eq!(
                unsafe { (mut_vec_vtbl.append)(mut_vec_ptr, mut_primary.as_raw()) },
                S_OK
            );
            assert!(mutated_once.load(Ordering::SeqCst));

            let mut mut_size = 0u32;
            assert_eq!(
                unsafe { (mut_vec_vtbl.get_size)(mut_vec_ptr, &mut mut_size) },
                S_OK
            );
            assert_eq!(mut_size, 2);

            let check_alpha =
                windows::Foundation::PropertyValue::CreateString(windows_core::h!("alpha"))
                    .unwrap();
            let check_beta =
                windows::Foundation::PropertyValue::CreateString(windows_core::h!("beta")).unwrap();
            assert_eq!(
                unsafe {
                    (mut_vec_vtbl.index_of)(mut_vec_ptr, check_alpha.as_raw(), &mut idx, &mut found)
                },
                S_OK
            );
            assert_eq!((found, idx), (false, 0));
            assert_eq!(
                unsafe {
                    (mut_vec_vtbl.index_of)(mut_vec_ptr, check_beta.as_raw(), &mut idx, &mut found)
                },
                S_OK
            );
            assert_eq!((found, idx), (true, 0));
            assert_eq!(
                unsafe {
                    (mut_vec_vtbl.index_of)(mut_vec_ptr, mut_secondary, &mut idx, &mut found)
                },
                S_OK
            );
            assert_eq!((found, idx), (true, 1));

            drop((
                mut_primary,
                mut_vec_guard,
                mut_vec_raw,
                sobj_primary,
                svec_guard,
                svec_raw,
                snap_guard,
                obj_primary,
                live_guard,
                vec_guard,
                raw_vec,
            ));
            let _ = tx.send(());
        });

        rx.recv_timeout(Duration::from_secs(10))
            .expect("deadlock detected during reentrant QueryInterface on IVector");
        worker.join().expect("reentrancy worker panicked");
    }

    #[test]
    fn test_vector_cached_identity_fast_path_avoids_qi_recursion_and_iterators_skip_sidecar() {
        use std::sync::atomic::AtomicUsize;

        #[repr(C)]
        struct UnguardedDualCom {
            vtable_primary: *const IInspectableVtbl,
            vtable_secondary: *const IInspectableVtbl,
            ref_count: windows_core::imp::RefCount,
            qi_calls: Arc<AtomicUsize>,
            vec_ptr: std::sync::atomic::AtomicUsize,
        }

        impl UnguardedDualCom {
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

            fn create(qi_calls: Arc<AtomicUsize>) -> (IUnknown, *mut c_void, *const Self) {
                let raw = Box::into_raw(Box::new(Self {
                    vtable_primary: &Self::PRIMARY_VTBL,
                    vtable_secondary: &Self::SECONDARY_VTBL,
                    ref_count: windows_core::imp::RefCount::new(1),
                    qi_calls,
                    vec_ptr: AtomicUsize::new(0),
                }));
                let primary = raw.cast::<c_void>();
                let secondary = unsafe { (raw as *const *const c_void).add(1) as *mut c_void };
                (unsafe { IUnknown::from_raw(primary) }, secondary, raw)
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
                me.qi_calls.fetch_add(1, Ordering::SeqCst);
                // Unguarded self-lookup inside QueryInterface: relies on the
                // callback-free cached identity fast path to avoid recursion.
                let vp = me.vec_ptr.load(Ordering::SeqCst) as *mut c_void;
                if !vp.is_null() {
                    let vt = &**(vp as *const *const VectorVtbl);
                    let mut idx = u32::MAX;
                    let mut found = false;
                    assert_eq!((vt.index_of)(vp, identity, &mut idx, &mut found), S_OK);
                    assert_eq!((found, idx), (true, 0));
                }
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
                Self::qi_common(&*(this as *const Self), this, iid, ppv)
            }
            unsafe extern "system" fn add_ref_primary(this: *mut c_void) -> u32 {
                (&*(this as *const Self)).ref_count.add_ref()
            }
            unsafe extern "system" fn release_primary(this: *mut c_void) -> u32 {
                let rem = (&*(this as *const Self)).ref_count.release();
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

        crate::test_apartment::initialize_mta();
        let table = MetadataTable::new();
        let iids = table.vector_iids(&table.object());
        let raw_vec = create_vector_from_values(&[], &table.object(), iids.clone()).unwrap();
        let mut vec_ptr = std::ptr::null_mut();
        let mut live_ptr = std::ptr::null_mut();
        unsafe {
            raw_vec.query(&iids.vector, &mut vec_ptr).ok().unwrap();
            raw_vec
                .query(&iids.vector_view, &mut live_ptr)
                .ok()
                .unwrap();
        }
        let vec_guard = unsafe { IUnknown::from_raw(vec_ptr) };
        let live_guard = unsafe { IUnknown::from_raw(live_ptr) };
        let vec_vtbl = unsafe { &**(vec_ptr as *const *const VectorVtbl) };
        let live_vtbl = unsafe { &**(live_ptr as *const *const VectorViewVtbl) };

        let qi_calls = Arc::new(AtomicUsize::new(0));
        let (primary, secondary, raw_obj) = UnguardedDualCom::create(qi_calls.clone());

        // Store [tearoff (secondary), primary] in that exact order.
        assert_eq!(unsafe { (vec_vtbl.append)(vec_ptr, secondary) }, S_OK);
        assert_eq!(
            unsafe { (vec_vtbl.append)(vec_ptr, primary.as_raw()) },
            S_OK
        );

        // Arm unguarded IndexOf(self) inside QueryInterface and reset counter.
        unsafe { (*raw_obj).vec_ptr.store(vec_ptr as usize, Ordering::SeqCst) };
        qi_calls.store(0, Ordering::SeqCst);

        // IndexOf(primary) on [tearoff, primary] must return lowest index 0 with ZERO QI calls.
        let mut idx = u32::MAX;
        let mut found = false;
        assert_eq!(
            unsafe { (vec_vtbl.index_of)(vec_ptr, primary.as_raw(), &mut idx, &mut found) },
            S_OK
        );
        assert_eq!((found, idx), (true, 0));
        assert_eq!(qi_calls.load(Ordering::SeqCst), 0);

        idx = u32::MAX;
        found = false;
        assert_eq!(
            unsafe { (live_vtbl.index_of)(live_ptr, primary.as_raw(), &mut idx, &mut found) },
            S_OK
        );
        assert_eq!((found, idx), (true, 0));
        assert_eq!(qi_calls.load(Ordering::SeqCst), 0);

        let mut snap_ptr = std::ptr::null_mut();
        assert_eq!(unsafe { (vec_vtbl.get_view)(vec_ptr, &mut snap_ptr) }, S_OK);
        let snap_guard = unsafe { IUnknown::from_raw(snap_ptr) };
        let snap_vtbl = unsafe { &**(snap_ptr as *const *const VectorViewVtbl) };
        idx = u32::MAX;
        found = false;
        assert_eq!(
            unsafe { (snap_vtbl.index_of)(snap_ptr, primary.as_raw(), &mut idx, &mut found) },
            S_OK
        );
        assert_eq!((found, idx), (true, 0));
        assert_eq!(qi_calls.load(Ordering::SeqCst), 0);

        // Trigger QueryInterface directly (which calls IndexOf(self) without a recursion guard):
        // must complete with exactly 1 QI call and zero recursion.
        let mut unk_out = std::ptr::null_mut();
        assert_eq!(unsafe { primary.query(&IUnknown::IID, &mut unk_out) }, S_OK);
        let _ = unsafe { IUnknown::from_raw(unk_out) };
        assert_eq!(qi_calls.load(Ordering::SeqCst), 1);

        // Verify SingleThreadedVector::first and SingleThreadedVectorView::first produce
        // zero-sidecar SingleThreadedIterator snapshots.
        let iter_vtbl = unsafe { &**(raw_vec.as_raw() as *const *const IterableVtbl) };
        let mut it_ptr = std::ptr::null_mut();
        assert_eq!(
            unsafe { (iter_vtbl.first)(raw_vec.as_raw(), &mut it_ptr) },
            S_OK
        );
        let it_guard = unsafe { IUnknown::from_raw(it_ptr) };
        let it_ref = unsafe { &*(it_ptr as *const SingleThreadedIterator) };
        assert_eq!(it_ref.items.len(), 2);
        assert_eq!(it_ref.items.com_identities_len(), 0);

        let mut snap_iter_iface = std::ptr::null_mut();
        unsafe { snap_guard.query(&iids.iterable, &mut snap_iter_iface) }
            .ok()
            .unwrap();
        let snap_iter_iface_guard = unsafe { IUnknown::from_raw(snap_iter_iface) };
        let snap_iter_vtbl = unsafe { &**(snap_iter_iface as *const *const IterableVtbl) };
        let mut snap_it_ptr = std::ptr::null_mut();
        assert_eq!(
            unsafe { (snap_iter_vtbl.first)(snap_iter_iface, &mut snap_it_ptr) },
            S_OK
        );
        let snap_it_guard = unsafe { IUnknown::from_raw(snap_it_ptr) };
        let snap_it_ref = unsafe { &*(snap_it_ptr as *const SingleThreadedIterator) };
        assert_eq!(snap_it_ref.items.len(), 2);
        assert_eq!(snap_it_ref.items.com_identities_len(), 0);

        unsafe { (*raw_obj).vec_ptr.store(0, Ordering::SeqCst) };
        drop((
            snap_it_guard,
            snap_iter_iface_guard,
            it_guard,
            snap_guard,
            primary,
            live_guard,
            vec_guard,
            raw_vec,
        ));
    }

    #[test]
    fn test_vector_unstored_reentrant_probe_fails_fast_with_e_fail_without_recursion() {
        #[repr(C)]
        struct UnstoredSelfLookupCom {
            vtable: *const IInspectableVtbl,
            ref_count: windows_core::imp::RefCount,
            vec_ptr: *mut c_void,
            nested_hrs: Arc<Mutex<Vec<HRESULT>>>,
        }

        impl UnstoredSelfLookupCom {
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

            fn create(vec_ptr: *mut c_void, nested_hrs: Arc<Mutex<Vec<HRESULT>>>) -> IUnknown {
                let raw = Box::into_raw(Box::new(Self {
                    vtable: &Self::VTBL,
                    ref_count: windows_core::imp::RefCount::new(1),
                    vec_ptr,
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
                // Unguarded IndexOf(self) while `self` is NOT yet stored in the non-empty vector.
                let vt = &**(me.vec_ptr as *const *const VectorVtbl);
                let mut idx = u32::MAX;
                let mut found = false;
                let nested = (vt.index_of)(me.vec_ptr, this, &mut idx, &mut found);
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
        let iids = table.vector_iids(&table.object());
        let seed =
            windows::Foundation::Uri::CreateUri(windows_core::h!("https://example.com/seed"))
                .unwrap();
        let raw_vec = create_vector_from_values(
            &[crate::WinRTValue::object(seed.cast().unwrap())],
            &table.object(),
            iids.clone(),
        )
        .unwrap();
        let mut vec_ptr = std::ptr::null_mut();
        unsafe { raw_vec.query(&iids.vector, &mut vec_ptr) }
            .ok()
            .unwrap();
        let vec_guard = unsafe { IUnknown::from_raw(vec_ptr) };
        let vec_vtbl = unsafe { &**(vec_ptr as *const *const VectorVtbl) };

        let nested_hrs = Arc::new(Mutex::new(Vec::new()));
        let obj = UnstoredSelfLookupCom::create(vec_ptr, nested_hrs.clone());

        // Append into non-empty vector triggers QI -> IndexOf(self): active-probe guard must
        // fail the nested probe with E_FAIL (zero stack overflow) and let Append succeed.
        assert_eq!(unsafe { (vec_vtbl.append)(vec_ptr, obj.as_raw()) }, S_OK);
        let recorded = nested_hrs.lock().unwrap().clone();
        assert!(!recorded.is_empty());
        assert!(recorded.iter().all(|&hr| hr == E_FAIL));

        // Once stored, IndexOf(obj) hits the cached fast path and returns (true, 1).
        let mut size = 0u32;
        assert_eq!(unsafe { (vec_vtbl.get_size)(vec_ptr, &mut size) }, S_OK);
        assert_eq!(size, 2);
        let mut idx = u32::MAX;
        let mut found = false;
        assert_eq!(
            unsafe { (vec_vtbl.index_of)(vec_ptr, obj.as_raw(), &mut idx, &mut found) },
            S_OK
        );
        assert_eq!((found, idx), (true, 1));

        drop((obj, vec_guard, raw_vec));
    }

    #[test]
    fn test_unsafe_create_vector_uses_raw_pointer_identity_without_qi() {
        use std::sync::atomic::AtomicUsize;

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
        let iids = table.vector_iids(&table.object());
        let qi_calls = Arc::new(AtomicUsize::new(0));
        let a = NoQiCom::create(qi_calls.clone());
        let b = NoQiCom::create(qi_calls.clone());

        let raw_vec = unsafe { create_vector(vec![a.clone()], iids.clone()) };
        let mut vec_ptr = std::ptr::null_mut();
        unsafe { raw_vec.query(&iids.vector, &mut vec_ptr) }
            .ok()
            .unwrap();
        let vec_guard = unsafe { IUnknown::from_raw(vec_ptr) };
        let vec_vtbl = unsafe { &**(vec_ptr as *const *const VectorVtbl) };

        let mut idx = u32::MAX;
        let mut found = false;
        assert_eq!(
            unsafe { (vec_vtbl.index_of)(vec_ptr, a.as_raw(), &mut idx, &mut found) },
            S_OK
        );
        assert_eq!((found, idx), (true, 0));
        assert_eq!(
            unsafe { (vec_vtbl.index_of)(vec_ptr, b.as_raw(), &mut idx, &mut found) },
            S_OK
        );
        assert_eq!((found, idx), (false, 0));
        assert_eq!(unsafe { (vec_vtbl.append)(vec_ptr, b.as_raw()) }, S_OK);
        assert_eq!(unsafe { (vec_vtbl.set_at)(vec_ptr, 0, b.as_raw()) }, S_OK);
        assert_eq!(
            unsafe { (vec_vtbl.insert_at)(vec_ptr, 0, a.as_raw()) },
            S_OK
        );
        let batch = [a.as_raw(), b.as_raw()];
        assert_eq!(
            unsafe { (vec_vtbl.replace_all)(vec_ptr, 2, batch.as_ptr()) },
            S_OK
        );
        assert_eq!(
            unsafe { (vec_vtbl.index_of)(vec_ptr, b.as_raw(), &mut idx, &mut found) },
            S_OK
        );
        assert_eq!((found, idx), (true, 1));
        assert_eq!(qi_calls.load(Ordering::SeqCst), 0);

        // Distinct interface pointers to the same Uri do NOT match under raw-pointer `create_vector`.
        let uri = windows::Foundation::Uri::CreateUri(windows_core::h!("https://example.com/raw"))
            .unwrap();
        let uri_str: windows::Foundation::IStringable = uri.cast().unwrap();
        assert_ne!(uri.as_raw(), uri_str.as_raw());
        let uri_batch = [uri.as_raw()];
        assert_eq!(
            unsafe { (vec_vtbl.replace_all)(vec_ptr, 1, uri_batch.as_ptr()) },
            S_OK
        );
        assert_eq!(
            unsafe { (vec_vtbl.index_of)(vec_ptr, uri_str.as_raw(), &mut idx, &mut found) },
            S_OK
        );
        assert_eq!((found, idx), (false, 0));
        assert_eq!(
            unsafe { (vec_vtbl.index_of)(vec_ptr, uri.as_raw(), &mut idx, &mut found) },
            S_OK
        );
        assert_eq!((found, idx), (true, 0));

        drop((vec_guard, raw_vec, a, b));
    }

    #[test]
    fn test_vector_ireference_and_struct_with_ireference_use_value_equality() {
        use crate::WinRTValue;
        use crate::metadata_table::IREFERENCE;
        use crate::reference::box_ireference;
        use windows::Foundation::IReference;
        use windows_collections::{IVector, IVectorView};

        crate::test_apartment::initialize_mta();
        let table = MetadataTable::new();
        let iref_gen = table.generic(IREFERENCE, 1);

        // 1. IVector<IReference<i32>> + live & snapshot IVectorView<IReference<i32>> + ReplaceAll.
        let iref_i32 = table.parameterized(&iref_gen, &[table.i32_type()]);
        let vec_iids = table.vector_iids(&iref_i32);
        let box_i32 = |v: i32| -> IReference<i32> {
            box_ireference(WinRTValue::I32(v), table.i32_type())
                .unwrap()
                .as_object()
                .unwrap()
                .cast()
                .unwrap()
        };
        let raw_vec = create_vector_from_values(
            &[
                WinRTValue::Null,
                box_ireference(WinRTValue::I32(7), table.i32_type()).unwrap(),
                box_ireference(WinRTValue::I32(42), table.i32_type()).unwrap(),
            ],
            &iref_i32,
            vec_iids.clone(),
        )
        .unwrap();
        let vec: IVector<IReference<i32>> = raw_vec.cast().unwrap();
        let live_view: IVectorView<IReference<i32>> = raw_vec.cast().unwrap();
        let snap_view: IVectorView<IReference<i32>> = vec.GetView().unwrap();

        let mut idx = u32::MAX;
        assert!(vec.IndexOf(&box_i32(7), &mut idx).unwrap());
        assert_eq!(idx, 1);
        assert!(live_view.IndexOf(&box_i32(42), &mut idx).unwrap());
        assert_eq!(idx, 2);
        assert!(snap_view.IndexOf(None, &mut idx).unwrap());
        assert_eq!(idx, 0);
        assert!(!vec.IndexOf(&box_i32(99), &mut idx).unwrap());

        // ReplaceAll preserves IReference<T> value equality!
        let r1 = Some(box_i32(100));
        let r2 = Some(box_i32(200));
        vec.ReplaceAll(&[r1, r2]).unwrap();
        assert!(vec.IndexOf(&box_i32(200), &mut idx).unwrap());
        assert_eq!(idx, 1);
        assert!(!vec.IndexOf(&box_i32(7), &mut idx).unwrap());

        // 2. IVector<IReference<f64>>: +0.0 == -0.0, NaN != NaN.
        let iref_f64 = table.parameterized(&iref_gen, &[table.f64_type()]);
        let nan_box = box_ireference(WinRTValue::F64(f64::NAN), table.f64_type()).unwrap();
        let nan_ref: IReference<f64> = nan_box.as_object().unwrap().cast().unwrap();
        let raw_f64_vec = create_vector_from_values(
            &[
                box_ireference(WinRTValue::F64(0.0), table.f64_type()).unwrap(),
                nan_box,
            ],
            &iref_f64,
            table.vector_iids(&iref_f64),
        )
        .unwrap();
        let f64_vec: IVector<IReference<f64>> = raw_f64_vec.cast().unwrap();
        let neg_zero: IReference<f64> = box_ireference(WinRTValue::F64(-0.0), table.f64_type())
            .unwrap()
            .as_object()
            .unwrap()
            .cast()
            .unwrap();
        assert!(f64_vec.IndexOf(&neg_zero, &mut idx).unwrap());
        assert_eq!(idx, 0);
        assert!(!f64_vec.IndexOf(&nan_ref, &mut idx).unwrap());

        // 3. Struct containing an IReference<i32> field inside IVector.
        let holder_ty = table.struct_type(
            "Test.VectorStructWithIReference",
            &[table.i32_type(), iref_i32],
        );
        let holder_iids = table.vector_iids(&holder_ty);
        let mut h_stored = holder_ty.default_value();
        h_stored.set_field(0, 10i32);
        let b7a = box_ireference(WinRTValue::I32(7), table.i32_type()).unwrap();
        h_stored
            .set_field_object(1, Some(&b7a.as_object().unwrap()))
            .unwrap();
        let raw_holder_vec = create_vector_from_values(
            &[WinRTValue::Struct(h_stored)],
            &holder_ty,
            holder_iids.clone(),
        )
        .unwrap();
        let mut holder_vec_ptr = std::ptr::null_mut();
        unsafe { raw_holder_vec.query(&holder_iids.vector, &mut holder_vec_ptr) }
            .ok()
            .unwrap();
        let holder_vec_guard = unsafe { IUnknown::from_raw(holder_vec_ptr) };

        let mut h_needle = holder_ty.default_value();
        h_needle.set_field(0, 10i32);
        let b7b = box_ireference(WinRTValue::I32(7), table.i32_type()).unwrap();
        h_needle
            .set_field_object(1, Some(&b7b.as_object().unwrap()))
            .unwrap();

        let mut h_miss = holder_ty.default_value();
        h_miss.set_field(0, 10i32);
        let b8 = box_ireference(WinRTValue::I32(8), table.i32_type()).unwrap();
        h_miss
            .set_field_object(1, Some(&b8.as_object().unwrap()))
            .unwrap();

        // Register IVector::IndexOf at slot 9 (6=GetAt, 7=Size, 8=GetView, 9=IndexOf).
        let mut holder_iface = table.register_interface("IVector_HolderRef", holder_iids.vector);
        for slot in 6..=8 {
            holder_iface = holder_iface
                .add_method(&format!("Stub{slot}"), crate::MethodSignature::new(&table));
        }
        holder_iface = holder_iface.add_method(
            "IndexOf",
            crate::MethodSignature::new(&table)
                .add_in(holder_ty)
                .add_out(table.u32_type())
                .add_out(table.bool_type()),
        );
        let index_of = holder_iface.method(9).unwrap();

        let hit = index_of
            .invoke(holder_vec_ptr, &[WinRTValue::Struct(h_needle)])
            .unwrap();
        assert!(matches!(
            hit.as_slice(),
            [WinRTValue::U32(0), WinRTValue::Bool(true)]
        ));
        let miss = index_of
            .invoke(holder_vec_ptr, &[WinRTValue::Struct(h_miss)])
            .unwrap();
        assert!(matches!(
            miss.as_slice(),
            [WinRTValue::U32(0), WinRTValue::Bool(false)]
        ));
        drop((holder_vec_guard, raw_holder_vec));
    }

    #[test]
    fn test_create_vector_view_is_immutable_and_preserves_provenance_and_agility() {
        use crate::WinRTValue;
        use crate::com_helpers::E_NOINTERFACE;
        use windows::core::imp::IAgileObject;
        use windows_collections::IVectorView;

        crate::test_apartment::initialize_mta();
        let table = MetadataTable::new();

        // 1. HSTRING vector view (including lone UTF-16 surrogates): agile, immutable, verified provenance.
        let hstr_type = table.hstring();
        let hstr_iids = table.try_vector_iids(&hstr_type).unwrap();
        let lone = windows_core::HSTRING::from_wide(&[b'x' as u16, 0xD800, b'y' as u16]);
        let repl = windows_core::HSTRING::from_wide(&[b'x' as u16, 0xFFFD, b'y' as u16]);
        let view_val = create_vector_view_value_from_values(
            &[
                WinRTValue::HString(lone.clone()),
                WinRTValue::HString(repl.clone()),
            ],
            &hstr_type,
            hstr_iids.clone(),
        )
        .unwrap();
        let WinRTValue::Object(obj) = &view_val else {
            panic!("expected Object");
        };
        assert_eq!(obj.known_iid(), hstr_iids.vector_view);
        assert!(obj.is_inspectable());
        assert!(obj.cast::<IAgileObject>().is_ok());

        let view: IVectorView<windows_core::HSTRING> = obj.as_unknown().cast().unwrap();
        assert_eq!(view.Size().unwrap(), 2);
        assert_eq!(&*view.GetAt(0).unwrap(), &*lone);
        assert_eq!(&*view.GetAt(1).unwrap(), &*repl);
        let mut idx = u32::MAX;
        assert!(view.IndexOf(&lone, &mut idx).unwrap());
        assert_eq!(idx, 0);
        assert!(view.IndexOf(&repl, &mut idx).unwrap());
        assert_eq!(idx, 1);

        // Must reject QI for mutable IVector<T> and IObservableVector<T>.
        let mut raw = std::ptr::null_mut();
        assert_eq!(
            unsafe { obj.as_unknown().query(&hstr_iids.vector, &mut raw) },
            E_NOINTERFACE
        );
        assert!(raw.is_null());
        assert_eq!(
            unsafe {
                obj.as_unknown()
                    .query(&hstr_iids.observable_vector, &mut raw)
            },
            E_NOINTERFACE
        );
        assert!(raw.is_null());

        // IIterable<T> QI still works.
        unsafe { obj.as_unknown().query(&hstr_iids.iterable, &mut raw) }
            .ok()
            .unwrap();
        let _iter_guard = unsafe { IUnknown::from_raw(raw) };

        // 2. COM-bearing vector view stays non-agile and rejects IVector QI.
        let obj_type = table.object();
        let obj_iids = table.try_vector_iids(&obj_type).unwrap();
        let obj_view_val =
            create_vector_view_value_from_values(&[], &obj_type, obj_iids.clone()).unwrap();
        let WinRTValue::Object(obj_view) = &obj_view_val else {
            panic!("expected Object");
        };
        assert_eq!(obj_view.known_iid(), obj_iids.vector_view);
        assert!(obj_view.cast::<IAgileObject>().is_err());
        assert_eq!(
            unsafe { obj_view.as_unknown().query(&obj_iids.vector, &mut raw) },
            E_NOINTERFACE
        );
    }
}
