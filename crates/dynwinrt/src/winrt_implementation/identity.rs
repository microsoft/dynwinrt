// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::ffi::c_void;
use std::{
    mem::ManuallyDrop,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr,
    sync::{Arc, Weak},
    thread::{self, ThreadId},
};

use windows::Win32::System::WinRT::{
    IWeakReference, IWeakReference_Vtbl, IWeakReferenceSource_Vtbl,
};
use windows_core::{GUID, HRESULT, IUnknown, Interface};

use super::{E_FAIL, E_NOINTERFACE, E_POINTER, RPC_E_WRONG_THREAD, S_OK};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WeakReferencePolicy {
    /// Exposes `IAgileObject` / `IMarshal` on `IWeakReference` and permits
    /// cross-thread `Resolve`. Safe only when `T::query_interface` and final
    /// `Drop` touch no apartment-bound COM state.
    Agile,
    /// Apartment-bound target owned by `ThreadId`: does NOT expose
    /// `IAgileObject` / `IMarshal` on `IWeakReference`, and fails closed with
    /// `RPC_E_WRONG_THREAD` on foreign threads before upgrading `Weak<T>`.
    ApartmentBound(ThreadId),
}

// One native +1 is one Arc strong reference. Using Arc/Weak keeps failed weak
// resolution on the same destruction path as ordinary Release, including a
// concurrent final Release while QueryInterface rejects the requested IID.
pub(crate) trait ComIdentity: Send + Sync + 'static {
    unsafe fn query_interface(
        this: *mut c_void,
        iid: *const GUID,
        result: *mut *mut c_void,
    ) -> HRESULT;
}

pub(crate) unsafe fn borrowed<T>(this: *mut c_void) -> ManuallyDrop<Arc<T>> {
    ManuallyDrop::new(unsafe { Arc::from_raw(this.cast::<T>()) })
}

pub(crate) unsafe fn pin<T>(this: *mut c_void) -> Arc<T> {
    unsafe {
        Arc::increment_strong_count(this.cast::<T>());
        Arc::from_raw(this.cast::<T>())
    }
}

pub(crate) unsafe extern "system" fn add_ref<T>(this: *mut c_void) -> u32 {
    let owner = unsafe { borrowed::<T>(this) };
    unsafe { Arc::increment_strong_count(this.cast::<T>()) };
    Arc::strong_count(&owner) as u32
}

pub(crate) unsafe extern "system" fn release<T>(this: *mut c_void) -> u32 {
    let owner = unsafe { Arc::from_raw(this.cast::<T>()) };
    let remaining = Arc::strong_count(&owner) - 1;
    if catch_unwind(AssertUnwindSafe(|| drop(owner))).is_err() {
        eprintln!("[dynwinrt] Panic while releasing a WinRT implementation reference");
    }
    remaining as u32
}

#[repr(C)]
pub(crate) struct WeakSource<T: ComIdentity> {
    vtable: *const IWeakReferenceSource_Vtbl,
    pub owner: *mut T,
    policy: WeakReferencePolicy,
}

impl<T: ComIdentity> WeakSource<T> {
    pub fn new() -> Self {
        Self::new_with_policy(WeakReferencePolicy::Agile)
    }

    pub fn new_with_policy(policy: WeakReferencePolicy) -> Self {
        Self {
            vtable: &Self::VTABLE,
            owner: ptr::null_mut(),
            policy,
        }
    }

    const VTABLE: IWeakReferenceSource_Vtbl = IWeakReferenceSource_Vtbl {
        base__: windows_core::IUnknown_Vtbl {
            QueryInterface: Self::query,
            AddRef: Self::add_ref,
            Release: Self::release,
        },
        GetWeakReference: Self::get_weak_reference,
    };

    unsafe fn owner(this: *mut c_void) -> *mut c_void {
        unsafe { (*this.cast::<Self>()).owner.cast() }
    }

    unsafe extern "system" fn query(
        this: *mut c_void,
        iid: *const GUID,
        result: *mut *mut c_void,
    ) -> HRESULT {
        unsafe { T::query_interface(Self::owner(this), iid, result) }
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        unsafe { add_ref::<T>(Self::owner(this)) }
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        unsafe { release::<T>(Self::owner(this)) }
    }

    unsafe extern "system" fn get_weak_reference(
        this: *mut c_void,
        result: *mut *mut c_void,
    ) -> HRESULT {
        if result.is_null() {
            return E_POINTER;
        }
        unsafe { result.write(ptr::null_mut()) };
        match catch_unwind(AssertUnwindSafe(|| {
            let source = unsafe { &*this.cast::<Self>() };
            let owner = unsafe { borrowed::<T>(source.owner.cast()) };
            let weak = Arc::new(NativeWeakReference::<T> {
                vtable: &NativeWeakReference::<T>::VTABLE,
                owner: Arc::downgrade(&owner),
                policy: source.policy,
                #[cfg(test)]
                after_upgrade: std::sync::Mutex::new(None),
            });
            unsafe { result.write(Arc::into_raw(weak).cast_mut().cast()) };
        })) {
            Ok(()) => S_OK,
            Err(_) => E_FAIL,
        }
    }
}

#[repr(C)]
pub(crate) struct NativeWeakReference<T: ComIdentity> {
    vtable: *const IWeakReference_Vtbl,
    owner: Weak<T>,
    policy: WeakReferencePolicy,
    #[cfg(test)]
    after_upgrade: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

// This separate weak-reference identity contains no apartment-bound values.
// Apartment-bound targets reject foreign threads before upgrading Weak<T>.
unsafe impl<T: ComIdentity> Send for NativeWeakReference<T> {}
unsafe impl<T: ComIdentity> Sync for NativeWeakReference<T> {}

impl<T: ComIdentity> NativeWeakReference<T> {
    const VTABLE: IWeakReference_Vtbl = IWeakReference_Vtbl {
        base__: windows_core::IUnknown_Vtbl {
            QueryInterface: Self::query,
            AddRef: add_ref::<Self>,
            Release: release::<Self>,
        },
        Resolve: Self::resolve,
    };

    unsafe extern "system" fn query(
        this: *mut c_void,
        iid: *const GUID,
        result: *mut *mut c_void,
    ) -> HRESULT {
        if result.is_null() {
            return E_POINTER;
        }
        unsafe { result.write(ptr::null_mut()) };
        if iid.is_null() {
            return E_POINTER;
        }
        let weak = unsafe { &*this.cast::<Self>() };
        let iid = unsafe { &*iid };
        let is_agile = weak.policy == WeakReferencePolicy::Agile;
        if *iid == IUnknown::IID
            || *iid == IWeakReference::IID
            || (is_agile && *iid == windows_core::imp::IAgileObject::IID)
        {
            unsafe {
                add_ref::<Self>(this);
                result.write(this);
            }
            S_OK
        } else if is_agile && *iid == windows_core::imp::IMarshal::IID {
            // Encapsulated pinned windows-core helper; only agile weak-reference
            // objects expose FTM so apartment-bound targets are marshaled by COM.
            unsafe {
                add_ref::<Self>(this);
                windows_core::imp::marshaler(IUnknown::from_raw(this), result)
            }
        } else {
            E_NOINTERFACE
        }
    }

    unsafe extern "system" fn resolve(
        this: *mut c_void,
        iid: *const GUID,
        result: *mut *mut c_void,
    ) -> HRESULT {
        if result.is_null() {
            return E_POINTER;
        }
        unsafe { result.write(ptr::null_mut()) };
        if iid.is_null() {
            return E_POINTER;
        }
        catch_unwind(AssertUnwindSafe(|| {
            let weak = unsafe { &*this.cast::<Self>() };
            if let WeakReferencePolicy::ApartmentBound(owner_thread) = weak.policy
                && thread::current().id() != owner_thread
            {
                return RPC_E_WRONG_THREAD;
            }
            let Some(owner) = weak.owner.upgrade() else {
                return S_OK;
            };
            #[cfg(test)]
            {
                let hook = weak.after_upgrade.lock().unwrap().take();
                if let Some(hook) = hook {
                    hook();
                }
            }
            // `owner` releases through Arc on every return path, including
            // E_NOINTERFACE when this pin became the final strong reference.
            unsafe { T::query_interface(Arc::as_ptr(&owner).cast_mut().cast(), iid, result) }
        }))
        .unwrap_or(E_FAIL)
    }

    #[cfg(test)]
    pub fn after_upgrade(&self, hook: impl FnOnce() + Send + 'static) {
        *self.after_upgrade.lock().unwrap() = Some(Box::new(hook));
    }
}
