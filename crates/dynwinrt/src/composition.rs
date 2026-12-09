// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(unsafe_op_in_unsafe_fn)]

//! Reusable WinRT outer/inner composition support.
//!
//! A composed outer owns the factory's non-delegating `inner` pointer. Public
//! interfaces are obtained by forwarding QI to that inner, but every forwarded
//! interface must return the outer from QI(IUnknown). This preserves one COM
//! identity and fails closed if a factory does not honor WinRT aggregation.

use core::ffi::c_void;
use std::collections::{HashMap, HashSet};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::thread::{self, ThreadId};

use windows::Win32::System::Com::{CoTaskMemAlloc, CoTaskMemFree};
use windows::Win32::System::WinRT::IWeakReferenceSource;
use windows_core::{GUID, HRESULT, IInspectable, IUnknown, Interface};

use crate::com_helpers::{E_FAIL, E_NOINTERFACE, E_POINTER, IInspectableVtbl, S_OK};
use crate::native_callback::{CallbackAbiType, CallbackSignature};
use crate::winrt_implementation::{
    InterfacePlan, WinRtImplementationCallback, WinRtInterfaceDefinition, identity,
};
use crate::{MetadataTable, MethodHandle, MethodSignature, WinRTValue, WinRtMethodDefinition};

const E_OUTOFMEMORY: HRESULT = HRESULT(0x8007000Eu32 as i32);
const E_INVALIDARG: HRESULT = HRESULT(0x80070057u32 as i32);
const E_UNEXPECTED: HRESULT = HRESULT(0x8000FFFFu32 as i32);
const RPC_E_WRONG_THREAD: HRESULT = HRESULT(0x8001010Eu32 as i32);
const RO_E_CLOSED: HRESULT = HRESULT(0x80000013u32 as i32);

fn error(code: HRESULT, message: impl AsRef<str>) -> windows_core::Error {
    windows_core::Error::new(code, message.as_ref())
}

fn invalid_argument(message: impl AsRef<str>) -> windows_core::Error {
    error(E_INVALIDARG, message)
}

/// Legacy fixed-ABI override shapes preserved for Rust API compatibility.
///
/// New callers should use [`ComposedOverrideInterface`], [`ComposedOverridePlan`],
/// and [`compose_winrt_with_override_plans`] for arbitrary interfaces, slot counts,
/// and complete WinRT signatures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalOverrideAbi {
    Void0,
    SizeF32ToSizeF32,
    HStringBoolToBool,
}

pub type LocalOverrideVoidCallback = Arc<dyn Fn() -> HRESULT + Send + Sync>;
pub type LocalOverrideSizeCallback =
    Arc<dyn Fn(f32, f32, &mut f32, &mut f32) -> HRESULT + Send + Sync>;

enum LocalOverrideCallback {
    Void(LocalOverrideVoidCallback),
    Size(LocalOverrideSizeCallback),
}

/// Legacy description of one overridable local WinRT interface.
///
/// Translated internally onto the generalized [`ComposedOverridePlan`] engine.
pub struct LocalOverrideInterface {
    iid: GUID,
    methods: Vec<LocalOverrideAbi>,
    callbacks: HashMap<usize, LocalOverrideCallback>,
}

impl LocalOverrideInterface {
    pub fn new(iid: GUID, methods: Vec<LocalOverrideAbi>) -> windows_core::Result<Self> {
        if methods.is_empty() {
            return Err(windows_core::Error::from_hresult(E_INVALIDARG));
        }
        Ok(Self {
            iid,
            methods,
            callbacks: HashMap::new(),
        })
    }

    /// Install a callback by absolute vtable index.
    pub fn with_void_callback(
        mut self,
        vtable_index: usize,
        callback: LocalOverrideVoidCallback,
    ) -> windows_core::Result<Self> {
        let Some(method_index) = vtable_index.checked_sub(6) else {
            return Err(windows_core::Error::from_hresult(E_INVALIDARG));
        };
        if self.methods.get(method_index) != Some(&LocalOverrideAbi::Void0)
            || self
                .callbacks
                .insert(method_index, LocalOverrideCallback::Void(callback))
                .is_some()
        {
            return Err(windows_core::Error::from_hresult(E_INVALIDARG));
        }
        Ok(self)
    }

    pub fn with_size_callback(
        mut self,
        vtable_index: usize,
        callback: LocalOverrideSizeCallback,
    ) -> windows_core::Result<Self> {
        let Some(method_index) = vtable_index.checked_sub(6) else {
            return Err(windows_core::Error::from_hresult(E_INVALIDARG));
        };
        if self.methods.get(method_index) != Some(&LocalOverrideAbi::SizeF32ToSizeF32)
            || self
                .callbacks
                .insert(method_index, LocalOverrideCallback::Size(callback))
                .is_some()
        {
            return Err(windows_core::Error::from_hresult(E_INVALIDARG));
        }
        Ok(self)
    }
}

/// Callback invoked for an overridden virtual method on a composed WinRT object.
///
/// Arguments are `(interface_index, vtable_index, inputs)` and outputs follow
/// WinRT signature order (explicit out parameters, then projected return value),
/// matching `WinRtImplementationCallback`.
pub type WinRtOverrideCallback = WinRtImplementationCallback;

/// Metadata description of one local overridable WinRT interface on a composed outer.
///
/// Every method slot starting at vtable index 6 must be described in
/// `definition` so un-overridden slots can forward with exact ABI fidelity to
/// the aggregated inner object. Only slots listed in `overridden_slots` invoke
/// the language callback; all other slots forward directly to `inner`.
#[derive(Debug, Clone)]
pub struct ComposedOverrideInterface {
    pub definition: WinRtInterfaceDefinition,
    pub overridden_slots: Vec<usize>,
}

#[derive(Debug, Clone)]
struct ComposedInterfacePlan {
    plan: InterfacePlan,
    overridden_slots: Box<[bool]>,
}

/// Immutable, validated set of local overridable interfaces for a composed outer.
#[derive(Debug, Clone)]
pub struct ComposedOverridePlan {
    interfaces: Vec<ComposedInterfacePlan>,
}

impl ComposedOverridePlan {
    pub fn new(interfaces: Vec<ComposedOverrideInterface>) -> windows_core::Result<Self> {
        let mut seen_iids = HashSet::with_capacity(interfaces.len());
        let mut plans = Vec::with_capacity(interfaces.len());
        for entry in interfaces {
            let plan = InterfacePlan::from_definition(entry.definition)?;
            if !seen_iids.insert(plan.iid) {
                return Err(invalid_argument(format!(
                    "Duplicate WinRT override interface IID {:?}",
                    plan.iid
                )));
            }
            if plan.methods.is_empty() {
                return Err(invalid_argument(format!(
                    "{}: overridable interface must contain at least one method",
                    plan.name
                )));
            }
            let mut overridden = vec![false; plan.methods.len()];
            for slot in entry.overridden_slots {
                let Some(method_index) = slot.checked_sub(6) else {
                    return Err(invalid_argument(format!(
                        "{}: override slot {slot} is below IInspectable slot 6",
                        plan.name
                    )));
                };
                let Some(flag) = overridden.get_mut(method_index) else {
                    return Err(invalid_argument(format!(
                        "{}: override slot {slot} is out of range ({} methods)",
                        plan.name,
                        plan.methods.len()
                    )));
                };
                if *flag {
                    return Err(invalid_argument(format!(
                        "{}: duplicate override slot {slot}",
                        plan.name
                    )));
                }
                *flag = true;
            }
            plans.push(ComposedInterfacePlan {
                plan,
                overridden_slots: overridden.into_boxed_slice(),
            });
        }
        Ok(Self { interfaces: plans })
    }

    pub fn is_empty(&self) -> bool {
        self.interfaces.is_empty()
    }
}

type OverrideStatusCallback = Arc<
    dyn Fn(usize, usize, &[WinRTValue]) -> windows_core::Result<(HRESULT, Vec<WinRTValue>)>
        + Send
        + Sync,
>;

#[derive(Clone)]
enum OverrideDispatcher {
    Standard(WinRtOverrideCallback),
    WithStatus(OverrideStatusCallback),
}

impl OverrideDispatcher {
    fn invoke(
        &self,
        interface_index: usize,
        slot: usize,
        inputs: &[WinRTValue],
    ) -> windows_core::Result<(HRESULT, Vec<WinRTValue>)> {
        match self {
            Self::Standard(cb) => cb(interface_index, slot, inputs).map(|outs| (S_OK, outs)),
            Self::WithStatus(cb) => cb(interface_index, slot, inputs),
        }
    }
}

struct OverrideControl {
    owner_thread: ThreadId,
    closed: AtomicBool,
    weak_requested: AtomicBool,
    callback: Mutex<Option<OverrideDispatcher>>,
    last_error: Mutex<Option<String>>,
}

impl OverrideControl {
    fn new(callback: OverrideDispatcher) -> Self {
        Self {
            owner_thread: thread::current().id(),
            closed: AtomicBool::new(false),
            weak_requested: AtomicBool::new(false),
            callback: Mutex::new(Some(callback)),
            last_error: Mutex::new(None),
        }
    }

    fn dispatcher(&self) -> windows_core::Result<OverrideDispatcher> {
        if thread::current().id() != self.owner_thread {
            return Err(error(
                RPC_E_WRONG_THREAD,
                "WinRT override callbacks require the creating thread; no cross-apartment dispatcher is installed",
            ));
        }
        self.callback
            .lock()
            .map_err(|_| error(E_FAIL, "WinRT override callback state is poisoned"))?
            .clone()
            .ok_or_else(|| error(RO_E_CLOSED, "WinRT override callbacks are disconnected"))
    }

    fn disconnect(&self) -> windows_core::Result<()> {
        let callback = {
            let mut slot = self
                .callback
                .lock()
                .map_err(|_| error(E_FAIL, "WinRT override callback state is poisoned"))?;
            self.closed.store(true, Ordering::Release);
            slot.take()
        };
        drop(callback);
        Ok(())
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    fn record_error(&self, message: String) {
        match self.last_error.lock() {
            Ok(mut slot) => *slot = Some(message),
            Err(_) => crate::diagnostics::stderr_ln!(
                "[dynwinrt] WinRT override error state is poisoned: {message}"
            ),
        }
    }

    fn take_error(&self) -> Option<String> {
        match self.last_error.lock() {
            Ok(mut slot) => slot.take(),
            Err(_) => Some("WinRT override error state is poisoned".into()),
        }
    }
}

/// Non-owning handle to a composed `DynamicOuter`'s lifecycle and diagnostics.
///
/// Holding this controller never adds a COM reference to the composed outer.
/// Language bindings can use it for conservative GC cycle-breaking and explicit
/// callback disconnection without preventing deterministic COM teardown.
#[derive(Clone)]
pub struct ComposedOuterController {
    outer: Weak<DynamicOuter>,
    control: Arc<OverrideControl>,
}

// `Weak<DynamicOuter>` and `Arc<OverrideControl>` are atomic and thread-safe.
unsafe impl Send for ComposedOuterController {}
unsafe impl Sync for ComposedOuterController {}

impl ComposedOuterController {
    /// Conservative GC hint: returns `true` when the composed outer is already
    /// destroyed or when no native references beyond `expected_refs` exist (and
    /// no native weak reference was handed out).
    ///
    /// Never calls `Weak::upgrade()`, so checking from any thread can never
    /// transiently acquire the final strong reference and drop an apartment-bound
    /// `inner` on the wrong thread.
    pub fn has_only_refs(&self, expected_refs: usize) -> bool {
        let strong = self.outer.strong_count();
        strong == 0
            || (!self.control.weak_requested.load(Ordering::Acquire) && strong <= expected_refs)
    }

    /// Returns `true` if the composed native outer still has at least one strong COM reference.
    pub fn is_alive(&self) -> bool {
        self.outer.strong_count() > 0
    }

    /// Disconnect override callbacks immediately. In-flight callbacks finish safely;
    /// subsequent override invocations return `RO_E_CLOSED`.
    pub fn disconnect(&self) -> windows_core::Result<()> {
        self.control.disconnect()
    }

    pub fn is_closed(&self) -> bool {
        self.control.is_closed()
    }

    pub fn take_error(&self) -> Option<String> {
        self.control.take_error()
    }
}

unsafe fn query_inner_interface(
    inner: &IUnknown,
    iid: &GUID,
) -> std::result::Result<IUnknown, HRESULT> {
    let mut result = ptr::null_mut();
    let hr = inner.query(iid, &mut result);
    if hr.is_err() {
        if !result.is_null() {
            drop(IUnknown::from_raw(result));
        }
        return Err(hr);
    }
    if result.is_null() {
        return Err(E_NOINTERFACE);
    }
    Ok(IUnknown::from_raw(result))
}

unsafe fn query_delegating_inner_interface(
    inner: &IUnknown,
    outer_identity: *mut c_void,
    iid: &GUID,
) -> std::result::Result<IUnknown, HRESULT> {
    let forwarded_owner = query_inner_interface(inner, iid)?;
    // Aggregated public/base interfaces must delegate IUnknown to this outer so
    // non-delegating inner identities can never escape outer lifetime control.
    let mut controlling = ptr::null_mut();
    let identity_hr = forwarded_owner.query(&IUnknown::IID, &mut controlling);
    if identity_hr.is_err() || controlling != outer_identity {
        if !controlling.is_null() {
            drop(IUnknown::from_raw(controlling));
        }
        return Err(E_NOINTERFACE);
    }
    drop(IUnknown::from_raw(controlling));
    Ok(forwarded_owner)
}

unsafe fn query_forwarded_inner(
    inner: &IUnknown,
    identity: *mut c_void,
    iid: &GUID,
    result: *mut *mut c_void,
) -> HRESULT {
    let forwarded_owner = match query_delegating_inner_interface(inner, identity, iid) {
        Ok(owner) => owner,
        Err(hr) => return hr,
    };
    *result = forwarded_owner.as_raw();
    std::mem::forget(forwarded_owner);
    S_OK
}

unsafe fn combine_iids(
    inner: Option<IUnknown>,
    local_iids: &[GUID],
    count: *mut u32,
    result: *mut *mut GUID,
) -> HRESULT {
    if count.is_null() || result.is_null() {
        return E_POINTER;
    }
    *count = 0;
    *result = ptr::null_mut();

    let mut inner_count = 0;
    let mut inner_iids = ptr::null_mut();
    if let Some(inner) = inner {
        let vtable = *(inner.as_raw() as *const *const IInspectableVtbl);
        let hr = ((*vtable).get_iids)(inner.as_raw(), &mut inner_count, &mut inner_iids);
        if hr.is_err() {
            if !inner_iids.is_null() {
                CoTaskMemFree(Some(inner_iids.cast()));
            }
            return hr;
        }
        if inner_count != 0 && inner_iids.is_null() {
            return E_FAIL;
        }
    }

    let total = match local_iids.len().checked_add(inner_count as usize) {
        Some(total) => total,
        None => {
            if !inner_iids.is_null() {
                CoTaskMemFree(Some(inner_iids.cast()));
            }
            return E_OUTOFMEMORY;
        }
    };
    if total > u32::MAX as usize {
        if !inner_iids.is_null() {
            CoTaskMemFree(Some(inner_iids.cast()));
        }
        return E_OUTOFMEMORY;
    }
    if total == 0 {
        return S_OK;
    }
    let bytes = match total.checked_mul(std::mem::size_of::<GUID>()) {
        Some(bytes) => bytes,
        None => {
            if !inner_iids.is_null() {
                CoTaskMemFree(Some(inner_iids.cast()));
            }
            return E_OUTOFMEMORY;
        }
    };
    let combined = CoTaskMemAlloc(bytes) as *mut GUID;
    if combined.is_null() {
        if !inner_iids.is_null() {
            CoTaskMemFree(Some(inner_iids.cast()));
        }
        return E_OUTOFMEMORY;
    }
    ptr::copy_nonoverlapping(local_iids.as_ptr(), combined, local_iids.len());
    if inner_count != 0 {
        ptr::copy_nonoverlapping(
            inner_iids,
            combined.add(local_iids.len()),
            inner_count as usize,
        );
    }
    if !inner_iids.is_null() {
        CoTaskMemFree(Some(inner_iids.cast()));
    }
    *count = total as u32;
    *result = combined;
    S_OK
}

unsafe fn inner_runtime_class_name(inner: Option<IUnknown>, result: *mut *mut c_void) -> HRESULT {
    if result.is_null() {
        return E_POINTER;
    }
    match inner {
        Some(inner) => {
            let vtable = *(inner.as_raw() as *const *const IInspectableVtbl);
            ((*vtable).get_runtime_class_name)(inner.as_raw(), result)
        }
        None => {
            *result = ptr::null_mut();
            S_OK
        }
    }
}

unsafe fn inner_trust_level(inner: Option<IUnknown>, result: *mut i32) -> HRESULT {
    if result.is_null() {
        return E_POINTER;
    }
    match inner {
        Some(inner) => {
            let vtable = *(inner.as_raw() as *const *const IInspectableVtbl);
            ((*vtable).get_trust_level)(inner.as_raw(), result)
        }
        None => {
            *result = 0;
            S_OK
        }
    }
}

/// Shared identity, weak-reference, and owned-inner state for composed outer objects.
///
/// The outer type `T` is managed via `Arc<T>` (`identity::add_ref`/`release`),
/// and weak references obey `agile` (`WeakReferencePolicy::Agile` vs
/// `WeakReferencePolicy::ApartmentBound`). Implementors embedding this state
/// may only claim `Send`/`Sync` when every additional local-interface field
/// and callback is independently thread-safe; the state does not make an
/// apartment-bound WinRT object agile.
pub(crate) struct CompositionState<T: identity::ComIdentity> {
    inner: Mutex<Option<IUnknown>>,
    agile: bool,
    weak_source: Box<identity::WeakSource<T>>,
}

impl<T: identity::ComIdentity> CompositionState<T> {
    pub(crate) fn new(agile: bool) -> Self {
        let weak_policy = if agile {
            identity::WeakReferencePolicy::Agile
        } else {
            identity::WeakReferencePolicy::ApartmentBound(thread::current().id())
        };
        Self {
            inner: Mutex::new(None),
            agile,
            weak_source: Box::new(identity::WeakSource::new_with_policy(weak_policy)),
        }
    }

    pub(crate) fn set_owner(&mut self, owner: *mut T) {
        self.weak_source.owner = owner;
    }

    pub(crate) fn set_inner(&self, inner: IUnknown) -> windows_core::Result<()> {
        let mut slot = self
            .inner
            .lock()
            .map_err(|_| windows_core::Error::from_hresult(E_FAIL))?;
        if slot.is_some() {
            return Err(windows_core::Error::from_hresult(E_UNEXPECTED));
        }
        *slot = Some(inner);
        Ok(())
    }

    fn inner(&self) -> std::result::Result<Option<IUnknown>, HRESULT> {
        self.inner
            .lock()
            .map(|inner| inner.clone())
            .map_err(|_| E_FAIL)
    }

    /// Resolve local interfaces before forwarding to the aggregated inner.
    pub(crate) unsafe fn query_interface(
        &self,
        identity: *mut c_void,
        iid: *const GUID,
        result: *mut *mut c_void,
        local: impl FnOnce(&GUID) -> Option<*mut c_void>,
    ) -> HRESULT {
        if result.is_null() {
            return E_POINTER;
        }
        *result = ptr::null_mut();
        if iid.is_null() {
            return E_POINTER;
        }
        let owner = identity::pin::<T>(identity);
        let hr = match crate::diagnostics::catch_ffi_unwind(|| {
            let iid = &*iid;
            if *iid == IUnknown::IID || *iid == IInspectable::IID {
                *result = identity;
                identity::add_ref::<T>(identity);
                return S_OK;
            }
            if *iid == windows_core::imp::IAgileObject::IID {
                if self.agile {
                    *result = identity;
                    identity::add_ref::<T>(identity);
                    return S_OK;
                }
                return E_NOINTERFACE;
            }
            if *iid == windows_core::imp::IMarshal::IID {
                if self.agile {
                    identity::add_ref::<T>(identity);
                    return windows_core::imp::marshaler(IUnknown::from_raw(identity), result);
                }
                return E_NOINTERFACE;
            }
            if let Some(local) = local(iid) {
                *result = local;
                identity::add_ref::<T>(identity);
                return S_OK;
            }
            if *iid == IWeakReferenceSource::IID {
                *result = ptr::from_ref(self.weak_source.as_ref()).cast_mut().cast();
                identity::add_ref::<T>(identity);
                return S_OK;
            }

            let Some(inner) = (match self.inner() {
                Ok(inner) => inner,
                Err(error) => return error,
            }) else {
                return E_NOINTERFACE;
            };
            query_forwarded_inner(&inner, identity, iid, result)
        }) {
            Some(hr) => hr,
            None => {
                *result = ptr::null_mut();
                E_FAIL
            }
        };
        drop(owner);
        hr
    }

    pub(crate) unsafe fn get_iids(
        &self,
        identity: *mut c_void,
        local_iids: &[GUID],
        count: *mut u32,
        result: *mut *mut GUID,
    ) -> HRESULT {
        let owner = identity::pin::<T>(identity);
        let hr = crate::diagnostics::catch_ffi_unwind(|| {
            let inner = match self.inner() {
                Ok(inner) => inner,
                Err(error) => return error,
            };
            combine_iids(inner, local_iids, count, result)
        })
        .unwrap_or(E_FAIL);
        drop(owner);
        hr
    }

    pub(crate) unsafe fn get_runtime_class_name(
        &self,
        identity: *mut c_void,
        result: *mut *mut c_void,
    ) -> HRESULT {
        let owner = identity::pin::<T>(identity);
        let hr = crate::diagnostics::catch_ffi_unwind(|| {
            let inner = match self.inner() {
                Ok(inner) => inner,
                Err(error) => return error,
            };
            inner_runtime_class_name(inner, result)
        })
        .unwrap_or(E_FAIL);
        drop(owner);
        hr
    }

    pub(crate) unsafe fn get_trust_level(
        &self,
        identity: *mut c_void,
        result: *mut i32,
    ) -> HRESULT {
        let owner = identity::pin::<T>(identity);
        let hr = crate::diagnostics::catch_ffi_unwind(|| {
            let inner = match self.inner() {
                Ok(inner) => inner,
                Err(error) => return error,
            };
            inner_trust_level(inner, result)
        })
        .unwrap_or(E_FAIL);
        drop(owner);
        hr
    }
}

#[repr(C)]
struct GenericOuter {
    vtable: *const IInspectableVtbl,
    agile: bool,
    inner: Mutex<Option<IUnknown>>,
    weak_source: Box<identity::WeakSource<GenericOuter>>,
}

// Safety: `GenericOuter` holds immutable/synchronized fields (`Mutex`, atomic
// `Arc` refcount). When `agile == false`, `IAgileObject`/`IMarshal` return
// `E_NOINTERFACE` and `IWeakReference` is apartment-bound.
unsafe impl Send for GenericOuter {}
unsafe impl Sync for GenericOuter {}

impl identity::ComIdentity for GenericOuter {
    unsafe fn query_interface(
        this: *mut c_void,
        iid: *const GUID,
        result: *mut *mut c_void,
    ) -> HRESULT {
        Self::query_interface(this, iid, result)
    }
}

static GENERIC_OUTER_VTABLE: IInspectableVtbl = IInspectableVtbl {
    base: windows_core::IUnknown_Vtbl {
        QueryInterface: GenericOuter::query_interface,
        AddRef: GenericOuter::add_ref,
        Release: GenericOuter::release,
    },
    get_iids: GenericOuter::get_iids,
    get_runtime_class_name: GenericOuter::get_runtime_class_name,
    get_trust_level: GenericOuter::get_trust_level,
};

impl GenericOuter {
    fn create(agile: bool) -> IUnknown {
        let weak_policy = if agile {
            identity::WeakReferencePolicy::Agile
        } else {
            identity::WeakReferencePolicy::ApartmentBound(thread::current().id())
        };
        let mut outer = Arc::new(Self {
            vtable: &GENERIC_OUTER_VTABLE,
            agile,
            inner: Mutex::new(None),
            weak_source: Box::new(identity::WeakSource::new_with_policy(weak_policy)),
        });
        let owner_ptr = Arc::as_ptr(&outer).cast_mut();
        let unpublished =
            Arc::get_mut(&mut outer).expect("freshly allocated GenericOuter has unique ownership");
        unpublished.weak_source.owner = owner_ptr;
        unsafe { IUnknown::from_raw(Arc::into_raw(outer).cast_mut().cast()) }
    }
}

#[repr(C)]
struct DynamicLocalInterface {
    vtable: *const *const c_void,
    owner: *mut DynamicOuter,
    interface_index: usize,
    _vtable_storage: Box<[*const c_void]>,
}

#[repr(C)]
struct DynamicOuter {
    vtable: *const IInspectableVtbl,
    agile: bool,
    inner: Mutex<Option<IUnknown>>,
    control: Arc<OverrideControl>,
    plan: ComposedOverridePlan,
    local_iids: Box<[GUID]>,
    #[allow(clippy::vec_box)]
    local_interfaces: Vec<Box<DynamicLocalInterface>>,
    weak_source: Box<identity::WeakSource<DynamicOuter>>,
}

static DYNAMIC_OUTER_VTABLE: IInspectableVtbl = IInspectableVtbl {
    base: windows_core::IUnknown_Vtbl {
        QueryInterface: DynamicOuter::query_interface,
        AddRef: DynamicOuter::add_ref,
        Release: DynamicOuter::release,
    },
    get_iids: DynamicOuter::get_iids,
    get_runtime_class_name: DynamicOuter::get_runtime_class_name,
    get_trust_level: DynamicOuter::get_trust_level,
};

// All native storage is immutable after publication, refcounts are atomic via
// Arc/Weak, and inner/callback state is synchronized. Callbacks still enforce
// owner-thread dispatch regardless of `agile`.
unsafe impl Send for DynamicOuter {}
unsafe impl Sync for DynamicOuter {}

impl Drop for DynamicOuter {
    fn drop(&mut self) {
        match crate::diagnostics::catch_ffi_unwind(|| self.control.disconnect()) {
            Some(Ok(())) => {}
            Some(Err(err)) => {
                crate::diagnostics::stderr_ln!(
                    "[dynwinrt] Composed outer callback destruction: {err}"
                )
            }
            None => crate::diagnostics::stderr_ln!(
                "[dynwinrt] Panic while destroying composed outer callbacks"
            ),
        }
    }
}

impl identity::ComIdentity for DynamicOuter {
    unsafe fn query_interface(
        this: *mut c_void,
        iid: *const GUID,
        result: *mut *mut c_void,
    ) -> HRESULT {
        DynamicOuter::query_interface(this, iid, result)
    }
}

impl DynamicOuter {
    fn create(
        agile: bool,
        plan: ComposedOverridePlan,
        callback: WinRtOverrideCallback,
    ) -> windows_core::Result<(IUnknown, ComposedOuterController)> {
        Self::create_with_dispatcher(agile, plan, OverrideDispatcher::Standard(callback))
    }

    fn create_with_dispatcher(
        agile: bool,
        plan: ComposedOverridePlan,
        dispatcher: OverrideDispatcher,
    ) -> windows_core::Result<(IUnknown, ComposedOuterController)> {
        if plan.is_empty() {
            return Err(invalid_argument(
                "DynamicOuter requires at least one overridable interface",
            ));
        }
        let mut local_interfaces = Vec::with_capacity(plan.interfaces.len());
        let mut local_iids = Vec::with_capacity(plan.interfaces.len());
        for (index, entry) in plan.interfaces.iter().enumerate() {
            let mut slots = vec![
                Self::local_query_interface as *const () as *const c_void,
                Self::local_add_ref as *const () as *const c_void,
                Self::local_release as *const () as *const c_void,
                Self::local_get_iids as *const () as *const c_void,
                Self::local_get_runtime_class_name as *const () as *const c_void,
                Self::local_get_trust_level as *const () as *const c_void,
            ];
            for (method, &is_overridden) in
                entry.plan.methods.iter().zip(entry.overridden_slots.iter())
            {
                let code = if is_overridden {
                    match Self::static_override_code(method.slot, &method.signature) {
                        Some(code) => code,
                        None => crate::native_callback::callback_code(
                            method.slot,
                            method.signature.clone(),
                            Self::dispatch_override_libffi,
                        )
                        .map_err(|message| {
                            error(
                                E_FAIL,
                                format!(
                                    "{}::{} (slot {}): cannot prepare override callback: {message}",
                                    entry.plan.name, method.name, method.slot
                                ),
                            )
                        })?,
                    }
                } else {
                    match Self::static_forward_code(method.slot, &method.signature) {
                        Some(code) => code,
                        None => crate::native_callback::callback_code_with_cif(
                            method.slot,
                            method.signature.clone(),
                            Self::dispatch_forward_libffi,
                        )
                        .map_err(|message| {
                            error(
                                E_FAIL,
                                format!(
                                    "{}::{} (slot {}): cannot prepare forwarding thunk: {message}",
                                    entry.plan.name, method.name, method.slot
                                ),
                            )
                        })?,
                    }
                };
                slots.push(code);
            }
            let storage = slots.into_boxed_slice();
            let vtable = storage.as_ptr();
            local_iids.push(entry.plan.iid);
            local_interfaces.push(Box::new(DynamicLocalInterface {
                vtable,
                owner: ptr::null_mut(),
                interface_index: index,
                _vtable_storage: storage,
            }));
        }

        let control = Arc::new(OverrideControl::new(dispatcher));
        let weak_policy = if agile {
            identity::WeakReferencePolicy::Agile
        } else {
            identity::WeakReferencePolicy::ApartmentBound(thread::current().id())
        };
        let mut outer = Arc::new(Self {
            vtable: &DYNAMIC_OUTER_VTABLE,
            agile,
            inner: Mutex::new(None),
            control: control.clone(),
            plan,
            local_iids: local_iids.into_boxed_slice(),
            local_interfaces,
            weak_source: Box::new(identity::WeakSource::new_with_policy(weak_policy)),
        });
        let owner_ptr = Arc::as_ptr(&outer).cast_mut();
        let unpublished =
            Arc::get_mut(&mut outer).expect("unpublished DynamicOuter is uniquely owned");
        for interface in &mut unpublished.local_interfaces {
            interface.owner = owner_ptr;
        }
        unpublished.weak_source.owner = owner_ptr;
        let controller = ComposedOuterController {
            outer: Arc::downgrade(&outer),
            control,
        };
        let identity = unsafe { IUnknown::from_raw(Arc::into_raw(outer).cast_mut().cast()) };
        Ok((identity, controller))
    }

    unsafe fn from_ptr(this: *mut c_void) -> &'static Self {
        &*(this as *const Self)
    }

    unsafe fn local_from_ptr(this: *mut c_void) -> &'static DynamicLocalInterface {
        &*(this as *const DynamicLocalInterface)
    }

    unsafe fn owner_ptr_from_local(this: *mut c_void) -> *mut c_void {
        Self::local_from_ptr(this).owner.cast()
    }

    fn local_ptr(&self, index: usize) -> *mut c_void {
        ptr::from_ref(self.local_interfaces[index].as_ref())
            .cast_mut()
            .cast()
    }

    fn set_inner(&self, inner: IUnknown) -> windows_core::Result<()> {
        let mut slot = self
            .inner
            .lock()
            .map_err(|_| windows_core::Error::from_hresult(E_FAIL))?;
        if slot.is_some() {
            return Err(windows_core::Error::from_hresult(E_UNEXPECTED));
        }
        *slot = Some(inner);
        Ok(())
    }

    fn inner(&self) -> std::result::Result<Option<IUnknown>, HRESULT> {
        self.inner
            .lock()
            .map(|inner| inner.clone())
            .map_err(|_| E_FAIL)
    }

    unsafe fn inner_interface(&self, iid: &GUID) -> std::result::Result<IUnknown, HRESULT> {
        let Some(inner) = self.inner()? else {
            return Err(E_NOINTERFACE);
        };
        query_inner_interface(&inner, iid)
    }

    unsafe fn forward_interface(
        &self,
        interface_index: usize,
    ) -> std::result::Result<IUnknown, HRESULT> {
        let Some(iid) = self.local_iids.get(interface_index) else {
            return Err(E_INVALIDARG);
        };
        self.inner_interface(iid)
    }

    unsafe extern "system" fn query_interface(
        this: *mut c_void,
        iid: *const GUID,
        result: *mut *mut c_void,
    ) -> HRESULT {
        if result.is_null() {
            return E_POINTER;
        }
        *result = ptr::null_mut();
        if iid.is_null() {
            return E_POINTER;
        }
        let owner = identity::pin::<Self>(this);
        let hr = match crate::diagnostics::catch_ffi_unwind(|| {
            let iid = &*iid;
            if *iid == IUnknown::IID || *iid == IInspectable::IID {
                *result = this;
                identity::add_ref::<Self>(this);
                return S_OK;
            }
            if *iid == windows_core::imp::IAgileObject::IID {
                if owner.agile {
                    *result = this;
                    identity::add_ref::<Self>(this);
                    return S_OK;
                }
                return E_NOINTERFACE;
            }
            if *iid == windows_core::imp::IMarshal::IID {
                if owner.agile {
                    identity::add_ref::<Self>(this);
                    return windows_core::imp::marshaler(IUnknown::from_raw(this), result);
                }
                return E_NOINTERFACE;
            }
            if let Some(index) = owner
                .local_iids
                .iter()
                .position(|candidate| candidate == iid)
            {
                *result = owner.local_ptr(index);
                identity::add_ref::<Self>(this);
                return S_OK;
            }
            if *iid == IWeakReferenceSource::IID {
                owner.control.weak_requested.store(true, Ordering::Release);
                *result = ptr::from_ref(owner.weak_source.as_ref()).cast_mut().cast();
                identity::add_ref::<Self>(this);
                return S_OK;
            }
            let Some(inner) = (match owner.inner() {
                Ok(inner) => inner,
                Err(hr) => return hr,
            }) else {
                return E_NOINTERFACE;
            };
            query_forwarded_inner(&inner, this, iid, result)
        }) {
            Some(hr) => hr,
            None => {
                *result = ptr::null_mut();
                E_FAIL
            }
        };
        drop(owner);
        hr
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        crate::diagnostics::catch_ffi_unwind(|| identity::add_ref::<Self>(this)).unwrap_or(0)
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        identity::release::<Self>(this)
    }

    unsafe extern "system" fn get_iids(
        this: *mut c_void,
        count: *mut u32,
        result: *mut *mut GUID,
    ) -> HRESULT {
        let owner = identity::pin::<Self>(this);
        let hr = crate::diagnostics::catch_ffi_unwind(|| {
            let inner = match owner.inner() {
                Ok(inner) => inner,
                Err(hr) => return hr,
            };
            combine_iids(inner, &owner.local_iids, count, result)
        })
        .unwrap_or(E_FAIL);
        drop(owner);
        hr
    }

    unsafe extern "system" fn get_runtime_class_name(
        this: *mut c_void,
        result: *mut *mut c_void,
    ) -> HRESULT {
        let owner = identity::pin::<Self>(this);
        let hr = crate::diagnostics::catch_ffi_unwind(|| {
            let inner = match owner.inner() {
                Ok(inner) => inner,
                Err(hr) => return hr,
            };
            inner_runtime_class_name(inner, result)
        })
        .unwrap_or(E_FAIL);
        drop(owner);
        hr
    }

    unsafe extern "system" fn get_trust_level(this: *mut c_void, result: *mut i32) -> HRESULT {
        let owner = identity::pin::<Self>(this);
        let hr = crate::diagnostics::catch_ffi_unwind(|| {
            let inner = match owner.inner() {
                Ok(inner) => inner,
                Err(hr) => return hr,
            };
            inner_trust_level(inner, result)
        })
        .unwrap_or(E_FAIL);
        drop(owner);
        hr
    }

    unsafe extern "system" fn local_query_interface(
        this: *mut c_void,
        iid: *const GUID,
        result: *mut *mut c_void,
    ) -> HRESULT {
        Self::query_interface(Self::owner_ptr_from_local(this), iid, result)
    }

    unsafe extern "system" fn local_add_ref(this: *mut c_void) -> u32 {
        Self::add_ref(Self::owner_ptr_from_local(this))
    }

    unsafe extern "system" fn local_release(this: *mut c_void) -> u32 {
        Self::release(Self::owner_ptr_from_local(this))
    }

    unsafe extern "system" fn local_get_iids(
        this: *mut c_void,
        count: *mut u32,
        result: *mut *mut GUID,
    ) -> HRESULT {
        Self::get_iids(Self::owner_ptr_from_local(this), count, result)
    }

    unsafe extern "system" fn local_get_runtime_class_name(
        this: *mut c_void,
        result: *mut *mut c_void,
    ) -> HRESULT {
        Self::get_runtime_class_name(Self::owner_ptr_from_local(this), result)
    }

    unsafe extern "system" fn local_get_trust_level(
        this: *mut c_void,
        result: *mut i32,
    ) -> HRESULT {
        Self::get_trust_level(Self::owner_ptr_from_local(this), result)
    }

    unsafe fn dispatch_override(slot: usize, args: *const *const c_void) -> HRESULT {
        if args.is_null() || (*args).is_null() {
            return E_POINTER;
        }
        let this = (*args).cast::<*mut c_void>().read_unaligned();
        if this.is_null() {
            return E_POINTER;
        }
        let (control, context, invocation) = {
            let local = Self::local_from_ptr(this);
            // Pin the composed outer across the entire callback + output commit so
            // dropping the last external COM reference inside the override cannot
            // free `DynamicOuter` while dispatch is still executing.
            let owner = identity::pin::<Self>(local.owner.cast());
            let interface_index = local.interface_index;
            let control = owner.control.clone();
            let Some(interface) = owner.plan.interfaces.get(interface_index) else {
                return E_INVALIDARG;
            };
            let Some(method) = slot
                .checked_sub(6)
                .and_then(|index| interface.plan.methods.get(index))
            else {
                return E_INVALIDARG;
            };
            let context = format!("{}::{} (slot {slot})", interface.plan.name, method.name);
            let invocation =
                crate::diagnostics::catch_ffi_unwind(|| -> windows_core::Result<HRESULT> {
                    let success_hr = std::cell::Cell::new(S_OK);
                    let success_hr_ref = &success_hr;
                    method.invoke(args, || {
                        let dispatcher = control.dispatcher()?;
                        Ok(move |inputs: &[WinRTValue]| {
                            let (hr, outputs) = dispatcher.invoke(interface_index, slot, inputs)?;
                            success_hr_ref.set(hr);
                            Ok(outputs)
                        })
                    })?;
                    Ok(success_hr.get())
                })
                .unwrap_or_else(|| Err(error(E_FAIL, "Rust panic in WinRT override callback")));
            (control, context, invocation)
        };
        match invocation {
            Ok(hr) => hr,
            Err(cause) => {
                control.record_error(format!(
                    "{context}: 0x{:08X}: {}",
                    cause.code().0 as u32,
                    cause.message()
                ));
                cause.into()
            }
        }
    }

    unsafe fn dispatch_override_libffi(
        slot: usize,
        _signature: &CallbackSignature,
        args: *const *const c_void,
        result: *mut c_void,
    ) {
        if !result.is_null() {
            let hr = Self::dispatch_override(slot, args);
            result.cast::<i32>().write(hr.0);
        }
    }

    unsafe fn dispatch_forward_libffi(
        cif: *mut libffi_sys::ffi_cif,
        slot: usize,
        signature: &CallbackSignature,
        args: *const *const c_void,
        result: *mut c_void,
    ) {
        if result.is_null() {
            return;
        }
        if args.is_null() || (*args).is_null() {
            result.cast::<i32>().write(E_POINTER.0);
            return;
        }
        let this = (*args).cast::<*mut c_void>().read_unaligned();
        if this.is_null() {
            result.cast::<i32>().write(E_POINTER.0);
            return;
        }
        let hr = {
            let local = Self::local_from_ptr(this);
            let owner = identity::pin::<Self>(local.owner.cast());
            let interface_index = local.interface_index;
            crate::diagnostics::catch_ffi_unwind(|| {
                let Some(interface) = owner.plan.interfaces.get(interface_index) else {
                    return E_INVALIDARG;
                };
                let Some(method) = slot
                    .checked_sub(6)
                    .and_then(|index| interface.plan.methods.get(index))
                else {
                    return E_INVALIDARG;
                };
                let inner = match owner.forward_interface(interface_index) {
                    Ok(inner) => inner,
                    Err(hr) => {
                        method.zero_outputs(args);
                        return hr;
                    }
                };
                let fn_ptr = crate::call::get_vtable_function_ptr(inner.as_raw(), slot);
                let hr = crate::native_callback::forward_com_call(
                    cif,
                    fn_ptr,
                    inner.as_raw(),
                    args,
                    signature.parameters().len(),
                );
                drop(inner);
                hr
            })
            .unwrap_or(E_FAIL)
        };
        result.cast::<i32>().write(hr.0);
    }

    unsafe fn dispatch_forward_static(
        this: *mut c_void,
        slot: usize,
        args: &[*const c_void],
        invoke_inner: impl FnOnce(*mut c_void, *const c_void) -> HRESULT,
    ) -> HRESULT {
        if this.is_null() {
            return E_POINTER;
        }
        let local = Self::local_from_ptr(this);
        let owner = identity::pin::<Self>(local.owner.cast());
        let interface_index = local.interface_index;
        let hr = crate::diagnostics::catch_ffi_unwind(|| {
            let Some(interface) = owner.plan.interfaces.get(interface_index) else {
                return E_INVALIDARG;
            };
            let Some(method) = slot
                .checked_sub(6)
                .and_then(|index| interface.plan.methods.get(index))
            else {
                return E_INVALIDARG;
            };
            let inner = match owner.forward_interface(interface_index) {
                Ok(inner) => inner,
                Err(hr) => {
                    method.zero_outputs(args.as_ptr());
                    return hr;
                }
            };
            let fn_ptr = crate::call::get_vtable_function_ptr(inner.as_raw(), slot);
            let hr = invoke_inner(inner.as_raw(), fn_ptr);
            drop(inner);
            hr
        })
        .unwrap_or(E_FAIL);
        drop(owner);
        hr
    }

    unsafe extern "system" fn override_no_args<const SLOT: usize>(this: *mut c_void) -> HRESULT {
        let args = [ptr::from_ref(&this).cast()];
        Self::dispatch_override(SLOT, args.as_ptr())
    }

    unsafe extern "system" fn override_one_pointer<const SLOT: usize>(
        this: *mut c_void,
        value: *mut c_void,
    ) -> HRESULT {
        let args = [ptr::from_ref(&this).cast(), ptr::from_ref(&value).cast()];
        Self::dispatch_override(SLOT, args.as_ptr())
    }

    unsafe extern "system" fn override_two_pointers<const SLOT: usize>(
        this: *mut c_void,
        first: *mut c_void,
        second: *mut c_void,
    ) -> HRESULT {
        let args = [
            ptr::from_ref(&this).cast(),
            ptr::from_ref(&first).cast(),
            ptr::from_ref(&second).cast(),
        ];
        Self::dispatch_override(SLOT, args.as_ptr())
    }

    unsafe extern "system" fn forward_no_args<const SLOT: usize>(this: *mut c_void) -> HRESULT {
        let args = [ptr::from_ref(&this).cast()];
        Self::dispatch_forward_static(this, SLOT, &args, |inner, fn_ptr| {
            let func: unsafe extern "system" fn(*mut c_void) -> HRESULT =
                std::mem::transmute(fn_ptr);
            func(inner)
        })
    }

    unsafe extern "system" fn forward_one_pointer<const SLOT: usize>(
        this: *mut c_void,
        value: *mut c_void,
    ) -> HRESULT {
        let args = [ptr::from_ref(&this).cast(), ptr::from_ref(&value).cast()];
        Self::dispatch_forward_static(this, SLOT, &args, |inner, fn_ptr| {
            let func: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT =
                std::mem::transmute(fn_ptr);
            func(inner, value)
        })
    }

    unsafe extern "system" fn forward_two_pointers<const SLOT: usize>(
        this: *mut c_void,
        first: *mut c_void,
        second: *mut c_void,
    ) -> HRESULT {
        let args = [
            ptr::from_ref(&this).cast(),
            ptr::from_ref(&first).cast(),
            ptr::from_ref(&second).cast(),
        ];
        Self::dispatch_forward_static(this, SLOT, &args, |inner, fn_ptr| {
            let func: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HRESULT =
                std::mem::transmute(fn_ptr);
            func(inner, first, second)
        })
    }

    fn static_override_slot<const SLOT: usize>(
        signature: &CallbackSignature,
    ) -> Option<*const c_void> {
        match signature.parameters() {
            [] => Some(Self::override_no_args::<SLOT> as *const () as *const c_void),
            [CallbackAbiType::Pointer] => {
                Some(Self::override_one_pointer::<SLOT> as *const () as *const c_void)
            }
            [CallbackAbiType::Pointer, CallbackAbiType::Pointer] => {
                Some(Self::override_two_pointers::<SLOT> as *const () as *const c_void)
            }
            _ => None,
        }
    }

    fn static_override_code(slot: usize, signature: &CallbackSignature) -> Option<*const c_void> {
        macro_rules! slots {
            ($($slot:literal),+ $(,)?) => {
                match slot {
                    $($slot => Self::static_override_slot::<$slot>(signature),)+
                    _ => None,
                }
            };
        }
        slots!(6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21)
    }

    fn static_forward_slot<const SLOT: usize>(
        signature: &CallbackSignature,
    ) -> Option<*const c_void> {
        match signature.parameters() {
            [] => Some(Self::forward_no_args::<SLOT> as *const () as *const c_void),
            [CallbackAbiType::Pointer] => {
                Some(Self::forward_one_pointer::<SLOT> as *const () as *const c_void)
            }
            [CallbackAbiType::Pointer, CallbackAbiType::Pointer] => {
                Some(Self::forward_two_pointers::<SLOT> as *const () as *const c_void)
            }
            _ => None,
        }
    }

    fn static_forward_code(slot: usize, signature: &CallbackSignature) -> Option<*const c_void> {
        macro_rules! slots {
            ($($slot:literal),+ $(,)?) => {
                match slot {
                    $($slot => Self::static_forward_slot::<$slot>(signature),)+
                    _ => None,
                }
            };
        }
        slots!(6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21)
    }
}

impl GenericOuter {
    unsafe fn from_ptr(this: *mut c_void) -> &'static Self {
        &*(this as *const Self)
    }

    fn set_inner(&self, inner: IUnknown) -> windows_core::Result<()> {
        let mut slot = self
            .inner
            .lock()
            .map_err(|_| windows_core::Error::from_hresult(E_FAIL))?;
        if slot.is_some() {
            return Err(windows_core::Error::from_hresult(E_UNEXPECTED));
        }
        *slot = Some(inner);
        Ok(())
    }

    fn inner(&self) -> std::result::Result<Option<IUnknown>, HRESULT> {
        self.inner
            .lock()
            .map(|inner| inner.clone())
            .map_err(|_| E_FAIL)
    }

    unsafe extern "system" fn query_interface(
        this: *mut c_void,
        iid: *const GUID,
        result: *mut *mut c_void,
    ) -> HRESULT {
        if result.is_null() {
            return E_POINTER;
        }
        *result = ptr::null_mut();
        if iid.is_null() {
            return E_POINTER;
        }
        let owner = identity::pin::<Self>(this);
        let hr = match crate::diagnostics::catch_ffi_unwind(|| {
            let iid = &*iid;
            if *iid == IUnknown::IID || *iid == IInspectable::IID {
                *result = this;
                identity::add_ref::<Self>(this);
                return S_OK;
            }
            if *iid == windows_core::imp::IAgileObject::IID {
                if owner.agile {
                    *result = this;
                    identity::add_ref::<Self>(this);
                    return S_OK;
                }
                return E_NOINTERFACE;
            }
            if *iid == windows_core::imp::IMarshal::IID {
                if owner.agile {
                    identity::add_ref::<Self>(this);
                    return windows_core::imp::marshaler(IUnknown::from_raw(this), result);
                }
                return E_NOINTERFACE;
            }
            if *iid == IWeakReferenceSource::IID {
                *result = ptr::from_ref(owner.weak_source.as_ref()).cast_mut().cast();
                identity::add_ref::<Self>(this);
                return S_OK;
            }
            let Some(inner) = (match owner.inner() {
                Ok(inner) => inner,
                Err(hr) => return hr,
            }) else {
                return E_NOINTERFACE;
            };
            query_forwarded_inner(&inner, this, iid, result)
        }) {
            Some(hr) => hr,
            None => {
                *result = ptr::null_mut();
                E_FAIL
            }
        };
        drop(owner);
        hr
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        crate::diagnostics::catch_ffi_unwind(|| identity::add_ref::<Self>(this)).unwrap_or(0)
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        identity::release::<Self>(this)
    }

    unsafe extern "system" fn get_iids(
        this: *mut c_void,
        count: *mut u32,
        result: *mut *mut GUID,
    ) -> HRESULT {
        let owner = identity::pin::<Self>(this);
        let hr = crate::diagnostics::catch_ffi_unwind(|| {
            let inner = match owner.inner() {
                Ok(inner) => inner,
                Err(hr) => return hr,
            };
            combine_iids(inner, &[], count, result)
        })
        .unwrap_or(E_FAIL);
        drop(owner);
        hr
    }

    unsafe extern "system" fn get_runtime_class_name(
        this: *mut c_void,
        result: *mut *mut c_void,
    ) -> HRESULT {
        let owner = identity::pin::<Self>(this);
        let hr = crate::diagnostics::catch_ffi_unwind(|| {
            let inner = match owner.inner() {
                Ok(inner) => inner,
                Err(hr) => return hr,
            };
            inner_runtime_class_name(inner, result)
        })
        .unwrap_or(E_FAIL);
        drop(owner);
        hr
    }

    unsafe extern "system" fn get_trust_level(this: *mut c_void, result: *mut i32) -> HRESULT {
        let owner = identity::pin::<Self>(this);
        let hr = crate::diagnostics::catch_ffi_unwind(|| {
            let inner = match owner.inner() {
                Ok(inner) => inner,
                Err(hr) => return hr,
            };
            inner_trust_level(inner, result)
        })
        .unwrap_or(E_FAIL);
        drop(owner);
        hr
    }
}

fn is_non_base_identity_iid(iid: &GUID) -> bool {
    *iid == GUID::zeroed()
        || *iid == IUnknown::IID
        || *iid == IInspectable::IID
        || *iid == IWeakReferenceSource::IID
        || *iid == windows_core::imp::IAgileObject::IID
        || *iid == windows_core::imp::IMarshal::IID
}

/// Query the base-class implementation of `iid` for a composed WinRT object.
///
/// When `object` is aggregated by a dynwinrt outer (`DynamicOuter` or
/// `GenericOuter`), this queries the non-delegating `inner` directly, bypassing
/// any local override vtables on the outer so subclasses can call base virtual
/// methods (`super().method(...)`) without recursing back into overrides.
/// Identity and marshaling IIDs (`IUnknown`, `IInspectable`, `IWeakReferenceSource`,
/// `IAgileObject`, `IMarshal`) are rejected and every returned base interface is
/// validated to delegate `IUnknown` back to `outer` so the non-delegating inner
/// identity can never escape. When `object` is not aggregated by a dynwinrt
/// outer, this falls back to ordinary `QueryInterface(iid)` on `object`.
pub fn query_base_interface(object: &IUnknown, iid: &GUID) -> windows_core::Result<IUnknown> {
    if is_non_base_identity_iid(iid) {
        return Err(invalid_argument(
            "query_base_interface does not permit identity or marshaling IIDs",
        ));
    }
    let mut controlling = ptr::null_mut();
    unsafe { object.query(&IUnknown::IID, &mut controlling) }.ok()?;
    if controlling.is_null() {
        return Err(windows_core::Error::from_hresult(E_NOINTERFACE));
    }
    let controlling = unsafe { IUnknown::from_raw(controlling) };
    let vtable = unsafe { *(controlling.as_raw() as *const *const IInspectableVtbl) };
    if ptr::eq(vtable, &DYNAMIC_OUTER_VTABLE) {
        let Some(inner) = unsafe { DynamicOuter::from_ptr(controlling.as_raw()).inner() }
            .map_err(windows_core::Error::from_hresult)?
        else {
            return Err(windows_core::Error::from_hresult(E_NOINTERFACE));
        };
        unsafe { query_delegating_inner_interface(&inner, controlling.as_raw(), iid) }
            .map_err(windows_core::Error::from_hresult)
    } else if ptr::eq(vtable, &GENERIC_OUTER_VTABLE) {
        let Some(inner) = unsafe { GenericOuter::from_ptr(controlling.as_raw()).inner() }
            .map_err(windows_core::Error::from_hresult)?
        else {
            return Err(windows_core::Error::from_hresult(E_NOINTERFACE));
        };
        unsafe { query_delegating_inner_interface(&inner, controlling.as_raw(), iid) }
            .map_err(windows_core::Error::from_hresult)
    } else {
        unsafe { query_inner_interface(object, iid) }.map_err(windows_core::Error::from_hresult)
    }
}

fn validate_nondelegating_inner(inner: &IUnknown, outer: &IUnknown) -> windows_core::Result<()> {
    let mut inner_identity = ptr::null_mut();
    unsafe { inner.query(&IUnknown::IID, &mut inner_identity) }.ok()?;
    if inner_identity.is_null() {
        return Err(windows_core::Error::from_hresult(E_NOINTERFACE));
    }
    let delegates_to_outer = inner_identity == outer.as_raw();
    unsafe { drop(IUnknown::from_raw(inner_identity)) };
    if delegates_to_outer {
        Err(windows_core::Error::from_hresult(E_NOINTERFACE))
    } else {
        Ok(())
    }
}

/// Invoke a WinRT composable factory with a non-null outer and retain its inner.
///
/// `args` contains only public constructor arguments. `outer_index` identifies
/// where the ABI-only outer belongs. Factory outputs are ordered exactly as
/// `MethodHandle::invoke` returns them (out parameters, then return value).
pub fn compose_winrt(
    factory: &IUnknown,
    method: &MethodHandle,
    args: &[WinRTValue],
    outer_index: usize,
    inner_output_index: usize,
    instance_output_index: usize,
    agile: bool,
) -> crate::Result<WinRTValue> {
    compose_winrt_with_outer(
        GenericOuter::create(agile),
        factory,
        method,
        args,
        outer_index,
        inner_output_index,
        instance_output_index,
    )
}

/// Backward-compatible wrapper over [`compose_winrt_with_override_plans`] for
/// legacy [`LocalOverrideInterface`] callers.
#[allow(clippy::too_many_arguments)]
pub fn compose_winrt_with_overrides(
    factory: &IUnknown,
    method: &MethodHandle,
    args: &[WinRTValue],
    outer_index: usize,
    inner_output_index: usize,
    instance_output_index: usize,
    agile: bool,
    overrides: Vec<LocalOverrideInterface>,
) -> crate::Result<WinRTValue> {
    if overrides.is_empty() {
        return compose_winrt(
            factory,
            method,
            args,
            outer_index,
            inner_output_index,
            instance_output_index,
            agile,
        );
    }
    let table = MetadataTable::new();
    let size_t = table.struct_type(
        "Windows.Foundation.Size",
        &[table.f32_type(), table.f32_type()],
    );
    let mut specs = Vec::with_capacity(overrides.len());
    let mut callback_tables: Vec<HashMap<usize, LocalOverrideCallback>> =
        Vec::with_capacity(overrides.len());
    for spec in overrides {
        let mut methods = Vec::with_capacity(spec.methods.len());
        for (index, abi) in spec.methods.iter().enumerate() {
            let signature = match abi {
                LocalOverrideAbi::Void0 => MethodSignature::new(&table),
                LocalOverrideAbi::SizeF32ToSizeF32 => MethodSignature::new(&table)
                    .add_in(size_t.clone())
                    .add_out(size_t.clone()),
                LocalOverrideAbi::HStringBoolToBool => MethodSignature::new(&table)
                    .add_in(table.hstring())
                    .add_in(table.bool_type())
                    .add_out(table.bool_type()),
            };
            methods.push(WinRtMethodDefinition {
                name: format!("Slot{}", index + 6),
                vtable_index: index + 6,
                signature,
            });
        }
        let mut overridden_slots: Vec<usize> = spec.callbacks.keys().map(|idx| idx + 6).collect();
        overridden_slots.sort_unstable();
        specs.push(ComposedOverrideInterface {
            definition: WinRtInterfaceDefinition {
                name: format!("LegacyOverride_{:?}", spec.iid),
                interface_type: table.interface(spec.iid),
                required_iids: Vec::new(),
                methods,
            },
            overridden_slots,
        });
        callback_tables.push(spec.callbacks);
    }
    let plan = ComposedOverridePlan::new(specs)?;
    let size_t_cb = size_t;
    let callback: OverrideStatusCallback = Arc::new(move |iface_idx, slot, inputs| {
        let method_idx = slot
            .checked_sub(6)
            .ok_or_else(|| windows_core::Error::from_hresult(E_INVALIDARG))?;
        let cb = callback_tables
            .get(iface_idx)
            .and_then(|table| table.get(&method_idx))
            .ok_or_else(|| windows_core::Error::from_hresult(E_INVALIDARG))?;
        match cb {
            LocalOverrideCallback::Void(func) => {
                let hr = func();
                hr.ok()?;
                Ok((hr, Vec::new()))
            }
            LocalOverrideCallback::Size(func) => {
                let s = inputs
                    .first()
                    .and_then(WinRTValue::as_struct)
                    .ok_or_else(|| windows_core::Error::from_hresult(E_INVALIDARG))?;
                let mut out_w = 0.0f32;
                let mut out_h = 0.0f32;
                let hr = func(
                    s.get_field::<f32>(0),
                    s.get_field::<f32>(1),
                    &mut out_w,
                    &mut out_h,
                );
                hr.ok()?;
                let mut out = size_t_cb.default_value();
                out.set_field(0, out_w);
                out.set_field(1, out_h);
                Ok((hr, vec![WinRTValue::Struct(out)]))
            }
        }
    });
    let (outer, _controller) = DynamicOuter::create_with_dispatcher(
        agile,
        plan,
        OverrideDispatcher::WithStatus(callback),
    )?;
    compose_winrt_with_outer(
        outer,
        factory,
        method,
        args,
        outer_index,
        inner_output_index,
        instance_output_index,
    )
}

/// Compose using metadata-described local override interfaces and a unified callback.
#[allow(clippy::too_many_arguments)]
pub fn compose_winrt_with_override_plans(
    factory: &IUnknown,
    method: &MethodHandle,
    args: &[WinRTValue],
    outer_index: usize,
    inner_output_index: usize,
    instance_output_index: usize,
    agile: bool,
    plan: ComposedOverridePlan,
    callback: WinRtOverrideCallback,
) -> crate::Result<WinRTValue> {
    if plan.is_empty() {
        return compose_winrt(
            factory,
            method,
            args,
            outer_index,
            inner_output_index,
            instance_output_index,
            agile,
        );
    }
    let (outer, _controller) = DynamicOuter::create(agile, plan, callback)?;
    compose_winrt_with_outer(
        outer,
        factory,
        method,
        args,
        outer_index,
        inner_output_index,
        instance_output_index,
    )
}

/// Compose using metadata-described local override interfaces, returning both the
/// composed public WinRT instance and a non-owning controller for lifecycle/GC integration.
#[allow(clippy::too_many_arguments)]
pub fn compose_winrt_with_override_plans_and_controller(
    factory: &IUnknown,
    method: &MethodHandle,
    args: &[WinRTValue],
    outer_index: usize,
    inner_output_index: usize,
    instance_output_index: usize,
    agile: bool,
    plan: ComposedOverridePlan,
    callback: WinRtOverrideCallback,
) -> crate::Result<(WinRTValue, ComposedOuterController)> {
    let (outer, controller) = DynamicOuter::create(agile, plan, callback)?;
    let value = compose_winrt_with_outer(
        outer,
        factory,
        method,
        args,
        outer_index,
        inner_output_index,
        instance_output_index,
    )?;
    Ok((value, controller))
}

fn compose_winrt_with_outer(
    outer: IUnknown,
    factory: &IUnknown,
    method: &MethodHandle,
    args: &[WinRTValue],
    outer_index: usize,
    inner_output_index: usize,
    instance_output_index: usize,
) -> crate::Result<WinRTValue> {
    let mut invoke_args = args.to_vec();
    if outer_index > invoke_args.len() {
        return Err(windows_core::Error::from_hresult(E_UNEXPECTED).into());
    }
    invoke_args.insert(outer_index, WinRTValue::Object(outer.clone()));
    let mut outputs = method.invoke(factory.as_raw(), &invoke_args)?;
    if inner_output_index >= outputs.len()
        || instance_output_index >= outputs.len()
        || inner_output_index == instance_output_index
    {
        return Err(windows_core::Error::from_hresult(E_UNEXPECTED).into());
    }

    let inner = outputs[inner_output_index]
        .as_object()
        .ok_or_else(|| windows_core::Error::from_hresult(E_POINTER))?;
    let instance = outputs[instance_output_index]
        .as_object()
        .ok_or_else(|| windows_core::Error::from_hresult(E_POINTER))?;
    validate_nondelegating_inner(&inner, &outer)?;
    let vtable = unsafe { *(outer.as_raw() as *const *const IInspectableVtbl) };
    if ptr::eq(vtable, &GENERIC_OUTER_VTABLE) {
        unsafe { GenericOuter::from_ptr(outer.as_raw()) }.set_inner(inner)?;
    } else if ptr::eq(vtable, &DYNAMIC_OUTER_VTABLE) {
        unsafe { DynamicOuter::from_ptr(outer.as_raw()) }.set_inner(inner)?;
    } else {
        return Err(windows_core::Error::from_hresult(E_UNEXPECTED).into());
    }

    let mut controlling = ptr::null_mut();
    unsafe { instance.query(&IUnknown::IID, &mut controlling) }.ok()?;
    if controlling != outer.as_raw() {
        if !controlling.is_null() {
            unsafe { drop(IUnknown::from_raw(controlling)) };
        }
        return Err(windows_core::Error::from_hresult(E_NOINTERFACE).into());
    }
    unsafe { drop(IUnknown::from_raw(controlling)) };

    // Move the requested output out without cloning; all other factory outputs
    // are released normally.
    Ok(outputs.swap_remove(instance_output_index))
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use super::*;

    const IID_FORWARDED: GUID = GUID::from_u128(0x11111111_2222_3333_4444_555555555555);

    #[repr(C)]
    struct TestInner {
        nondelegating_vtable: *const IInspectableVtbl,
        forwarded_vtable: *const IInspectableVtbl,
        ref_count: windows_core::imp::RefCount,
        outer: *mut c_void,
        drops: Arc<AtomicUsize>,
    }

    impl Drop for TestInner {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl TestInner {
        const NONDELEGATING: IInspectableVtbl = IInspectableVtbl {
            base: windows_core::IUnknown_Vtbl {
                QueryInterface: Self::query_nondelegating,
                AddRef: Self::add_ref_nondelegating,
                Release: Self::release_nondelegating,
            },
            get_iids: Self::get_iids,
            get_runtime_class_name: Self::get_runtime_class_name,
            get_trust_level: Self::get_trust_level,
        };
        const FORWARDED: IInspectableVtbl = IInspectableVtbl {
            base: windows_core::IUnknown_Vtbl {
                QueryInterface: Self::query_forwarded,
                AddRef: Self::add_ref_forwarded,
                Release: Self::release_forwarded,
            },
            get_iids: Self::get_iids,
            get_runtime_class_name: Self::get_runtime_class_name,
            get_trust_level: Self::get_trust_level,
        };

        fn create(outer: *mut c_void, drops: Arc<AtomicUsize>) -> IUnknown {
            let inner = Box::new(Self {
                nondelegating_vtable: &Self::NONDELEGATING,
                forwarded_vtable: &Self::FORWARDED,
                ref_count: windows_core::imp::RefCount::new(1),
                outer,
                drops,
            });
            unsafe { IUnknown::from_raw(Box::into_raw(inner).cast()) }
        }

        unsafe fn from_nondelegating(this: *mut c_void) -> &'static Self {
            &*(this as *const Self)
        }

        unsafe fn from_forwarded(this: *mut c_void) -> &'static Self {
            &*((this as *const *const c_void).sub(1) as *const Self)
        }

        unsafe fn forwarded_ptr(&self) -> *mut c_void {
            (self as *const Self as *mut *mut c_void).add(1).cast()
        }

        unsafe extern "system" fn query_nondelegating(
            this: *mut c_void,
            iid: *const GUID,
            result: *mut *mut c_void,
        ) -> HRESULT {
            if iid.is_null() || result.is_null() {
                return E_POINTER;
            }
            *result = std::ptr::null_mut();
            let inner = Self::from_nondelegating(this);
            if *iid == IUnknown::IID || *iid == IInspectable::IID {
                *result = this;
                inner.ref_count.add_ref();
                S_OK
            } else if *iid == IID_FORWARDED {
                *result = inner.forwarded_ptr();
                Self::add_ref_forwarded(*result);
                S_OK
            } else {
                E_NOINTERFACE
            }
        }

        unsafe extern "system" fn add_ref_nondelegating(this: *mut c_void) -> u32 {
            Self::from_nondelegating(this).ref_count.add_ref()
        }

        unsafe extern "system" fn release_nondelegating(this: *mut c_void) -> u32 {
            let inner = Self::from_nondelegating(this);
            let remaining = inner.ref_count.release();
            if remaining == 0 {
                drop(Box::from_raw(this as *mut Self));
            }
            remaining
        }

        unsafe extern "system" fn query_forwarded(
            this: *mut c_void,
            iid: *const GUID,
            result: *mut *mut c_void,
        ) -> HRESULT {
            if iid.is_null() || result.is_null() {
                return E_POINTER;
            }
            *result = std::ptr::null_mut();
            let inner = Self::from_forwarded(this);
            if *iid == IUnknown::IID || *iid == IInspectable::IID {
                *result = inner.outer;
                Self::add_ref_forwarded(this);
                S_OK
            } else if *iid == IID_FORWARDED {
                *result = this;
                Self::add_ref_forwarded(this);
                S_OK
            } else {
                E_NOINTERFACE
            }
        }

        unsafe extern "system" fn add_ref_forwarded(this: *mut c_void) -> u32 {
            let outer = Self::from_forwarded(this).outer;
            let vtable = *(outer as *const *const windows_core::IUnknown_Vtbl);
            ((*vtable).AddRef)(outer)
        }

        unsafe extern "system" fn release_forwarded(this: *mut c_void) -> u32 {
            let outer = Self::from_forwarded(this).outer;
            let vtable = *(outer as *const *const windows_core::IUnknown_Vtbl);
            ((*vtable).Release)(outer)
        }

        unsafe extern "system" fn get_iids(
            _this: *mut c_void,
            count: *mut u32,
            result: *mut *mut GUID,
        ) -> HRESULT {
            if count.is_null() || result.is_null() {
                return E_POINTER;
            }
            let allocated = CoTaskMemAlloc(std::mem::size_of::<GUID>()) as *mut GUID;
            if allocated.is_null() {
                return E_OUTOFMEMORY;
            }
            allocated.write(IID_FORWARDED);
            *count = 1;
            *result = allocated;
            S_OK
        }

        unsafe extern "system" fn get_runtime_class_name(
            _this: *mut c_void,
            result: *mut *mut c_void,
        ) -> HRESULT {
            if result.is_null() {
                return E_POINTER;
            }
            *result = std::ptr::null_mut();
            S_OK
        }

        unsafe extern "system" fn get_trust_level(_this: *mut c_void, result: *mut i32) -> HRESULT {
            if result.is_null() {
                return E_POINTER;
            }
            *result = 0;
            S_OK
        }
    }

    #[test]
    fn forwarded_interfaces_preserve_outer_identity_and_inner_ownership() {
        let drops = Arc::new(AtomicUsize::new(0));
        let outer = GenericOuter::create(false);
        let inner = TestInner::create(outer.as_raw(), drops.clone());
        unsafe { GenericOuter::from_ptr(outer.as_raw()) }
            .set_inner(inner)
            .unwrap();

        let mut forwarded = std::ptr::null_mut();
        unsafe { outer.query(&IID_FORWARDED, &mut forwarded) }
            .ok()
            .unwrap();
        let forwarded = unsafe { IUnknown::from_raw(forwarded) };
        let mut identity = std::ptr::null_mut();
        unsafe { forwarded.query(&IUnknown::IID, &mut identity) }
            .ok()
            .unwrap();
        assert_eq!(identity, outer.as_raw());
        unsafe { drop(IUnknown::from_raw(identity)) };

        drop(forwarded);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(outer);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[repr(C)]
    struct TestStateHost {
        vtable: *const IInspectableVtbl,
        state: CompositionState<Self>,
    }

    unsafe impl Send for TestStateHost {}
    unsafe impl Sync for TestStateHost {}

    impl identity::ComIdentity for TestStateHost {
        unsafe fn query_interface(
            this: *mut c_void,
            iid: *const GUID,
            result: *mut *mut c_void,
        ) -> HRESULT {
            let host = &*(this as *const Self);
            host.state.query_interface(this, iid, result, |iid| {
                (*iid == IID_FORWARDED).then_some(this)
            })
        }
    }

    impl TestStateHost {
        const VTABLE: IInspectableVtbl = IInspectableVtbl {
            base: windows_core::IUnknown_Vtbl {
                QueryInterface: Self::qi,
                AddRef: identity::add_ref::<Self>,
                Release: identity::release::<Self>,
            },
            get_iids: Self::get_iids,
            get_runtime_class_name: Self::get_runtime_class_name,
            get_trust_level: Self::get_trust_level,
        };

        fn create(agile: bool) -> IUnknown {
            let mut host = Arc::new(Self {
                vtable: &Self::VTABLE,
                state: CompositionState::new(agile),
            });
            let owner = Arc::as_ptr(&host).cast_mut();
            let unpublished = Arc::get_mut(&mut host).unwrap();
            unpublished.state.set_owner(owner);
            unsafe { IUnknown::from_raw(Arc::into_raw(host).cast_mut().cast()) }
        }

        unsafe fn from_ptr(this: *mut c_void) -> &'static Self {
            &*(this as *const Self)
        }

        unsafe extern "system" fn qi(
            this: *mut c_void,
            iid: *const GUID,
            result: *mut *mut c_void,
        ) -> HRESULT {
            <Self as identity::ComIdentity>::query_interface(this, iid, result)
        }

        unsafe extern "system" fn get_iids(
            this: *mut c_void,
            count: *mut u32,
            result: *mut *mut GUID,
        ) -> HRESULT {
            Self::from_ptr(this)
                .state
                .get_iids(this, &[IID_FORWARDED], count, result)
        }

        unsafe extern "system" fn get_runtime_class_name(
            this: *mut c_void,
            result: *mut *mut c_void,
        ) -> HRESULT {
            Self::from_ptr(this)
                .state
                .get_runtime_class_name(this, result)
        }

        unsafe extern "system" fn get_trust_level(this: *mut c_void, result: *mut i32) -> HRESULT {
            Self::from_ptr(this).state.get_trust_level(this, result)
        }
    }

    #[test]
    fn local_interfaces_win_before_inner_forwarding() {
        let drops = Arc::new(AtomicUsize::new(0));
        let outer = TestStateHost::create(false);
        unsafe { TestStateHost::from_ptr(outer.as_raw()) }
            .state
            .set_inner(TestInner::create(outer.as_raw(), drops.clone()))
            .unwrap();

        let mut local = std::ptr::null_mut();
        let hr = unsafe { outer.query(&IID_FORWARDED, &mut local) };
        assert!(hr.is_ok());
        assert_eq!(local, outer.as_raw());
        unsafe { drop(IUnknown::from_raw(local)) };
        drop(outer);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn inner_can_only_be_attached_once_and_null_outputs_are_rejected() {
        let drops = Arc::new(AtomicUsize::new(0));
        let outer = GenericOuter::create(false);
        let host = unsafe { GenericOuter::from_ptr(outer.as_raw()) };
        host.set_inner(TestInner::create(outer.as_raw(), drops.clone()))
            .unwrap();
        assert!(
            host.set_inner(TestInner::create(outer.as_raw(), drops.clone()))
                .is_err()
        );

        let vtable = unsafe { *(outer.as_raw() as *const *const IInspectableVtbl) };
        assert_eq!(
            unsafe {
                ((*vtable).base.QueryInterface)(
                    outer.as_raw(),
                    std::ptr::null(),
                    std::ptr::null_mut(),
                )
            },
            E_POINTER
        );
        drop(outer);
        assert_eq!(drops.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn agile_behavior_is_exposed_only_when_declared() {
        let apartment_bound = GenericOuter::create(false);
        let mut result = std::ptr::null_mut();
        assert_eq!(
            unsafe { apartment_bound.query(&windows_core::imp::IAgileObject::IID, &mut result,) },
            E_NOINTERFACE
        );
        assert!(result.is_null());

        let agile = GenericOuter::create(true);
        unsafe {
            agile
                .query(&windows_core::imp::IAgileObject::IID, &mut result)
                .ok()
                .unwrap();
        }
        assert_eq!(result, agile.as_raw());
        unsafe { drop(IUnknown::from_raw(result)) };

        let mut marshal = std::ptr::null_mut();
        unsafe {
            agile
                .query(&windows_core::imp::IMarshal::IID, &mut marshal)
                .ok()
                .unwrap();
        }
        assert!(!marshal.is_null());
        unsafe { drop(IUnknown::from_raw(marshal)) };
    }

    #[test]
    fn delegating_inner_is_rejected_before_attachment() {
        let outer = GenericOuter::create(false);
        assert!(validate_nondelegating_inner(&outer, &outer).is_err());

        let drops = Arc::new(AtomicUsize::new(0));
        let inner = TestInner::create(outer.as_raw(), drops);
        assert!(validate_nondelegating_inner(&inner, &outer).is_ok());
    }

    fn panel_override_definition(table: &Arc<crate::MetadataTable>) -> WinRtInterfaceDefinition {
        use crate::composition_test_fixture::IID_PANEL_OVERRIDES;
        let size_t = table.struct_type(
            "Windows.Foundation.Size",
            &[table.f32_type(), table.f32_type()],
        );
        let i32_arr = table.array(&table.i32_type());
        WinRtInterfaceDefinition {
            name: "Tests.IPanelOverrides".into(),
            interface_type: table.interface(IID_PANEL_OVERRIDES),
            required_iids: vec![],
            methods: vec![
                crate::WinRtMethodDefinition {
                    name: "MeasureOverride".into(),
                    vtable_index: 6,
                    signature: crate::MethodSignature::new(table)
                        .add_in(size_t.clone())
                        .add_out(size_t.clone()),
                },
                crate::WinRtMethodDefinition {
                    name: "ArrangeOverride".into(),
                    vtable_index: 7,
                    signature: crate::MethodSignature::new(table)
                        .add_in(size_t.clone())
                        .add_out(size_t),
                },
                crate::WinRtMethodDefinition {
                    name: "OnApplyTemplate".into(),
                    vtable_index: 8,
                    signature: crate::MethodSignature::new(table),
                },
                crate::WinRtMethodDefinition {
                    name: "GoToElementStateCore".into(),
                    vtable_index: 9,
                    signature: crate::MethodSignature::new(table)
                        .add_in(table.hstring())
                        .add_in(table.bool_type())
                        .add_out(table.bool_type()),
                },
                crate::WinRtMethodDefinition {
                    name: "Reserved10".into(),
                    vtable_index: 10,
                    signature: crate::MethodSignature::new(table).add_out(table.i32_type()),
                },
                crate::WinRtMethodDefinition {
                    name: "Reserved11".into(),
                    vtable_index: 11,
                    signature: crate::MethodSignature::new(table).add_out(table.i32_type()),
                },
                crate::WinRtMethodDefinition {
                    name: "Reserved12".into(),
                    vtable_index: 12,
                    signature: crate::MethodSignature::new(table).add_out(table.i32_type()),
                },
                crate::WinRtMethodDefinition {
                    name: "Reserved13".into(),
                    vtable_index: 13,
                    signature: crate::MethodSignature::new(table).add_out(table.i32_type()),
                },
                crate::WinRtMethodDefinition {
                    name: "Reserved14".into(),
                    vtable_index: 14,
                    signature: crate::MethodSignature::new(table).add_out(table.i32_type()),
                },
                crate::WinRtMethodDefinition {
                    name: "FormatAtSlot15".into(),
                    vtable_index: 15,
                    signature: crate::MethodSignature::new(table)
                        .add_in(table.i32_type())
                        .add_in(table.hstring())
                        .add_out(table.hstring()),
                },
                crate::WinRtMethodDefinition {
                    name: "TransformArray".into(),
                    vtable_index: 16,
                    signature: crate::MethodSignature::new(table)
                        .add_in(i32_arr.clone())
                        .add_out(i32_arr),
                },
                crate::WinRtMethodDefinition {
                    name: "EchoObject".into(),
                    vtable_index: 17,
                    signature: crate::MethodSignature::new(table)
                        .add_in(table.object())
                        .add_out(table.object()),
                },
            ],
        }
    }

    fn register_panel_interfaces(
        table: &Arc<crate::MetadataTable>,
    ) -> (crate::TypeHandle, crate::TypeHandle, crate::TypeHandle) {
        use crate::composition_test_fixture::{
            IID_COMPOSABLE_PANEL, IID_PANEL_FACTORY, IID_PANEL_OVERRIDES,
        };
        let size_t = table.struct_type(
            "Windows.Foundation.Size",
            &[table.f32_type(), table.f32_type()],
        );
        let i32_arr = table.array(&table.i32_type());
        let factory = table
            .register_interface("Tests.IPanelFactory", IID_PANEL_FACTORY)
            .add_method(
                "CreateInstance",
                crate::MethodSignature::new(table)
                    .add_in(table.object())
                    .add_out(table.object())
                    .add_out(table.object()),
            )
            .add_method(
                "CreateInstanceWithTag",
                crate::MethodSignature::new(table)
                    .add_in(table.hstring())
                    .add_in(table.object())
                    .add_out(table.object())
                    .add_out(table.object()),
            );
        let panel = table
            .register_interface("Tests.IComposablePanel", IID_COMPOSABLE_PANEL)
            .add_method(
                "get_Tag",
                crate::MethodSignature::new(table).add_out(table.hstring()),
            )
            .add_method(
                "TriggerMeasure",
                crate::MethodSignature::new(table)
                    .add_in(size_t.clone())
                    .add_out(size_t.clone()),
            )
            .add_method(
                "TriggerArrange",
                crate::MethodSignature::new(table)
                    .add_in(size_t.clone())
                    .add_out(size_t.clone()),
            )
            .add_method("TriggerApplyTemplate", crate::MethodSignature::new(table))
            .add_method(
                "TriggerGoToState",
                crate::MethodSignature::new(table)
                    .add_in(table.hstring())
                    .add_in(table.bool_type())
                    .add_out(table.bool_type()),
            )
            .add_method(
                "TriggerSlot15",
                crate::MethodSignature::new(table)
                    .add_in(table.i32_type())
                    .add_in(table.hstring())
                    .add_out(table.hstring()),
            )
            .add_method(
                "TriggerTransformArray",
                crate::MethodSignature::new(table)
                    .add_in(i32_arr.clone())
                    .add_out(i32_arr.clone()),
            )
            .add_method(
                "TriggerEchoObject",
                crate::MethodSignature::new(table)
                    .add_in(table.object())
                    .add_out(table.object()),
            );
        let overrides = table
            .register_interface("Tests.IPanelOverrides", IID_PANEL_OVERRIDES)
            .add_method(
                "MeasureOverride",
                crate::MethodSignature::new(table)
                    .add_in(size_t.clone())
                    .add_out(size_t.clone()),
            )
            .add_method(
                "ArrangeOverride",
                crate::MethodSignature::new(table)
                    .add_in(size_t.clone())
                    .add_out(size_t),
            )
            .add_method("OnApplyTemplate", crate::MethodSignature::new(table))
            .add_method(
                "GoToElementStateCore",
                crate::MethodSignature::new(table)
                    .add_in(table.hstring())
                    .add_in(table.bool_type())
                    .add_out(table.bool_type()),
            )
            .add_method(
                "Reserved10",
                crate::MethodSignature::new(table).add_out(table.i32_type()),
            )
            .add_method(
                "Reserved11",
                crate::MethodSignature::new(table).add_out(table.i32_type()),
            )
            .add_method(
                "Reserved12",
                crate::MethodSignature::new(table).add_out(table.i32_type()),
            )
            .add_method(
                "Reserved13",
                crate::MethodSignature::new(table).add_out(table.i32_type()),
            )
            .add_method(
                "Reserved14",
                crate::MethodSignature::new(table).add_out(table.i32_type()),
            )
            .add_method(
                "FormatAtSlot15",
                crate::MethodSignature::new(table)
                    .add_in(table.i32_type())
                    .add_in(table.hstring())
                    .add_out(table.hstring()),
            )
            .add_method(
                "TransformArray",
                crate::MethodSignature::new(table)
                    .add_in(i32_arr.clone())
                    .add_out(i32_arr),
            )
            .add_method(
                "EchoObject",
                crate::MethodSignature::new(table)
                    .add_in(table.object())
                    .add_out(table.object()),
            );
        (factory, panel, overrides)
    }

    fn make_size(table: &Arc<crate::MetadataTable>, w: f32, h: f32) -> WinRTValue {
        let size_t = table.struct_type(
            "Windows.Foundation.Size",
            &[table.f32_type(), table.f32_type()],
        );
        let mut s = size_t.default_value();
        s.set_field(0, w);
        s.set_field(1, h);
        WinRTValue::Struct(s)
    }

    #[test]
    fn dynamic_local_qi_dispatch_identity_and_callback_lifetime() {
        let table = crate::MetadataTable::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let retained = calls.clone();
        let callback: WinRtOverrideCallback = Arc::new(move |iface_idx, slot, args| {
            assert_eq!(iface_idx, 0);
            assert_eq!(slot, 6);
            assert!(args.is_empty());
            retained.fetch_add(1, Ordering::SeqCst);
            Ok(vec![])
        });
        let callback_lifetime = callback.clone();
        let plan = ComposedOverridePlan::new(vec![ComposedOverrideInterface {
            definition: WinRtInterfaceDefinition {
                name: "Tests.IFooOverrides".into(),
                interface_type: table.interface(IID_FORWARDED),
                required_iids: vec![],
                methods: vec![crate::WinRtMethodDefinition {
                    name: "OnNotify".into(),
                    vtable_index: 6,
                    signature: crate::MethodSignature::new(&table),
                }],
            },
            overridden_slots: vec![6],
        }])
        .unwrap();
        let (outer, controller) = DynamicOuter::create(false, plan, callback).unwrap();

        let mut local = std::ptr::null_mut();
        unsafe { outer.query(&IID_FORWARDED, &mut local) }
            .ok()
            .unwrap();
        assert_ne!(local, outer.as_raw());
        let local_vtable = unsafe { *(local as *const *const *const c_void) };
        let invoke: unsafe extern "system" fn(*mut c_void) -> HRESULT =
            unsafe { std::mem::transmute(*local_vtable.add(6)) };
        assert_eq!(unsafe { invoke(local) }, S_OK);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let mut identity = std::ptr::null_mut();
        let local_unknown = unsafe { IUnknown::from_raw(local) };
        unsafe { local_unknown.query(&IUnknown::IID, &mut identity) }
            .ok()
            .unwrap();
        assert_eq!(identity, outer.as_raw());
        unsafe { drop(IUnknown::from_raw(identity)) };
        assert!(controller.is_alive());
        assert!(!controller.has_only_refs(1)); // outer + local_unknown = 2
        drop(local_unknown);
        assert!(controller.has_only_refs(1));
        drop(outer);
        assert!(!controller.is_alive());
        assert_eq!(Arc::strong_count(&callback_lifetime), 1);
    }

    #[test]
    fn dynamic_local_callback_panics_fail_closed() {
        let table = crate::MetadataTable::new();
        let callback: WinRtOverrideCallback = Arc::new(|_, _, _| panic!("callback panic"));
        let plan = ComposedOverridePlan::new(vec![ComposedOverrideInterface {
            definition: WinRtInterfaceDefinition {
                name: "Tests.IPanicOverrides".into(),
                interface_type: table.interface(IID_FORWARDED),
                required_iids: vec![],
                methods: vec![crate::WinRtMethodDefinition {
                    name: "OnPanic".into(),
                    vtable_index: 6,
                    signature: crate::MethodSignature::new(&table),
                }],
            },
            overridden_slots: vec![6],
        }])
        .unwrap();
        let (outer, controller) = DynamicOuter::create(false, plan, callback).unwrap();
        let mut local = std::ptr::null_mut();
        unsafe { outer.query(&IID_FORWARDED, &mut local) }
            .ok()
            .unwrap();
        let vtable = unsafe { *(local as *const *const *const c_void) };
        let invoke: unsafe extern "system" fn(*mut c_void) -> HRESULT =
            unsafe { std::mem::transmute(*vtable.add(6)) };
        assert_eq!(unsafe { invoke(local) }, E_FAIL);
        assert!(
            controller
                .take_error()
                .unwrap_or_default()
                .contains("Rust panic")
        );
        unsafe { drop(IUnknown::from_raw(local)) };
    }

    #[test]
    fn dynamic_outer_supports_over_8_slots_arbitrary_signatures_forwarding_and_super() {
        use crate::composition_test_fixture::{
            ComposableFixtureMetrics, IID_PANEL_OVERRIDES, create_mock_panel_factory,
        };

        let table = crate::MetadataTable::new();
        let (factory_type, panel_type, overrides_type) = register_panel_interfaces(&table);
        let metrics = ComposableFixtureMetrics::new();
        let factory = create_mock_panel_factory(true, metrics.clone());

        // Protected factory rejects null outer when called directly.
        let direct_err = factory_type
            .method(6)
            .unwrap()
            .invoke(factory.as_raw(), &[WinRTValue::Null]);
        assert!(direct_err.is_err());

        // Override MeasureOverride (6), GoToElementStateCore (9), FormatAtSlot15 (15),
        // TransformArray (16), EchoObject (17). Leave ArrangeOverride (7), OnApplyTemplate (8),
        // and Reserved10..14 (10..=14) un-overridden to test both static & libffi forwarding.
        let plan = ComposedOverridePlan::new(vec![ComposedOverrideInterface {
            definition: panel_override_definition(&table),
            overridden_slots: vec![6, 9, 15, 16, 17],
        }])
        .unwrap();

        struct SendUnknown(IUnknown);
        unsafe impl Send for SendUnknown {}

        let table_cb = table.clone();
        let panel_holder: Arc<Mutex<Option<SendUnknown>>> = Arc::new(Mutex::new(None));
        let panel_holder_cb = panel_holder.clone();
        let overrides_type_cb = overrides_type.clone();
        let callback: WinRtOverrideCallback = Arc::new(move |iface_idx, slot, args| {
            assert_eq!(iface_idx, 0);
            match slot {
                6 => {
                    // Call super().MeasureOverride via query_base_interface!
                    let panel_obj = panel_holder_cb.lock().unwrap().as_ref().unwrap().0.clone();
                    let base = query_base_interface(&panel_obj, &IID_PANEL_OVERRIDES)?;
                    let base_res = overrides_type_cb
                        .method(6)
                        .unwrap()
                        .invoke(base.as_raw(), args)
                        .map_err(|e| windows_core::Error::new(E_FAIL, format!("{e:?}")))?;
                    let base_s = base_res[0].as_struct().unwrap();
                    let w = base_s.get_field::<f32>(0) + 10.0;
                    let h = base_s.get_field::<f32>(1) + 20.0;
                    Ok(vec![make_size(&table_cb, w, h)])
                }
                9 => {
                    let name = args[0].as_hstring().unwrap();
                    let WinRTValue::Bool(flag) = args[1] else {
                        panic!("expected bool");
                    };
                    Ok(vec![WinRTValue::Bool(name == "Pressed" && flag)])
                }
                15 => {
                    let code = args[0].as_i32().unwrap();
                    let text = args[1].as_hstring().unwrap();
                    Ok(vec![WinRTValue::HString(
                        format!("override:{code}:{text}").into(),
                    )])
                }
                16 => {
                    let arr = args[0].as_array().unwrap();
                    let mut out = Vec::new();
                    for i in 0..arr.len() {
                        out.push(WinRTValue::I32(arr.get(i).as_i32().unwrap() + 100));
                    }
                    Ok(vec![WinRTValue::Array(
                        crate::ArrayData::from_owned_values(table_cb.i32_type(), out),
                    )])
                }
                17 => Ok(vec![args[0].clone()]),
                other => panic!("unexpected overridden slot {other}"),
            }
        });

        let (instance, controller) = compose_winrt_with_override_plans_and_controller(
            &factory,
            &factory_type.method(7).unwrap(), // CreateInstanceWithTag(tag, outer, out inner) -> panel
            &[WinRTValue::HString("custom-tag".into())],
            1,
            0,
            1,
            true,
            plan,
            callback,
        )
        .unwrap();
        let panel_obj = instance.as_object().unwrap();
        *panel_holder.lock().unwrap() = Some(SendUnknown(panel_obj.clone()));

        // Public method: get_Tag
        let tag = panel_type
            .method(6)
            .unwrap()
            .invoke(panel_obj.as_raw(), &[])
            .unwrap();
        assert_eq!(tag[0].as_hstring().unwrap(), "custom-tag");

        // Overridden MeasureOverride calling super() -> base (80*0.5, 40*0.5) + (10, 20) = (50, 40)
        let measured = panel_type
            .method(7)
            .unwrap()
            .invoke(panel_obj.as_raw(), &[make_size(&table, 80.0, 40.0)])
            .unwrap();
        let ms = measured[0].as_struct().unwrap();
        assert_eq!(
            (ms.get_field::<f32>(0), ms.get_field::<f32>(1)),
            (50.0, 40.0)
        );
        assert_eq!(metrics.base_measure_calls.load(Ordering::SeqCst), 1);

        // Un-overridden ArrangeOverride (slot 7, struct ABI) forwards via libffi forward_com_call!
        let arranged = panel_type
            .method(8)
            .unwrap()
            .invoke(panel_obj.as_raw(), &[make_size(&table, 10.0, 20.0)])
            .unwrap();
        let as_s = arranged[0].as_struct().unwrap();
        assert_eq!(
            (as_s.get_field::<f32>(0), as_s.get_field::<f32>(1)),
            (11.0, 22.0)
        );
        assert_eq!(metrics.base_arrange_calls.load(Ordering::SeqCst), 1);

        // Un-overridden OnApplyTemplate (slot 8, void0 static fast-path forward)
        panel_type
            .method(9)
            .unwrap()
            .invoke(panel_obj.as_raw(), &[])
            .unwrap();
        assert_eq!(metrics.base_apply_template_calls.load(Ordering::SeqCst), 1);

        // Overridden GoToElementStateCore (slot 9: HSTRING + bool -> bool)
        let go_true = panel_type
            .method(10)
            .unwrap()
            .invoke(
                panel_obj.as_raw(),
                &[
                    WinRTValue::HString("Pressed".into()),
                    WinRTValue::Bool(true),
                ],
            )
            .unwrap();
        assert!(matches!(go_true[0], WinRTValue::Bool(true)));
        let go_false = panel_type
            .method(10)
            .unwrap()
            .invoke(
                panel_obj.as_raw(),
                &[WinRTValue::HString("Normal".into()), WinRTValue::Bool(true)],
            )
            .unwrap();
        assert!(matches!(go_false[0], WinRTValue::Bool(false)));

        // Un-overridden Reserved10..14 (slots 10..=14, static 1-ptr forward)
        let mut overrides_raw = ptr::null_mut();
        unsafe { panel_obj.query(&IID_PANEL_OVERRIDES, &mut overrides_raw) }
            .ok()
            .unwrap();
        let overrides_iface = unsafe { IUnknown::from_raw(overrides_raw) };
        for slot in 10..=14 {
            let res = overrides_type
                .method(slot)
                .unwrap()
                .invoke(overrides_iface.as_raw(), &[])
                .unwrap();
            assert_eq!(res[0].as_i32().unwrap(), slot as i32);
        }
        drop(overrides_iface);

        // Overridden slot 15 (>8 slots!)
        let formatted = panel_type
            .method(11)
            .unwrap()
            .invoke(
                panel_obj.as_raw(),
                &[WinRTValue::I32(7), WinRTValue::HString("hi".into())],
            )
            .unwrap();
        assert_eq!(formatted[0].as_hstring().unwrap(), "override:7:hi");

        // Overridden slot 16 (i32[] -> i32[])
        let arr_in = WinRTValue::Array(crate::ArrayData::from_owned_values(
            table.i32_type(),
            vec![WinRTValue::I32(1), WinRTValue::I32(2), WinRTValue::I32(3)],
        ));
        let arr_out = panel_type
            .method(12)
            .unwrap()
            .invoke(panel_obj.as_raw(), &[arr_in])
            .unwrap();
        let out_arr = arr_out[0].as_array().unwrap();
        assert_eq!(out_arr.len(), 3);
        assert_eq!(out_arr.get(0).as_i32().unwrap(), 101);
        assert_eq!(out_arr.get(1).as_i32().unwrap(), 102);
        assert_eq!(out_arr.get(2).as_i32().unwrap(), 103);

        // Overridden slot 17 (IInspectable -> IInspectable)
        let echoed = panel_type
            .method(13)
            .unwrap()
            .invoke(panel_obj.as_raw(), &[WinRTValue::Object(factory.clone())])
            .unwrap();
        assert_eq!(echoed[0].as_object().unwrap().as_raw(), factory.as_raw());

        // Foreign-thread call to overridden slot returns RPC_E_WRONG_THREAD,
        // while agile un-overridden forwarded slot succeeds!
        let send_panel = SendUnknown(panel_obj.clone());
        let panel_type_bg = panel_type.clone();
        let table_bg = table.clone();
        std::thread::spawn(move || {
            let p = send_panel;
            let err = panel_type_bg
                .method(7)
                .unwrap()
                .invoke(p.0.as_raw(), &[make_size(&table_bg, 2.0, 2.0)])
                .unwrap_err();
            assert!(matches!(err, crate::Error::WindowsError(e) if e.code() == RPC_E_WRONG_THREAD));
            let ok = panel_type_bg
                .method(8)
                .unwrap()
                .invoke(p.0.as_raw(), &[make_size(&table_bg, 5.0, 6.0)])
                .unwrap();
            let s = ok[0].as_struct().unwrap();
            assert_eq!((s.get_field::<f32>(0), s.get_field::<f32>(1)), (6.0, 8.0));
        })
        .join()
        .unwrap();

        // Explicit disconnect returns RO_E_CLOSED on subsequent override calls.
        controller.disconnect().unwrap();
        assert!(controller.is_closed());
        let closed = panel_type
            .method(7)
            .unwrap()
            .invoke(panel_obj.as_raw(), &[make_size(&table, 2.0, 2.0)])
            .unwrap_err();
        assert!(matches!(closed, crate::Error::WindowsError(e) if e.code() == RO_E_CLOSED));

        // Clean teardown: release panel_holder + panel_obj + instance -> inner drops once.
        *panel_holder.lock().unwrap() = None;
        drop(panel_obj);
        drop(instance);
        assert!(!controller.is_alive());
        assert_eq!(metrics.inner_drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn dynamic_outer_self_release_during_override_callback_does_not_uaf() {
        use crate::composition_test_fixture::{
            AbiSize, ComposableFixtureMetrics, IID_PANEL_OVERRIDES, create_mock_panel_factory,
        };

        let table = crate::MetadataTable::new();
        let (factory_type, _panel_type, _overrides_type) = register_panel_interfaces(&table);
        let metrics = ComposableFixtureMetrics::new();
        let factory = create_mock_panel_factory(true, metrics.clone());

        let plan = ComposedOverridePlan::new(vec![ComposedOverrideInterface {
            definition: panel_override_definition(&table),
            overridden_slots: vec![6],
        }])
        .unwrap();

        #[allow(dead_code)]
        struct SendUnknown(IUnknown);
        unsafe impl Send for SendUnknown {}

        // Store the SOLE COM reference to the composed object inside a shared slot
        // that the callback itself drops mid-execution!
        let sole_owner: Arc<Mutex<Option<SendUnknown>>> = Arc::new(Mutex::new(None));
        let sole_owner_cb = sole_owner.clone();
        let controller_slot: Arc<Mutex<Option<ComposedOuterController>>> =
            Arc::new(Mutex::new(None));
        let controller_cb = controller_slot.clone();
        let table_cb = table.clone();
        let metrics_cb = metrics.clone();

        let callback: WinRtOverrideCallback = Arc::new(move |_iface, slot, _args| {
            assert_eq!(slot, 6);
            // Drop the LAST external COM reference while inside dispatch_override!
            let dropped = sole_owner_cb.lock().unwrap().take();
            assert!(dropped.is_some());
            drop(dropped);
            // DynamicOuter MUST still be alive because dispatch_override pinned it!
            let ctrl = controller_cb.lock().unwrap().clone().unwrap();
            assert!(
                ctrl.is_alive(),
                "DynamicOuter was freed mid-callback (UAF!)"
            );
            assert_eq!(metrics_cb.inner_drops.load(Ordering::SeqCst), 0);
            Ok(vec![make_size(&table_cb, 42.0, 84.0)])
        });

        let (instance, controller) = compose_winrt_with_override_plans_and_controller(
            &factory,
            &factory_type.method(6).unwrap(),
            &[],
            0,
            0,
            1,
            false,
            plan,
            callback,
        )
        .unwrap();
        *controller_slot.lock().unwrap() = Some(controller.clone());

        // Obtain the local override pointer, then drop `instance` so `sole_owner`
        // holds the ONE AND ONLY COM reference to DynamicOuter!
        let mut local_raw = ptr::null_mut();
        unsafe {
            instance
                .as_object()
                .unwrap()
                .query(&IID_PANEL_OVERRIDES, &mut local_raw)
        }
        .ok()
        .unwrap();
        let local_iface = unsafe { IUnknown::from_raw(local_raw) };
        drop(instance);
        let raw_ptr = local_iface.as_raw();
        let vtable = unsafe { *(raw_ptr as *const *const *const c_void) };
        let invoke: unsafe extern "system" fn(*mut c_void, AbiSize, *mut AbiSize) -> HRESULT =
            unsafe { std::mem::transmute(*vtable.add(6)) };
        *sole_owner.lock().unwrap() = Some(SendUnknown(local_iface));
        assert!(controller.has_only_refs(1));

        let mut out = AbiSize {
            width: 0.0,
            height: 0.0,
        };
        let hr = unsafe {
            invoke(
                raw_ptr,
                AbiSize {
                    width: 10.0,
                    height: 20.0,
                },
                &mut out,
            )
        };
        assert_eq!(hr, S_OK);
        assert_eq!(
            out,
            AbiSize {
                width: 42.0,
                height: 84.0
            }
        );
        // Now that dispatch_override returned and released its pin, DynamicOuter + inner must be freed!
        assert!(!controller.is_alive());
        assert_eq!(metrics.inner_drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn dynamic_outer_self_release_during_forwarded_call_does_not_uaf() {
        use crate::composition_test_fixture::{
            AbiSize, ComposableFixtureMetrics, IID_PANEL_OVERRIDES, create_mock_panel_factory,
        };

        let table = crate::MetadataTable::new();
        let (factory_type, _panel_type, _overrides_type) = register_panel_interfaces(&table);
        let metrics = ComposableFixtureMetrics::new();
        let factory = create_mock_panel_factory(true, metrics.clone());

        // Override only slot 8 so slot 7 (ArrangeOverride, libffi forward) forwards to inner.
        let plan = ComposedOverridePlan::new(vec![ComposedOverrideInterface {
            definition: panel_override_definition(&table),
            overridden_slots: vec![8],
        }])
        .unwrap();
        let (instance, controller) = compose_winrt_with_override_plans_and_controller(
            &factory,
            &factory_type.method(6).unwrap(),
            &[],
            0,
            0,
            1,
            false,
            plan,
            Arc::new(|_, _, _| Ok(vec![])),
        )
        .unwrap();

        let mut local_raw = ptr::null_mut();
        unsafe {
            instance
                .as_object()
                .unwrap()
                .query(&IID_PANEL_OVERRIDES, &mut local_raw)
        }
        .ok()
        .unwrap();
        let local_iface = unsafe { IUnknown::from_raw(local_raw) };
        drop(instance);

        let raw_ptr = local_iface.as_raw();
        let vtable = unsafe { *(raw_ptr as *const *const *const c_void) };
        let invoke: unsafe extern "system" fn(*mut c_void, AbiSize, *mut AbiSize) -> HRESULT =
            unsafe { std::mem::transmute(*vtable.add(7)) };
        #[allow(dead_code)]
        struct SendUnknown(IUnknown);
        unsafe impl Send for SendUnknown {}

        // Drop the LAST external COM reference inside `inner->QueryInterface` BEFORE
        // the delegating `inner_iface` (+1) is even constructed! At that point the
        // `identity::pin::<Self>` inside `dispatch_forward_libffi` is the SOLE strong
        // reference keeping `DynamicOuter` alive (strong_count == 1).
        let sole_owner: Arc<Mutex<Option<SendUnknown>>> =
            Arc::new(Mutex::new(Some(SendUnknown(local_iface))));
        let sole_owner_hook = sole_owner.clone();
        let ctrl_hook = controller.clone();
        let metrics_hook = metrics.clone();
        *metrics.qi_hook.lock().unwrap() = Some(Box::new(move || {
            let dropped = sole_owner_hook.lock().unwrap().take();
            assert!(dropped.is_some());
            drop(dropped);
            assert!(
                ctrl_hook.is_alive(),
                "DynamicOuter freed during forward QI!"
            );
            // Exactly 1 strong ref remains: `dispatch_forward_libffi`'s `Arc` pin!
            assert!(ctrl_hook.has_only_refs(1));
            assert_eq!(metrics_hook.inner_drops.load(Ordering::SeqCst), 0);
        }));

        let mut out = AbiSize {
            width: 0.0,
            height: 0.0,
        };
        let hr = unsafe {
            invoke(
                raw_ptr,
                AbiSize {
                    width: 15.0,
                    height: 25.0,
                },
                &mut out,
            )
        };
        assert_eq!(hr, S_OK);
        assert_eq!(
            out,
            AbiSize {
                width: 16.0,
                height: 27.0
            }
        );
        assert!(!controller.is_alive());
        assert_eq!(metrics.inner_drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn query_base_interface_rejects_identity_iids_and_nondelegating_inners() {
        use crate::composition_test_fixture::{
            ComposableFixtureMetrics, IID_PANEL_OVERRIDES, create_mock_panel_factory,
        };

        let table = crate::MetadataTable::new();
        let (factory_type, _panel_type, _overrides_type) = register_panel_interfaces(&table);
        let metrics = ComposableFixtureMetrics::new();
        let factory = create_mock_panel_factory(true, metrics);
        let plan = ComposedOverridePlan::new(vec![ComposedOverrideInterface {
            definition: panel_override_definition(&table),
            overridden_slots: vec![6],
        }])
        .unwrap();
        let (instance, _controller) = compose_winrt_with_override_plans_and_controller(
            &factory,
            &factory_type.method(6).unwrap(),
            &[],
            0,
            0,
            1,
            false,
            plan,
            Arc::new(|_, _, _| Ok(vec![])),
        )
        .unwrap();
        let panel_obj = instance.as_object().unwrap();

        // All identity/marshaling IIDs must fail closed with E_INVALIDARG so
        // non-delegating inner identities can never escape outer lifetime control.
        for forbidden in [
            GUID::zeroed(),
            IUnknown::IID,
            IInspectable::IID,
            IWeakReferenceSource::IID,
            windows_core::imp::IAgileObject::IID,
            windows_core::imp::IMarshal::IID,
        ] {
            let err = query_base_interface(&panel_obj, &forbidden).unwrap_err();
            assert_eq!(
                err.code(),
                E_INVALIDARG,
                "expected E_INVALIDARG for {forbidden:?}"
            );
        }

        // Valid delegating base override interface succeeds and delegates to outer.
        let base = query_base_interface(&panel_obj, &IID_PANEL_OVERRIDES).unwrap();
        let mut panel_id = ptr::null_mut();
        let mut base_id = ptr::null_mut();
        unsafe { panel_obj.query(&IUnknown::IID, &mut panel_id) }
            .ok()
            .unwrap();
        unsafe { base.query(&IUnknown::IID, &mut base_id) }
            .ok()
            .unwrap();
        assert_eq!(base_id, panel_id);
        unsafe {
            drop(IUnknown::from_raw(panel_id));
            drop(IUnknown::from_raw(base_id));
        }

        // A non-delegating interface on inner (QI(IUnknown) != outer) must fail closed!
        let outer = GenericOuter::create(false);
        let other_outer = GenericOuter::create(false);
        let drops = Arc::new(AtomicUsize::new(0));
        // Passing `other_outer` makes TestInner's forwarded interface delegate to `other_outer != outer`.
        let rogue_inner = TestInner::create(other_outer.as_raw(), drops);
        unsafe { GenericOuter::from_ptr(outer.as_raw()) }
            .set_inner(rogue_inner)
            .unwrap();
        let err = query_base_interface(&outer, &IID_FORWARDED).unwrap_err();
        assert_eq!(err.code(), E_NOINTERFACE);
        drop(outer);
        drop(other_outer);
    }

    #[test]
    fn dynamic_outer_weak_reference_respects_agility_policy_across_threads() {
        use crate::composition_test_fixture::{
            ComposableFixtureMetrics, create_mock_panel_factory,
        };
        use windows::Win32::System::WinRT::IWeakReference;

        #[allow(dead_code)]
        struct SendWeak(IWeakReference);
        unsafe impl Send for SendWeak {}

        let table = crate::MetadataTable::new();
        let (factory_type, _panel_type, _overrides_type) = register_panel_interfaces(&table);

        // 1. Agile DynamicOuter: IWeakReference advertises IAgileObject & IMarshal
        //    and cross-thread Resolve succeeds.
        let agile_metrics = ComposableFixtureMetrics::new();
        let agile_factory = create_mock_panel_factory(true, agile_metrics);
        let agile_plan = ComposedOverridePlan::new(vec![ComposedOverrideInterface {
            definition: panel_override_definition(&table),
            overridden_slots: vec![8],
        }])
        .unwrap();
        let (agile_instance, _agile_ctrl) = compose_winrt_with_override_plans_and_controller(
            &agile_factory,
            &factory_type.method(6).unwrap(),
            &[],
            0,
            0,
            1,
            true,
            agile_plan,
            Arc::new(|_, _, _| Ok(vec![])),
        )
        .unwrap();
        let agile_obj = agile_instance.as_object().unwrap();
        let agile_ws: IWeakReferenceSource = agile_obj.cast().unwrap();
        let agile_weak: IWeakReference = unsafe { agile_ws.GetWeakReference() }.unwrap();
        let mut probe = ptr::null_mut();
        assert_eq!(
            unsafe { agile_weak.query(&windows_core::imp::IAgileObject::IID, &mut probe) },
            S_OK
        );
        unsafe { drop(IUnknown::from_raw(probe)) };
        let send_agile = SendWeak(agile_weak);
        std::thread::spawn(move || {
            let w = send_agile;
            let resolved: IInspectable = unsafe { w.0.Resolve() }.unwrap();
            assert!(!resolved.as_raw().is_null());
        })
        .join()
        .unwrap();

        // 2. Non-agile DynamicOuter: IWeakReference must NOT advertise IAgileObject or
        //    IMarshal, and direct cross-thread Resolve fails closed with RPC_E_WRONG_THREAD
        //    BEFORE upgrading or touching inner!
        let sta_metrics = ComposableFixtureMetrics::new();
        let sta_factory = create_mock_panel_factory(true, sta_metrics.clone());
        let sta_plan = ComposedOverridePlan::new(vec![ComposedOverrideInterface {
            definition: panel_override_definition(&table),
            overridden_slots: vec![8],
        }])
        .unwrap();
        let (sta_instance, _sta_ctrl) = compose_winrt_with_override_plans_and_controller(
            &sta_factory,
            &factory_type.method(6).unwrap(),
            &[],
            0,
            0,
            1,
            false,
            sta_plan,
            Arc::new(|_, _, _| Ok(vec![])),
        )
        .unwrap();
        let sta_obj = sta_instance.as_object().unwrap();
        let sta_ws: IWeakReferenceSource = sta_obj.cast().unwrap();
        let sta_weak: IWeakReference = unsafe { sta_ws.GetWeakReference() }.unwrap();
        for agile_iid in [
            windows_core::imp::IAgileObject::IID,
            windows_core::imp::IMarshal::IID,
        ] {
            let mut out = ptr::null_mut();
            assert_eq!(
                unsafe { sta_weak.query(&agile_iid, &mut out) },
                E_NOINTERFACE
            );
            assert!(out.is_null());
        }
        // Owner thread Resolve succeeds.
        let same_thread: IInspectable = unsafe { sta_weak.Resolve() }.unwrap();
        assert!(!same_thread.as_raw().is_null());
        drop(same_thread);

        let qi_before = sta_metrics.qi_calls.load(Ordering::SeqCst);
        let send_sta = SendWeak(sta_weak);
        std::thread::spawn(move || {
            let w = send_sta;
            let mut out = ptr::null_mut();
            let hr = unsafe {
                let vtable = *(w.0.as_raw()
                    as *const *const windows::Win32::System::WinRT::IWeakReference_Vtbl);
                ((*vtable).Resolve)(w.0.as_raw(), &IInspectable::IID, &mut out)
            };
            assert_eq!(hr, RPC_E_WRONG_THREAD);
            assert!(out.is_null());
        })
        .join()
        .unwrap();
        assert_eq!(sta_metrics.qi_calls.load(Ordering::SeqCst), qi_before);
        assert_eq!(sta_metrics.inner_drops.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn legacy_local_override_interface_api_remains_compatible() {
        use crate::composition_test_fixture::{
            ComposableFixtureMetrics, IID_PANEL_OVERRIDES, create_mock_panel_factory,
        };

        let table = crate::MetadataTable::new();
        let (factory_type, panel_type, _overrides_type) = register_panel_interfaces(&table);
        let metrics = ComposableFixtureMetrics::new();
        let factory = create_mock_panel_factory(true, metrics.clone());

        let void_calls = Arc::new(AtomicUsize::new(0));
        let void_calls_cb = void_calls.clone();
        let spec = LocalOverrideInterface::new(
            IID_PANEL_OVERRIDES,
            vec![
                LocalOverrideAbi::SizeF32ToSizeF32,
                LocalOverrideAbi::SizeF32ToSizeF32,
                LocalOverrideAbi::Void0,
                LocalOverrideAbi::HStringBoolToBool,
            ],
        )
        .unwrap()
        .with_size_callback(
            6,
            Arc::new(|w, h, out_w, out_h| {
                *out_w = w * 2.0;
                *out_h = h * 3.0;
                S_OK
            }),
        )
        .unwrap()
        .with_void_callback(
            8,
            Arc::new(move || {
                void_calls_cb.fetch_add(1, Ordering::SeqCst);
                S_OK
            }),
        )
        .unwrap();

        let instance = compose_winrt_with_overrides(
            &factory,
            &factory_type.method(6).unwrap(),
            &[],
            0,
            0,
            1,
            true,
            vec![spec],
        )
        .unwrap();
        let panel_obj = instance.as_object().unwrap();

        let measured = panel_type
            .method(7)
            .unwrap()
            .invoke(panel_obj.as_raw(), &[make_size(&table, 4.0, 5.0)])
            .unwrap();
        let ms = measured[0].as_struct().unwrap();
        assert_eq!(
            (ms.get_field::<f32>(0), ms.get_field::<f32>(1)),
            (8.0, 15.0)
        );

        // Un-overridden ArrangeOverride and GoToElementStateCore forward to inner.
        let arranged = panel_type
            .method(8)
            .unwrap()
            .invoke(panel_obj.as_raw(), &[make_size(&table, 10.0, 20.0)])
            .unwrap();
        let as_s = arranged[0].as_struct().unwrap();
        assert_eq!(
            (as_s.get_field::<f32>(0), as_s.get_field::<f32>(1)),
            (11.0, 22.0)
        );

        panel_type
            .method(9)
            .unwrap()
            .invoke(panel_obj.as_raw(), &[])
            .unwrap();
        assert_eq!(void_calls.load(Ordering::SeqCst), 1);

        let go_state = panel_type
            .method(10)
            .unwrap()
            .invoke(
                panel_obj.as_raw(),
                &[WinRTValue::HString("Normal".into()), WinRTValue::Bool(true)],
            )
            .unwrap();
        assert!(matches!(go_state[0], WinRTValue::Bool(true)));
        assert_eq!(metrics.base_go_to_state_calls.load(Ordering::SeqCst), 1);

        // Verify non-zero success HRESULT (S_FALSE = 1) is preserved and still commits outputs!
        const S_FALSE: HRESULT = HRESULT(1);
        let s_false_spec = LocalOverrideInterface::new(
            IID_PANEL_OVERRIDES,
            vec![
                LocalOverrideAbi::SizeF32ToSizeF32,
                LocalOverrideAbi::SizeF32ToSizeF32,
                LocalOverrideAbi::Void0,
            ],
        )
        .unwrap()
        .with_size_callback(
            6,
            Arc::new(|w, h, out_w, out_h| {
                *out_w = w + 3.0;
                *out_h = h + 4.0;
                S_FALSE
            }),
        )
        .unwrap()
        .with_void_callback(8, Arc::new(|| S_FALSE))
        .unwrap();
        let s_false_instance = compose_winrt_with_overrides(
            &factory,
            &factory_type.method(6).unwrap(),
            &[],
            0,
            0,
            1,
            true,
            vec![s_false_spec],
        )
        .unwrap();
        let mut raw_ovr = ptr::null_mut();
        unsafe {
            s_false_instance
                .as_object()
                .unwrap()
                .query(&IID_PANEL_OVERRIDES, &mut raw_ovr)
        }
        .ok()
        .unwrap();
        let ovr_unknown = unsafe { IUnknown::from_raw(raw_ovr) };
        let vtable = unsafe { *(ovr_unknown.as_raw() as *const *const *const c_void) };
        let invoke_size: unsafe extern "system" fn(
            *mut c_void,
            crate::composition_test_fixture::AbiSize,
            *mut crate::composition_test_fixture::AbiSize,
        ) -> HRESULT = unsafe { std::mem::transmute(*vtable.add(6)) };
        let mut out_size = crate::composition_test_fixture::AbiSize {
            width: 0.0,
            height: 0.0,
        };
        let hr_size = unsafe {
            invoke_size(
                ovr_unknown.as_raw(),
                crate::composition_test_fixture::AbiSize {
                    width: 10.0,
                    height: 20.0,
                },
                &mut out_size,
            )
        };
        assert_eq!(hr_size, S_FALSE);
        assert_eq!(
            out_size,
            crate::composition_test_fixture::AbiSize {
                width: 13.0,
                height: 24.0,
            }
        );
        let invoke_void: unsafe extern "system" fn(*mut c_void) -> HRESULT =
            unsafe { std::mem::transmute(*vtable.add(8)) };
        assert_eq!(unsafe { invoke_void(ovr_unknown.as_raw()) }, S_FALSE);
    }

    #[test]
    fn dynamic_outer_weak_reference_resolves_and_expires_after_release() {
        use windows::Win32::System::WinRT::IWeakReference;

        let table = crate::MetadataTable::new();
        let plan = ComposedOverridePlan::new(vec![ComposedOverrideInterface {
            definition: WinRtInterfaceDefinition {
                name: "Tests.IWeakOverrides".into(),
                interface_type: table.interface(IID_FORWARDED),
                required_iids: vec![],
                methods: vec![crate::WinRtMethodDefinition {
                    name: "Ping".into(),
                    vtable_index: 6,
                    signature: crate::MethodSignature::new(&table),
                }],
            },
            overridden_slots: vec![6],
        }])
        .unwrap();
        let (outer, controller) =
            DynamicOuter::create(true, plan, Arc::new(|_, _, _| Ok(vec![]))).unwrap();

        let weak_source: IWeakReferenceSource = outer.cast().unwrap();
        let weak: IWeakReference = unsafe { weak_source.GetWeakReference() }.unwrap();
        drop(weak_source);
        // Once a weak reference was requested, conservative GC check returns false.
        assert!(!controller.has_only_refs(1));

        let resolved: IInspectable = unsafe { weak.Resolve() }.unwrap();
        assert!(!resolved.as_raw().is_null());
        drop(resolved);
        drop(outer);
        assert!(!controller.is_alive());
        let mut expired = ptr::null_mut();
        let hr = unsafe {
            let vtable = *(weak.as_raw()
                as *const *const windows::Win32::System::WinRT::IWeakReference_Vtbl);
            ((*vtable).Resolve)(weak.as_raw(), &IInspectable::IID, &mut expired)
        };
        assert_eq!(hr, S_OK);
        assert!(expired.is_null());
    }

    #[test]
    fn non_agile_outers_do_not_leak_inner_agile_object_or_marshal() {
        use crate::composition_test_fixture::{
            ComposableFixtureMetrics, create_mock_panel_factory,
        };

        let table = crate::MetadataTable::new();
        let (factory_type, _panel_type, _overrides_type) = register_panel_interfaces(&table);

        // 1. DynamicOuter (agile = false) with an inner that exposes IAgileObject & IMarshal.
        let dyn_metrics = ComposableFixtureMetrics::new();
        dyn_metrics
            .inner_exposes_agile_and_marshal
            .store(true, Ordering::Release);
        let dyn_factory = create_mock_panel_factory(false, dyn_metrics.clone());
        let plan = ComposedOverridePlan::new(vec![ComposedOverrideInterface {
            definition: panel_override_definition(&table),
            overridden_slots: vec![6],
        }])
        .unwrap();
        let (dyn_instance, _ctrl) = compose_winrt_with_override_plans_and_controller(
            &dyn_factory,
            &factory_type.method(6).unwrap(),
            &[],
            0,
            0,
            1,
            false,
            plan,
            Arc::new(|_, _, _| Ok(vec![])),
        )
        .unwrap();
        let dyn_obj = dyn_instance.as_object().unwrap();
        let qi_before = dyn_metrics.qi_calls.load(Ordering::SeqCst);
        let mut raw = ptr::null_mut();
        assert_eq!(
            unsafe { dyn_obj.query(&windows_core::imp::IAgileObject::IID, &mut raw) },
            E_NOINTERFACE
        );
        assert!(raw.is_null());
        assert_eq!(
            unsafe { dyn_obj.query(&windows_core::imp::IMarshal::IID, &mut raw) },
            E_NOINTERFACE
        );
        assert!(raw.is_null());
        assert_eq!(dyn_metrics.qi_calls.load(Ordering::SeqCst), qi_before);
        drop(dyn_obj);
        drop(dyn_instance);
        assert_eq!(dyn_metrics.inner_drops.load(Ordering::SeqCst), 1);

        // 2. GenericOuter (agile = false) with an inner that exposes IAgileObject & IMarshal.
        let gen_metrics = ComposableFixtureMetrics::new();
        gen_metrics
            .inner_exposes_agile_and_marshal
            .store(true, Ordering::Release);
        let gen_factory = create_mock_panel_factory(false, gen_metrics.clone());
        let gen_instance = compose_winrt(
            &gen_factory,
            &factory_type.method(6).unwrap(),
            &[],
            0,
            0,
            1,
            false,
        )
        .unwrap();
        let gen_obj = gen_instance.as_object().unwrap();
        let qi_before = gen_metrics.qi_calls.load(Ordering::SeqCst);
        assert_eq!(
            unsafe { gen_obj.query(&windows_core::imp::IAgileObject::IID, &mut raw) },
            E_NOINTERFACE
        );
        assert!(raw.is_null());
        assert_eq!(
            unsafe { gen_obj.query(&windows_core::imp::IMarshal::IID, &mut raw) },
            E_NOINTERFACE
        );
        assert!(raw.is_null());
        assert_eq!(gen_metrics.qi_calls.load(Ordering::SeqCst), qi_before);
        drop(gen_obj);
        drop(gen_instance);
        assert_eq!(gen_metrics.inner_drops.load(Ordering::SeqCst), 1);

        // 3. CompositionState (agile = false) with an inner that exposes IAgileObject & IMarshal.
        let state_metrics = ComposableFixtureMetrics::new();
        state_metrics
            .inner_exposes_agile_and_marshal
            .store(true, Ordering::Release);
        let state_factory = create_mock_panel_factory(false, state_metrics.clone());
        let state_outer = TestStateHost::create(false);
        let outputs = factory_type
            .method(6)
            .unwrap()
            .invoke(
                state_factory.as_raw(),
                &[WinRTValue::Object(state_outer.clone())],
            )
            .unwrap();
        let state_inner = outputs[0].as_object().unwrap();
        unsafe { TestStateHost::from_ptr(state_outer.as_raw()) }
            .state
            .set_inner(state_inner)
            .unwrap();
        drop(outputs);
        let qi_before = state_metrics.qi_calls.load(Ordering::SeqCst);
        assert_eq!(
            unsafe { state_outer.query(&windows_core::imp::IAgileObject::IID, &mut raw) },
            E_NOINTERFACE
        );
        assert!(raw.is_null());
        assert_eq!(
            unsafe { state_outer.query(&windows_core::imp::IMarshal::IID, &mut raw) },
            E_NOINTERFACE
        );
        assert!(raw.is_null());
        assert_eq!(state_metrics.qi_calls.load(Ordering::SeqCst), qi_before);
        drop(state_outer);
        assert_eq!(state_metrics.inner_drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn generic_outer_self_release_during_forwarded_qi_does_not_uaf() {
        use crate::composition_test_fixture::{
            ComposableFixtureMetrics, IID_COMPOSABLE_PANEL, create_mock_panel_factory,
        };

        let table = crate::MetadataTable::new();
        let (factory_type, _panel_type, _overrides_type) = register_panel_interfaces(&table);
        let unknown_iid = GUID::from_u128(0xdeadbeef_0001_4002_8003_000000000099);

        // (a) Self-release during a forwarded QI that returns E_NOINTERFACE.
        {
            let metrics = ComposableFixtureMetrics::new();
            let factory = create_mock_panel_factory(false, metrics.clone());
            let instance = compose_winrt(
                &factory,
                &factory_type.method(6).unwrap(),
                &[],
                0,
                0,
                1,
                false,
            )
            .unwrap();
            let mut controlling = ptr::null_mut();
            unsafe {
                instance
                    .as_object()
                    .unwrap()
                    .query(&IUnknown::IID, &mut controlling)
            }
            .ok()
            .unwrap();
            let controlling = unsafe { IUnknown::from_raw(controlling) };
            drop(instance);
            let raw_ptr = controlling.as_raw();
            let holder = Arc::new(Mutex::new(Some(WinRTValue::Object(controlling))));
            let holder_hook = holder.clone();
            *metrics.qi_hook.lock().unwrap() = Some(Box::new(move || {
                // Drop the ONLY external COM reference to GenericOuter mid-QI!
                let _ = holder_hook.lock().unwrap().take();
            }));

            let vtable = unsafe { *(raw_ptr as *const *const windows_core::IUnknown_Vtbl) };
            let mut out = ptr::null_mut();
            let hr = unsafe { ((*vtable).QueryInterface)(raw_ptr, &unknown_iid, &mut out) };
            assert_eq!(hr, E_NOINTERFACE);
            assert!(out.is_null());
            assert!(holder.lock().unwrap().is_none());
            // Outer and inner were destroyed cleanly when GenericOuter::query_interface dropped its Arc pin.
            assert_eq!(metrics.inner_drops.load(Ordering::SeqCst), 1);
        }

        // (b) Self-release during a forwarded QI that succeeds (inner AddRefs pinned outer).
        {
            let metrics = ComposableFixtureMetrics::new();
            let factory = create_mock_panel_factory(false, metrics.clone());
            let instance = compose_winrt(
                &factory,
                &factory_type.method(6).unwrap(),
                &[],
                0,
                0,
                1,
                false,
            )
            .unwrap();
            let mut controlling = ptr::null_mut();
            unsafe {
                instance
                    .as_object()
                    .unwrap()
                    .query(&IUnknown::IID, &mut controlling)
            }
            .ok()
            .unwrap();
            let controlling = unsafe { IUnknown::from_raw(controlling) };
            drop(instance);
            let raw_ptr = controlling.as_raw();
            let holder = Arc::new(Mutex::new(Some(WinRTValue::Object(controlling))));
            let holder_hook = holder.clone();
            *metrics.qi_hook.lock().unwrap() = Some(Box::new(move || {
                // Drop the ONLY external COM reference BEFORE inner calls delegate_add_ref().
                let _ = holder_hook.lock().unwrap().take();
            }));

            let vtable = unsafe { *(raw_ptr as *const *const windows_core::IUnknown_Vtbl) };
            let mut out = ptr::null_mut();
            let hr =
                unsafe { ((*vtable).QueryInterface)(raw_ptr, &IID_COMPOSABLE_PANEL, &mut out) };
            assert_eq!(hr, S_OK);
            assert!(!out.is_null());
            let survived = unsafe { IUnknown::from_raw(out) };
            assert!(holder.lock().unwrap().is_none());
            assert_eq!(metrics.inner_drops.load(Ordering::SeqCst), 0);
            drop(survived);
            assert_eq!(metrics.inner_drops.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn private_method_handle_from_signature_ignores_prior_reordered_iid_registration() {
        use crate::composition_test_fixture::{
            ComposableFixtureMetrics, IID_PANEL_OVERRIDES, create_mock_panel_factory,
        };

        let table = crate::MetadataTable::new();
        let i32_arr = table.array(&table.i32_type());

        // Simulate a standalone interface module imported FIRST that registers `IID_PANEL_OVERRIDES`
        // in the global first-wins MetadataTable with slot 18 reordered (In before Out/OutFill).
        let _reordered_reg = table
            .register_interface("IPanelOverridesStandalone", IID_PANEL_OVERRIDES)
            .add_method("Slot6", MethodSignature::new(&table))
            .add_method("Slot7", MethodSignature::new(&table))
            .add_method("Slot8", MethodSignature::new(&table))
            .add_method("Slot9", MethodSignature::new(&table))
            .add_method("Slot10", MethodSignature::new(&table))
            .add_method("Slot11", MethodSignature::new(&table))
            .add_method("Slot12", MethodSignature::new(&table))
            .add_method("Slot13", MethodSignature::new(&table))
            .add_method("Slot14", MethodSignature::new(&table))
            .add_method("Slot15", MethodSignature::new(&table))
            .add_method("Slot16", MethodSignature::new(&table))
            .add_method("Slot17", MethodSignature::new(&table))
            .add_method(
                "FillAndSplit",
                MethodSignature::new(&table)
                    .add_in(table.i32_type())
                    .add_out(table.i32_type())
                    .add_out_fill(i32_arr.clone())
                    .add_out(table.bool_type()),
            ); // slot 18 (reordered!)

        let (factory_type, _panel_type, _overrides_type) = register_panel_interfaces(&table);

        let metrics = ComposableFixtureMetrics::new();
        let factory = create_mock_panel_factory(true, metrics.clone());
        let plan = ComposedOverridePlan::new(vec![ComposedOverrideInterface {
            definition: panel_override_definition(&table),
            overridden_slots: vec![6],
        }])
        .unwrap();
        let (instance, _ctrl) = compose_winrt_with_override_plans_and_controller(
            &factory,
            &factory_type.method(6).unwrap(),
            &[],
            0,
            0,
            1,
            true,
            plan,
            Arc::new(|_, _, _| Ok(vec![])),
        )
        .unwrap();
        let obj = instance.as_object().unwrap();
        let base = query_base_interface(&obj, &IID_PANEL_OVERRIDES).unwrap();

        // Bind privately from exact WinMD parameter order: [out] i32, [out_fill] i32[], [in] i32, [out] bool.
        let private_sig = MethodSignature::new(&table)
            .add_out(table.i32_type())
            .add_out_fill(i32_arr.clone())
            .add_in(table.i32_type())
            .add_out(table.bool_type());
        let handle = MethodHandle::from_signature(table.clone(), 18, private_sig);
        let fill_buf = crate::ArrayData::from_values(
            table.i32_type(),
            &[WinRTValue::I32(0), WinRTValue::I32(0), WinRTValue::I32(0)],
        );
        let results = handle
            .invoke(
                base.as_raw(),
                &[WinRTValue::Array(fill_buf), WinRTValue::I32(10)],
            )
            .unwrap();
        assert_eq!(results.len(), 3);
        assert!(matches!(results[0], WinRTValue::I32(3)));
        let filled = results[1].as_array().unwrap();
        assert_eq!(filled.len(), 3);
        assert!(matches!(filled.get(0), WinRTValue::I32(0)));
        assert!(matches!(filled.get(1), WinRTValue::I32(10)));
        assert!(matches!(filled.get(2), WinRTValue::I32(20)));
        assert!(matches!(results[2], WinRTValue::Bool(true)));
        drop(base);
        drop(obj);
        drop(instance);
        assert_eq!(metrics.inner_drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn dynamic_override_plan_rejects_invalid_specs() {
        let table = crate::MetadataTable::new();
        // Empty method list
        assert!(
            ComposedOverridePlan::new(vec![ComposedOverrideInterface {
                definition: WinRtInterfaceDefinition {
                    name: "Tests.IEmpty".into(),
                    interface_type: table.interface(IID_FORWARDED),
                    required_iids: vec![],
                    methods: vec![],
                },
                overridden_slots: vec![],
            }])
            .is_err()
        );
        // Slot below 6
        assert!(
            ComposedOverridePlan::new(vec![ComposedOverrideInterface {
                definition: WinRtInterfaceDefinition {
                    name: "Tests.IBadSlot".into(),
                    interface_type: table.interface(IID_FORWARDED),
                    required_iids: vec![],
                    methods: vec![crate::WinRtMethodDefinition {
                        name: "M".into(),
                        vtable_index: 6,
                        signature: crate::MethodSignature::new(&table),
                    }],
                },
                overridden_slots: vec![5],
            }])
            .is_err()
        );
        // Out-of-range slot
        assert!(
            ComposedOverridePlan::new(vec![ComposedOverrideInterface {
                definition: WinRtInterfaceDefinition {
                    name: "Tests.IOobSlot".into(),
                    interface_type: table.interface(IID_FORWARDED),
                    required_iids: vec![],
                    methods: vec![crate::WinRtMethodDefinition {
                        name: "M".into(),
                        vtable_index: 6,
                        signature: crate::MethodSignature::new(&table),
                    }],
                },
                overridden_slots: vec![7],
            }])
            .is_err()
        );
        // Duplicate override slot
        assert!(
            ComposedOverridePlan::new(vec![ComposedOverrideInterface {
                definition: WinRtInterfaceDefinition {
                    name: "Tests.IDupSlot".into(),
                    interface_type: table.interface(IID_FORWARDED),
                    required_iids: vec![],
                    methods: vec![crate::WinRtMethodDefinition {
                        name: "M".into(),
                        vtable_index: 6,
                        signature: crate::MethodSignature::new(&table),
                    }],
                },
                overridden_slots: vec![6, 6],
            }])
            .is_err()
        );
        // Duplicate IID
        let iface = || ComposedOverrideInterface {
            definition: WinRtInterfaceDefinition {
                name: "Tests.IDup".into(),
                interface_type: table.interface(IID_FORWARDED),
                required_iids: vec![],
                methods: vec![crate::WinRtMethodDefinition {
                    name: "M".into(),
                    vtable_index: 6,
                    signature: crate::MethodSignature::new(&table),
                }],
            },
            overridden_slots: vec![6],
        };
        assert!(ComposedOverridePlan::new(vec![iface(), iface()]).is_err());
    }
}
