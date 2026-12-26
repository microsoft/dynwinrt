// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Python Classic COM core runtime (`dynwinrt.dynwinrt._com` private submodule).
//!
//! Exposes `ComApartment`, activation & `IErrorInfo` helpers, `DynComType`,
//! `DynComMethodSig`, `DynComInterface`, `DynComMethodHandle`, `DynComValue`,
//! WinRT↔COM `IUnknown` bridge, and `PyCapsule` interop (`to_capsule` / `from_capsule`).

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::{
    Arc, LazyLock, Mutex, RwLock, Weak,
    atomic::{AtomicU8, Ordering},
};
use std::thread::{self, ThreadId};
use std::time::Instant;

#[cfg(test)]
use pyo3::exceptions::PyOSError;
use pyo3::exceptions::asyncio::CancelledError as PyCancelledError;
use pyo3::exceptions::{PyBufferError, PyIndexError, PyRuntimeError, PyTypeError, PyValueError};
use pyo3::ffi;
use pyo3::prelude::*;
use pyo3::types::PySequence;
use windows::Win32::Foundation::{CO_E_NOTINITIALIZED, E_NOINTERFACE, E_POINTER};
use windows::core::{IUnknown, Interface as _};

use crate::com_automation::{
    DynComAudioFormat, DynComDispatchInvokeResult, DynComDispatchParams, DynComExcepInfo,
    DynComFormatEtc, DynComPropVariant, DynComSafeArray, DynComSafeArrayBound, DynComStatStg,
    DynComStgMedium, DynComVariant, NativeSend, capture_variant_context_slots_off_gil,
    drain_com_apartment_automation, has_pending_apartment_automation,
    safe_array_element_type_from_name, value_has_com_interfaces_off_gil,
};
use crate::com_borrowed::{
    DynComBitmapCopy, DynComBorrowedCopyPlan, DynComCapturePacketCopy, OwnedContextSlot,
    borrowed_invalid_argument, ensure_slots_idle_off_gil, parse_context_effect,
};
use crate::com_completion::{
    _abort_com_completion_for_shutdown, _dispatch_com_completion, DynComAsync,
    activate_audio_interface_async, drain_com_apartment_completions,
    has_pending_apartment_completions,
};
use crate::com_input::{
    ApartmentArg, CLSCTX_ALL, CLSCTX_INPROC_HANDLER, CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER,
    CLSCTX_REMOTE_SERVER, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED, ClsCtxArg,
    StrictUsizeArg, parse_bool_strict, parse_f32_strict, parse_f64_strict, parse_guid,
    parse_handle, parse_i8, parse_i16, parse_i32, parse_i64, parse_isize, parse_u8, parse_u16,
    parse_u32, parse_u64, parse_usize,
};
use crate::com_raw::{
    DISPATCH_STATE_ENTERED, DISPATCH_STATE_IN_FLIGHT, DynComRaw, DynComRawApartmentGuard,
    DynComRawCleanup, DynComRawDispatchState, DynComRawMemory, DynComRawOwnedComPointer,
    DynComRawPointer, DynComRawStructLayout, DynComRawUnionLayout, adopt_owned_com_pointer,
    borrow_com_pointer, drain_com_apartment_raw_com_ptrs, has_pending_apartment_raw_com_ptrs,
};
use crate::com_resources::{
    DynComAllocation, DynComOwnedHandle, adopt_owned_handle, drain_com_apartment_allocations,
    has_pending_apartment_allocations, malloc_alloc, malloc_get_size, malloc_realloc,
};
use crate::com_sink::{
    DynComSinkHandle, copy_callback_ansi_string, copy_callback_bstr, copy_callback_guid,
    copy_callback_wide_string, create_object_handle, create_sink_handle, drain_com_apartment_sinks,
    has_pending_apartment_sinks,
};
use crate::com_structs::{
    DynComNativeStruct, DynComNativeStructArray, DynComNativeUnion, parse_native_struct_descriptor,
    parse_native_union_descriptor,
};
use crate::com_value::{
    ComInvocationPin, ComOwner, DynComValue, FOREIGN_DROP_DRAIN_TIMEOUT, ForeignComDropQueue,
    ForeignDropPayload, PinnedComArg, PyOutputContract, RawComPtr, current_thread_foreign_drops,
    current_tracked_live_handles, decrement_tracked_handle, drain_com_apartment_values,
    drain_foreign_com_drops, enqueue_foreign_com_drop_with_slots, enqueue_foreign_payload,
    has_pending_apartment_values, increment_tracked_handle, wait_for_foreign_com_drops,
};
use crate::errors::{
    map_com_dynwinrt_error as map_dynwinrt_error, map_com_hresult, os_error, with_hint,
};
use dynwinrt::error_catalog::{ErrorLanguage, ErrorSurface, classify_code};

/// Map a `windows::core::Error` raised by a Classic COM operation to a Python
/// `OSError(winerror=signed_hr)`, attaching thread-local `IErrorInfo`
/// (`Source` + `Description`) if any unconsumed `IErrorInfo` remains on the
/// current OS thread.
pub(crate) fn map_com_windows_error(error: windows::core::Error) -> PyErr {
    let hr = error.code();
    if hr.is_err()
        && let Some(detail) = dynwinrt::com::try_take_error_info_detail()
    {
        let base = error.message();
        let message = if base.is_empty() {
            detail
        } else if base.contains(&detail) {
            base
        } else {
            format!("{base} ({detail})")
        };
        return os_error(ErrorSurface::Com, message, hr.0);
    }
    map_com_hresult(error)
}

/// Map a `dynwinrt::Error` raised by a Classic COM operation to a Python
/// exception, preserving signed HRESULT `winerror` and rich `IErrorInfo`.
pub(crate) fn map_com_error(error: dynwinrt::Error) -> PyErr {
    match error {
        dynwinrt::Error::WindowsError(err) => map_com_windows_error(err),
        other => map_dynwinrt_error(other),
    }
}

/// Pure-Rust error snapshot captured strictly OFF-GIL inside `detach_native`
/// immediately after a failing COM operation and BEFORE dropping native args,
/// context slots, or invocation pins. Holds zero live `windows::core::Error`
/// or COM pointers so converting to `PyErr` after reattaching never invokes
/// COM `QueryInterface`, `GetSource`, `GetDescription`, or `Release` on-GIL.
pub(crate) enum DetachedComError {
    OsError { hresult: i32, message: String },
    Canceled,
    IndexOutOfBounds { index: usize, len: usize },
    Buffer(String),
    Runtime(String),
}

// Safety: holds only owned Rust primitives and Strings; never holds Python
// objects or live COM pointers.
unsafe impl SameThreadNative for DetachedComError {}

impl DetachedComError {
    pub(crate) fn capture_windows_off_gil(error: windows::core::Error) -> Self {
        let hr = error.code();
        let detail = if hr.is_err() {
            dynwinrt::com::try_take_error_info_detail()
        } else {
            None
        };
        let base = error.message();
        // Explicitly dispose any embedded COM IRestrictedErrorInfo off-GIL.
        drop(error);
        let message = if let Some(detail) = detail {
            if base.is_empty() {
                detail
            } else if base.contains(&detail) {
                base
            } else {
                format!("{base} ({detail})")
            }
        } else if hr == CO_E_NOTINITIALIZED {
            with_hint(hr, base)
        } else {
            base
        };
        Self::OsError {
            hresult: hr.0,
            message,
        }
    }

    pub(crate) fn capture_off_gil(error: dynwinrt::Error) -> Self {
        match error {
            dynwinrt::Error::WindowsError(err) => Self::capture_windows_off_gil(err),
            dynwinrt::Error::Canceled => Self::Canceled,
            dynwinrt::Error::IndexOutOfBounds { index, len } => {
                Self::IndexOutOfBounds { index, len }
            }
            dynwinrt::Error::MemoryBufferInUse { .. } => Self::Buffer(error.message()),
            other => Self::Runtime(other.message()),
        }
    }

    pub(crate) fn into_py_err(self) -> PyErr {
        let (err, code) = match self {
            Self::OsError { hresult, message } => {
                return os_error(ErrorSurface::Com, message, hresult);
            }
            Self::Canceled => (
                PyCancelledError::new_err("WinRT async operation was canceled"),
                "ERR_WINRT_CANCELED",
            ),
            Self::IndexOutOfBounds { index, len } => (
                PyIndexError::new_err(format!("Index {index} out of bounds (len {len})")),
                "ERR_UNKNOWN",
            ),
            Self::Buffer(message) => (
                PyBufferError::new_err(message),
                "ERR_WINRT_MEMORY_BUFFER_IN_USE",
            ),
            Self::Runtime(message) => (PyRuntimeError::new_err(message), "ERR_UNKNOWN"),
        };
        crate::errors::annotate(
            err,
            ErrorSurface::Com,
            classify_code(code, ErrorLanguage::Python),
            None,
        )
    }
}
use crate::runtime::{
    ApartmentCategory, DeferredTerminalFlushGuard, DynWinRTValue, SameThreadNative, TABLE, WinGUID,
    current_apartment_category, detach_native, drain_all_shared_apartment_owners,
    is_in_native_callback, log_unsafe_native_owner_drop, python_gil_usable,
    record_shared_apartment_enter, record_shared_apartment_leave, total_managed_apartment_depth,
};

const DEFAULT_CAPSULE_NAME: &str = "dynwinrt.com.IUnknown";
const DEFAULT_CAPSULE_NAME_CSTR: &CStr = c"dynwinrt.com.IUnknown";
const ADOPTED_CAPSULE_NAME: &str = "dynwinrt.com.adopted";
const ADOPTED_CAPSULE_NAME_CSTR: &CStr = c"dynwinrt.com.adopted";

static CONSUMED_CAPSULE_SENTINEL: u8 = 0;

fn consumed_sentinel_ptr() -> *mut c_void {
    std::ptr::addr_of!(CONSUMED_CAPSULE_SENTINEL)
        .cast_mut()
        .cast::<c_void>()
}

#[derive(Default)]
struct ForeignCapsuleState {
    readers: usize,
    adopting: bool,
}

struct CapsuleRegistry {
    foreign: HashMap<usize, ForeignCapsuleState>,
}

/// Global lock serializing PyCapsule header mutations and foreign capsule
/// reader/writer reservation. Strict lock hierarchy everywhere:
/// `CAPSULE_REGISTRY` -> `ComCapsuleContext::inner` -> `ForeignComDropQueue::inner`.
static CAPSULE_REGISTRY: LazyLock<Mutex<CapsuleRegistry>> = LazyLock::new(|| {
    Mutex::new(CapsuleRegistry {
        foreign: HashMap::new(),
    })
});

thread_local! {
    static MANUAL_COM_APARTMENT_DEPTH: Cell<usize> = const { Cell::new(0) };
    static COM_APARTMENT_CAPSULES: RefCell<Vec<Weak<ComCapsuleContext>>> =
        const { RefCell::new(Vec::new()) };
}

fn has_pending_apartment_capsules() -> bool {
    COM_APARTMENT_CAPSULES
        .try_with(|list| list.try_borrow().is_ok_and(|entries| !entries.is_empty()))
        .unwrap_or(false)
}

pub(crate) fn drain_all_com_apartment_state(py: Python<'_>) -> PyResult<bool> {
    let deadline = Instant::now() + FOREIGN_DROP_DRAIN_TIMEOUT;
    let mut drained_any = false;
    for _ in 0..1024 {
        if drain_com_apartment_completions(py)? {
            drained_any = true;
        }
        // Disconnect and release COM sinks first so handler -> COM host -> sink
        // cycles break before COM host values are released prior to CoUninitialize.
        if drain_com_apartment_sinks(py)? {
            drained_any = true;
        }
        if drain_com_apartment_capsules(py)? {
            drained_any = true;
        }
        if drain_com_apartment_allocations(py)? {
            drained_any = true;
        }
        if drain_com_apartment_automation(py)? {
            drained_any = true;
        }
        if drain_com_apartment_raw_com_ptrs(py)? {
            drained_any = true;
        }
        if drain_com_apartment_values(py)? {
            drained_any = true;
        }
        if drain_foreign_com_drops(Some(py)) > 0 {
            drained_any = true;
        }
        if has_pending_apartment_completions()
            || has_pending_apartment_sinks()
            || has_pending_apartment_capsules()
            || has_pending_apartment_allocations()
            || has_pending_apartment_automation()
            || has_pending_apartment_raw_com_ptrs()
            || has_pending_apartment_values()
        {
            continue;
        }
        if current_tracked_live_handles() == 0 {
            return Ok(drained_any);
        }
        // All upgradeable strong refs have been released, yet tracked_live_handles > 0:
        // a foreign thread dropped the last Arc strong count just before Weak::upgrade
        // and is in Drop::drop on its way to enqueueing into ForeignComDropQueue.
        if !wait_for_foreign_com_drops(py, deadline) {
            return Err(PyRuntimeError::new_err(
                "Timed out waiting for foreign-thread COM handle drop to arrive before CoUninitialize",
            ));
        }
        drained_any = true;
    }
    Err(PyRuntimeError::new_err(
        "COM apartment cleanup did not settle; retry on the owner thread.",
    ))
}

// ======================================================================
// ComApartment context manager & initialize_com / uninitialize_com
// ======================================================================

struct ComApartmentState {
    lease: Option<dynwinrt::com::ExplicitComApartment>,
    closing: bool,
}

struct ClosingReset<'a>(&'a Mutex<ComApartmentState>);

impl Drop for ClosingReset<'_> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.0.lock() {
            state.closing = false;
        }
    }
}

/// Explicitly scoped Classic COM apartment context manager wrapping
/// `dynwinrt::com::ExplicitComApartment`.
#[pyclass(frozen, module = "dynwinrt.com")]
pub struct ComApartment {
    apartment_type_code: i32,
    apartment_type: dynwinrt::com::ApartmentType,
    owner_thread: ThreadId,
    state: Mutex<ComApartmentState>,
}

// Safety: all state mutations check `owner_thread == thread::current().id()`;
// wrong-thread Drop never calls `CoUninitialize()`.
unsafe impl Send for ComApartment {}
unsafe impl Sync for ComApartment {}

impl ComApartment {
    fn check_owner_thread(&self, operation: &str) -> PyResult<()> {
        if thread::current().id() != self.owner_thread {
            return Err(PyRuntimeError::new_err(format!(
                "{operation} must run on the OS thread where ComApartment was created"
            )));
        }
        Ok(())
    }

    fn close_impl(&self, py: Python<'_>, operation: &str) -> PyResult<()> {
        self.check_owner_thread(operation)?;
        {
            let mut state = self
                .state
                .lock()
                .map_err(|_| PyRuntimeError::new_err("ComApartment state is poisoned"))?;
            if state.closing {
                return Err(PyRuntimeError::new_err(format!(
                    "{operation} cannot be reentered while ComApartment teardown is already in progress"
                )));
            }
            if state.lease.is_none() {
                return Ok(());
            }
            state.closing = true;
        }
        let _closing_guard = ClosingReset(&self.state);
        if is_in_native_callback() && total_managed_apartment_depth() <= 1 {
            return Err(PyRuntimeError::new_err(format!(
                "{operation} cannot uninitialize the final COM apartment during a synchronous native callback"
            )));
        }
        if total_managed_apartment_depth() == 1 {
            drain_all_shared_apartment_owners(py)?;
        }
        let mut lease = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| PyRuntimeError::new_err("ComApartment state is poisoned"))?;
            match state.lease.take() {
                Some(lease) => lease,
                None => return Ok(()),
            }
        };
        if let Err(err) = lease.dispose() {
            if let Ok(mut state) = self.state.lock() {
                state.lease = Some(lease);
            }
            return Err(map_dynwinrt_error(err));
        }
        record_shared_apartment_leave();
        Ok(())
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        let state = self
            .state
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.closing {
            dynwinrt::diagnostics::stderr_ln!(
                "ComApartment was dropped while teardown was already in progress; CoUninitialize() was skipped."
            );
            let _ = state.lease.take();
            return;
        }
        let Some(mut lease) = state.lease.take() else {
            return;
        };
        if thread::current().id() != self.owner_thread {
            dynwinrt::diagnostics::stderr_ln!(
                "ComApartment was dropped on a different OS thread; CoUninitialize() was not called."
            );
            // ExplicitComApartment intentionally never calls CoUninitialize() on drop.
            return;
        }
        if is_in_native_callback() && total_managed_apartment_depth() <= 1 {
            dynwinrt::diagnostics::stderr_ln!(
                "ComApartment was dropped during a synchronous native callback; CoUninitialize() was skipped."
            );
            return;
        }
        if total_managed_apartment_depth() == 1 {
            if !python_gil_usable() {
                dynwinrt::diagnostics::stderr_ln!(
                    "ComApartment was dropped without a usable Python GIL; CoUninitialize() was skipped."
                );
                return;
            }
            let drained = Python::try_attach(|py| match drain_all_shared_apartment_owners(py) {
                Ok(()) => true,
                Err(err) => {
                    dynwinrt::diagnostics::stderr_ln!(
                        "ComApartment::drop failed to drain apartment-owned COM/WinRT objects; CoUninitialize() was skipped: {err}"
                    );
                    false
                }
            });
            if drained != Some(true) {
                if drained.is_none() {
                    dynwinrt::diagnostics::stderr_ln!(
                        "ComApartment::drop could not attach to Python to drain apartment-owned objects; CoUninitialize() was skipped."
                    );
                }
                return;
            }
        }
        if lease.dispose().is_ok() {
            record_shared_apartment_leave();
        }
    }
}

#[pymethods]
impl ComApartment {
    #[new]
    #[pyo3(signature = (apartment_type = ApartmentArg::MULTITHREADED))]
    fn new(apartment_type: ApartmentArg) -> PyResult<Self> {
        Ok(Self {
            apartment_type_code: apartment_type.code,
            apartment_type: apartment_type.kind,
            owner_thread: thread::current().id(),
            state: Mutex::new(ComApartmentState {
                lease: None,
                closing: false,
            }),
        })
    }

    #[getter]
    fn apartment_type(&self) -> i32 {
        self.apartment_type_code
    }

    #[getter]
    fn is_active(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .lease
            .is_some()
    }

    fn __enter__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<Self>> {
        {
            let this = slf.borrow(py);
            this.check_owner_thread("ComApartment.__enter__()")?;
            let mut state = this
                .state
                .lock()
                .map_err(|_| PyRuntimeError::new_err("ComApartment state is poisoned"))?;
            if state.closing {
                return Err(PyRuntimeError::new_err(
                    "ComApartment cannot be entered while teardown is in progress",
                ));
            }
            if state.lease.is_some() {
                return Err(PyRuntimeError::new_err(
                    "ComApartment context is already active",
                ));
            }
            let is_sta = this.apartment_type == dynwinrt::com::ApartmentType::SingleThreaded;
            let was_already_sta = is_sta && current_apartment_category() == ApartmentCategory::Sta;
            let lease = dynwinrt::com::enter_com_apartment(this.apartment_type)
                .map_err(map_dynwinrt_error)?
                .into_explicit();
            record_shared_apartment_enter(is_sta, was_already_sta);
            state.lease = Some(lease);
        }
        Ok(slf)
    }

    fn __exit__(
        &self,
        py: Python<'_>,
        _exc_type: &Bound<'_, PyAny>,
        exc_value: &Bound<'_, PyAny>,
        _traceback: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        match self.close_impl(py, "ComApartment.__exit__()") {
            Ok(()) => Ok(false),
            Err(cleanup_error) if !exc_value.is_none() => {
                py.import("dynwinrt.dynwinrt")?
                    .getattr("_dynwinrt_append_exception_cause")?
                    .call1((exc_value, cleanup_error.value(py)))?;
                Ok(false)
            }
            Err(cleanup_error) => Err(cleanup_error),
        }
    }

    fn close(&self, py: Python<'_>) -> PyResult<()> {
        self.close_impl(py, "ComApartment.close()")
    }

    fn __repr__(&self) -> String {
        format!(
            "ComApartment(apartment_type={:#x}, active={})",
            self.apartment_type_code,
            self.is_active()
        )
    }
}

#[pyfunction]
#[pyo3(signature = (apartment_type = ApartmentArg::MULTITHREADED))]
fn initialize_com(apartment_type: ApartmentArg) -> PyResult<()> {
    let kind = apartment_type.kind;
    let is_sta = kind == dynwinrt::com::ApartmentType::SingleThreaded;
    let was_already_sta = is_sta && current_apartment_category() == ApartmentCategory::Sta;
    dynwinrt::com::initialize_apartment(kind).map_err(map_dynwinrt_error)?;
    record_shared_apartment_enter(is_sta, was_already_sta);
    let _ = MANUAL_COM_APARTMENT_DEPTH.try_with(|depth| depth.set(depth.get() + 1));
    Ok(())
}

#[pyfunction]
fn uninitialize_com(py: Python<'_>) -> PyResult<()> {
    let manual_depth = MANUAL_COM_APARTMENT_DEPTH.try_with(Cell::get).unwrap_or(0);
    if manual_depth == 0 {
        return Err(PyRuntimeError::new_err(
            "uninitialize_com() requires a matching successful initialize_com() on this thread",
        ));
    }
    if is_in_native_callback() && total_managed_apartment_depth() <= 1 {
        return Err(PyRuntimeError::new_err(
            "uninitialize_com() cannot uninitialize the final COM apartment during a synchronous native callback",
        ));
    }
    // Reserve the closing manual lease on the live cell before draining so any
    // reentrant initialize_com() during teardown is preserved rather than lost.
    MANUAL_COM_APARTMENT_DEPTH.with(|state| state.set(state.get() - 1));
    if total_managed_apartment_depth() == 1
        && let Err(err) = drain_all_shared_apartment_owners(py)
    {
        MANUAL_COM_APARTMENT_DEPTH.with(|state| state.set(state.get() + 1));
        return Err(err);
    }
    if let Err(err) = dynwinrt::com::co_uninitialize() {
        MANUAL_COM_APARTMENT_DEPTH.with(|state| state.set(state.get() + 1));
        return Err(map_dynwinrt_error(err));
    }
    record_shared_apartment_leave();
    Ok(())
}

// ======================================================================
// Activation & IErrorInfo helpers
// ======================================================================

/// Allow a trusted COM server to impersonate the caller on this proxy only.
#[pyfunction]
fn set_proxy_impersonation(py: Python<'_>, proxy: &Bound<'_, DynComValue>) -> PyResult<()> {
    let (raw, pin, slot) = proxy
        .get()
        .pin_receiver_with_context("set_proxy_impersonation()")?;
    detach_native(py, (RawComPtr(raw), pin, slot), |(ptr, pin, slot)| {
        let result = (|| {
            let view = unsafe { IUnknown::from_raw_borrowed(&ptr.0) }.ok_or_else(|| {
                dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(E_POINTER))
            })?;
            slot.ensure_tracked_idle_off_gil(view)?;
            dynwinrt::com::set_proxy_impersonation(view)
        })()
        .map_err(DetachedComError::capture_off_gil);
        slot.release_while_pinned();
        drop(pin);
        result
    })
    .map_err(DetachedComError::into_py_err)
}

#[pyfunction]
#[pyo3(signature = (clsid, iid, clsctx = ClsCtxArg::INPROC_SERVER))]
fn co_create_instance(
    py: Python<'_>,
    clsid: &Bound<'_, PyAny>,
    iid: &Bound<'_, PyAny>,
    clsctx: ClsCtxArg,
) -> PyResult<DynComValue> {
    drain_foreign_com_drops(Some(py));
    let clsid = parse_guid(clsid, "clsid")?;
    let iid = parse_guid(iid, "iid")?;
    let clsctx = clsctx.0;
    let result = detach_native(py, (), move |_| {
        dynwinrt::com::co_create_instance_with_clsctx(clsid, iid, clsctx)
    })
    .map_err(map_com_error)?;
    DynComValue::from_com_winrt_value(result)
}

#[pyfunction]
#[pyo3(signature = (clsid, iid, clsctx = ClsCtxArg::INPROC_SERVER))]
fn co_get_class_object(
    py: Python<'_>,
    clsid: &Bound<'_, PyAny>,
    iid: &Bound<'_, PyAny>,
    clsctx: ClsCtxArg,
) -> PyResult<DynComValue> {
    drain_foreign_com_drops(Some(py));
    let clsid = parse_guid(clsid, "clsid")?;
    let iid = parse_guid(iid, "iid")?;
    let clsctx = clsctx.0;
    let result = detach_native(py, (), move |_| {
        dynwinrt::com::co_get_class_object_with_clsctx(clsid, iid, clsctx)
    })
    .map_err(map_com_error)?;
    DynComValue::from_com_winrt_value(result)
}

#[pyfunction]
fn get_running_object_table(py: Python<'_>) -> PyResult<DynComValue> {
    drain_foreign_com_drops(Some(py));
    ComOwner::require_initialized()?;
    let result = detach_native(py, (), |_| dynwinrt::com::get_running_object_table())
        .map_err(map_com_error)?;
    DynComValue::from_com_winrt_value(result)
}

/// Bind a trusted display name. Binding can activate a COM server.
#[pyfunction]
fn co_get_object(
    py: Python<'_>,
    display_name: String,
    iid: &Bound<'_, PyAny>,
) -> PyResult<DynComValue> {
    drain_foreign_com_drops(Some(py));
    ComOwner::require_initialized()?;
    let iid = parse_guid(iid, "iid")?;
    let result = detach_native(py, (), move |_| {
        dynwinrt::com::co_get_object(&display_name, iid)
    })
    .map_err(map_com_error)?;
    DynComValue::from_com_winrt_value(result)
}

#[pyfunction]
fn co_get_malloc(py: Python<'_>) -> PyResult<DynComValue> {
    drain_foreign_com_drops(Some(py));
    ComOwner::require_initialized()?;
    let result =
        detach_native(py, (), |_| dynwinrt::com::co_get_malloc()).map_err(map_com_error)?;
    DynComValue::from_com_winrt_value(result)
}

#[pyfunction]
fn create_error_info(py: Python<'_>) -> PyResult<DynComValue> {
    ComOwner::require_initialized()?;
    let result =
        detach_native(py, (), |_| dynwinrt::com::create_error_info()).map_err(map_com_error)?;
    DynComValue::from_com_winrt_value(result)
}

#[pyfunction]
fn get_error_info(py: Python<'_>) -> PyResult<Option<DynComValue>> {
    ComOwner::require_initialized()?;
    let result =
        detach_native(py, (), |_| dynwinrt::com::get_error_info()).map_err(map_com_error)?;
    result.map(DynComValue::from_com_winrt_value).transpose()
}

#[pyfunction]
#[pyo3(signature = (error_info=None))]
fn set_error_info(py: Python<'_>, error_info: Option<&Bound<'_, DynComValue>>) -> PyResult<()> {
    let pinned = error_info
        .map(|value| value.get().pin_receiver_with_context("set_error_info()"))
        .transpose()?;
    let payload = pinned.map(|(raw, pin, slot)| (RawComPtr(raw), pin, slot));
    detach_native(py, NativeSend(payload), |NativeSend(arg)| {
        let (native_val, pin, slot) = match arg {
            Some((ptr, pin, slot)) => {
                let checked = (|| {
                    if slot.subsystem.is_some() {
                        return Err(borrowed_invalid_argument(
                            "set_error_info() cannot transfer a subsystem-dependent COM reference",
                        ));
                    }
                    let borrowed =
                        unsafe { IUnknown::from_raw_borrowed(&ptr.0) }.ok_or_else(|| {
                            dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(
                                E_POINTER,
                            ))
                        })?;
                    slot.ensure_tracked_idle_off_gil(borrowed)?;
                    Ok::<dynwinrt::WinRTValue, dynwinrt::Error>(dynwinrt::WinRTValue::object(
                        borrowed.clone(),
                    ))
                })();
                match checked {
                    Ok(val) => (Some(val), Some(pin), Some(slot)),
                    Err(err) => {
                        drop(slot);
                        drop(pin);
                        return Err(err);
                    }
                }
            }
            None => (None, None, None),
        };
        let res = dynwinrt::com::set_error_info(native_val.as_ref());
        drop(native_val);
        drop(slot);
        drop(pin);
        res
    })
    .map_err(map_com_error)
}

// ======================================================================
// DynComType, DynComMethodSig, DynComInterface, DynComMethodHandle
// ======================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ComScalarKind {
    Bool,
    Win32Bool,
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    Isize,
    Usize,
    F32,
    F64,
    HResult,
    Handle,
}

impl ComScalarKind {
    fn parse_input(self, value: &Bound<'_, PyAny>, name: &str) -> PyResult<dynwinrt::WinRTValue> {
        match self {
            Self::Bool => Ok(dynwinrt::WinRTValue::Bool(parse_bool_strict(value, name)?)),
            Self::Win32Bool => Ok(dynwinrt::WinRTValue::I32(i32::from(parse_bool_strict(
                value, name,
            )?))),
            Self::I8 => Ok(dynwinrt::WinRTValue::I8(parse_i8(value, name)?)),
            Self::U8 => Ok(dynwinrt::WinRTValue::U8(parse_u8(value, name)?)),
            Self::I16 => Ok(dynwinrt::WinRTValue::I16(parse_i16(value, name)?)),
            Self::U16 => Ok(dynwinrt::WinRTValue::U16(parse_u16(value, name)?)),
            Self::I32 => Ok(dynwinrt::WinRTValue::I32(parse_i32(value, name)?)),
            Self::U32 => Ok(dynwinrt::WinRTValue::U32(parse_u32(value, name)?)),
            Self::I64 => Ok(dynwinrt::WinRTValue::I64(parse_i64(value, name)?)),
            Self::U64 => Ok(dynwinrt::WinRTValue::U64(parse_u64(value, name)?)),
            Self::Isize => {
                let v = parse_isize(value, name)?;
                #[cfg(target_pointer_width = "64")]
                let native = dynwinrt::WinRTValue::I64(v as i64);
                #[cfg(target_pointer_width = "32")]
                let native = dynwinrt::WinRTValue::I32(v as i32);
                Ok(native)
            }
            Self::Usize => {
                let v = parse_usize(value, name)?;
                #[cfg(target_pointer_width = "64")]
                let native = dynwinrt::WinRTValue::U64(v as u64);
                #[cfg(target_pointer_width = "32")]
                let native = dynwinrt::WinRTValue::U32(v as u32);
                Ok(native)
            }
            Self::F32 => Ok(dynwinrt::WinRTValue::F32(parse_f32_strict(value, name)?)),
            Self::F64 => Ok(dynwinrt::WinRTValue::F64(parse_f64_strict(value, name)?)),
            Self::HResult => Ok(dynwinrt::WinRTValue::HResult(windows::core::HRESULT(
                parse_i32(value, name)?,
            ))),
            Self::Handle => Ok(dynwinrt::WinRTValue::RawPtr(
                parse_handle(value, name)? as *mut c_void
            )),
        }
    }

    fn decode_output_py(self, py: Python<'_>, value: dynwinrt::WinRTValue) -> PyResult<Py<PyAny>> {
        match (self, value) {
            (Self::Bool, dynwinrt::WinRTValue::Bool(v)) => {
                Ok(v.into_pyobject(py)?.to_owned().into_any().unbind())
            }
            (Self::Win32Bool, dynwinrt::WinRTValue::I32(v)) => {
                Ok((v != 0).into_pyobject(py)?.to_owned().into_any().unbind())
            }
            (Self::I8, dynwinrt::WinRTValue::I8(v)) => Ok(v.into_pyobject(py)?.into_any().unbind()),
            (Self::U8, dynwinrt::WinRTValue::U8(v)) => Ok(v.into_pyobject(py)?.into_any().unbind()),
            (Self::I16, dynwinrt::WinRTValue::I16(v)) => {
                Ok(v.into_pyobject(py)?.into_any().unbind())
            }
            (Self::U16, dynwinrt::WinRTValue::U16(v)) => {
                Ok(v.into_pyobject(py)?.into_any().unbind())
            }
            (Self::I32, dynwinrt::WinRTValue::I32(v)) => {
                Ok(v.into_pyobject(py)?.into_any().unbind())
            }
            (Self::U32, dynwinrt::WinRTValue::U32(v)) => {
                Ok(v.into_pyobject(py)?.into_any().unbind())
            }
            (Self::I64, dynwinrt::WinRTValue::I64(v)) => {
                Ok(v.into_pyobject(py)?.into_any().unbind())
            }
            (Self::U64, dynwinrt::WinRTValue::U64(v)) => {
                Ok(v.into_pyobject(py)?.into_any().unbind())
            }
            #[cfg(target_pointer_width = "64")]
            (Self::Isize, dynwinrt::WinRTValue::I64(v)) => {
                Ok((v as isize).into_pyobject(py)?.into_any().unbind())
            }
            #[cfg(target_pointer_width = "32")]
            (Self::Isize, dynwinrt::WinRTValue::I32(v)) => {
                Ok((v as isize).into_pyobject(py)?.into_any().unbind())
            }
            #[cfg(target_pointer_width = "64")]
            (Self::Usize, dynwinrt::WinRTValue::U64(v)) => {
                Ok((v as usize).into_pyobject(py)?.into_any().unbind())
            }
            #[cfg(target_pointer_width = "32")]
            (Self::Usize, dynwinrt::WinRTValue::U32(v)) => {
                Ok((v as usize).into_pyobject(py)?.into_any().unbind())
            }
            (Self::F32, dynwinrt::WinRTValue::F32(v)) => {
                Ok(f64::from(v).into_pyobject(py)?.into_any().unbind())
            }
            (Self::F64, dynwinrt::WinRTValue::F64(v)) => {
                Ok(v.into_pyobject(py)?.into_any().unbind())
            }
            (Self::HResult, dynwinrt::WinRTValue::HResult(hr)) => {
                Ok(hr.0.into_pyobject(py)?.into_any().unbind())
            }
            (Self::Handle, dynwinrt::WinRTValue::RawPtr(ptr)) => {
                Ok((ptr as usize).into_pyobject(py)?.into_any().unbind())
            }
            (Self::Handle, dynwinrt::WinRTValue::Null) => {
                Ok(0usize.into_pyobject(py)?.into_any().unbind())
            }
            _ => Err(PyRuntimeError::new_err(format!(
                "COM scalar fast path received mismatched native output for {self:?}"
            ))),
        }
    }
}

#[pyclass(frozen, from_py_object, module = "dynwinrt.com.abi")]
#[derive(Clone)]
pub struct DynComType {
    inner: Option<dynwinrt::com::Type>,
    kind_name: &'static str,
    supports_direct_return: bool,
    output_contract: PyOutputContract,
    scalar_kind: Option<ComScalarKind>,
}

impl DynComType {
    fn new(
        inner: dynwinrt::com::Type,
        kind_name: &'static str,
        supports_direct_return: bool,
    ) -> Self {
        Self {
            inner: Some(inner),
            kind_name,
            supports_direct_return,
            output_contract: PyOutputContract::Default,
            scalar_kind: None,
        }
    }

    fn new_scalar(
        inner: dynwinrt::com::Type,
        kind_name: &'static str,
        supports_direct_return: bool,
        scalar_kind: ComScalarKind,
    ) -> Self {
        Self {
            inner: Some(inner),
            kind_name,
            supports_direct_return,
            output_contract: PyOutputContract::Default,
            scalar_kind: Some(scalar_kind),
        }
    }

    pub(crate) fn require_param_type(&self, context: &str) -> PyResult<dynwinrt::com::Type> {
        self.inner.clone().ok_or_else(|| {
            PyValueError::new_err(format!(
                "{context}: void_type() cannot be used as a parameter type"
            ))
        })
    }

    pub(crate) fn from_raw_native_struct(
        layout: Arc<dynwinrt::com::NativeStructLayout>,
    ) -> PyResult<Self> {
        let typ = dynwinrt::com::Type::raw_native_struct(layout).map_err(map_com_error)?;
        Ok(Self::new(typ, "raw_native_struct", true))
    }

    pub(crate) fn from_raw_native_struct_pointer(
        layout: Arc<dynwinrt::com::NativeStructLayout>,
        nullable: bool,
    ) -> Self {
        Self::new(
            dynwinrt::com::Type::raw_native_struct_pointer(layout, nullable),
            "raw_native_struct_pointer",
            false,
        )
    }

    pub(crate) fn from_raw_native_union(
        layout: Arc<dynwinrt::com::NativeUnionLayout>,
    ) -> PyResult<Self> {
        let typ = dynwinrt::com::Type::raw_native_union(layout).map_err(map_com_error)?;
        Ok(Self::new(typ, "raw_native_union", true))
    }

    pub(crate) fn from_raw_native_union_pointer(
        layout: Arc<dynwinrt::com::NativeUnionLayout>,
        nullable: bool,
    ) -> Self {
        Self::new(
            dynwinrt::com::Type::raw_native_union_pointer(layout, nullable),
            "raw_native_union_pointer",
            false,
        )
    }

    #[cfg(test)]
    pub(crate) fn data_pointer_for_test() -> Self {
        Self::new(dynwinrt::com::Type::pointer(), "data_pointer", true)
    }
}

#[pymethods]
impl DynComType {
    #[staticmethod]
    fn i8() -> Self {
        Self::new_scalar(
            dynwinrt::com::Type::winrt(TABLE.i8_type()),
            "i8",
            true,
            ComScalarKind::I8,
        )
    }

    #[staticmethod]
    fn u8() -> Self {
        Self::new_scalar(
            dynwinrt::com::Type::winrt(TABLE.u8_type()),
            "u8",
            true,
            ComScalarKind::U8,
        )
    }

    #[staticmethod]
    fn i16() -> Self {
        Self::new_scalar(
            dynwinrt::com::Type::winrt(TABLE.i16_type()),
            "i16",
            true,
            ComScalarKind::I16,
        )
    }

    #[staticmethod]
    fn u16() -> Self {
        Self::new_scalar(
            dynwinrt::com::Type::winrt(TABLE.u16_type()),
            "u16",
            true,
            ComScalarKind::U16,
        )
    }

    #[staticmethod]
    fn i32() -> Self {
        Self::new_scalar(
            dynwinrt::com::Type::winrt(TABLE.i32_type()),
            "i32",
            true,
            ComScalarKind::I32,
        )
    }

    #[staticmethod]
    fn u32() -> Self {
        Self::new_scalar(
            dynwinrt::com::Type::winrt(TABLE.u32_type()),
            "u32",
            true,
            ComScalarKind::U32,
        )
    }

    #[staticmethod]
    fn i64() -> Self {
        Self::new_scalar(
            dynwinrt::com::Type::winrt(TABLE.i64_type()),
            "i64",
            true,
            ComScalarKind::I64,
        )
    }

    #[staticmethod]
    fn u64() -> Self {
        Self::new_scalar(
            dynwinrt::com::Type::winrt(TABLE.u64_type()),
            "u64",
            true,
            ComScalarKind::U64,
        )
    }

    #[staticmethod]
    fn isize_type() -> Self {
        #[cfg(target_pointer_width = "64")]
        let handle = TABLE.i64_type();
        #[cfg(target_pointer_width = "32")]
        let handle = TABLE.i32_type();
        Self::new_scalar(
            dynwinrt::com::Type::winrt(handle),
            "isize",
            true,
            ComScalarKind::Isize,
        )
    }

    #[staticmethod]
    fn usize_type() -> Self {
        #[cfg(target_pointer_width = "64")]
        let handle = TABLE.u64_type();
        #[cfg(target_pointer_width = "32")]
        let handle = TABLE.u32_type();
        Self::new_scalar(
            dynwinrt::com::Type::winrt(handle),
            "usize",
            true,
            ComScalarKind::Usize,
        )
    }

    #[staticmethod]
    fn f32() -> Self {
        Self::new_scalar(
            dynwinrt::com::Type::winrt(TABLE.f32_type()),
            "f32",
            true,
            ComScalarKind::F32,
        )
    }

    #[staticmethod]
    fn f64() -> Self {
        Self::new_scalar(
            dynwinrt::com::Type::winrt(TABLE.f64_type()),
            "f64",
            true,
            ComScalarKind::F64,
        )
    }

    #[staticmethod]
    fn bool_type() -> Self {
        Self::new_scalar(
            dynwinrt::com::Type::winrt(TABLE.bool_type()),
            "bool",
            true,
            ComScalarKind::Bool,
        )
    }

    #[staticmethod]
    fn win32_bool() -> Self {
        Self::new_scalar(
            dynwinrt::com::Type::winrt(TABLE.i32_type()),
            "win32_bool",
            true,
            ComScalarKind::Win32Bool,
        )
    }

    #[staticmethod]
    fn char16() -> Self {
        Self::new(
            dynwinrt::com::Type::winrt(TABLE.char16_type()),
            "char16",
            true,
        )
    }

    #[staticmethod]
    fn hresult() -> Self {
        Self::new_scalar(
            dynwinrt::com::Type::winrt(TABLE.hresult()),
            "hresult",
            true,
            ComScalarKind::HResult,
        )
    }

    #[staticmethod]
    fn guid() -> Self {
        Self::new(dynwinrt::com::Type::winrt(TABLE.guid_type()), "guid", false)
    }

    #[staticmethod]
    fn refguid() -> Self {
        Self::new(dynwinrt::com::Type::pointer(), "refguid", true)
    }

    #[staticmethod]
    fn refiid() -> Self {
        Self::new(dynwinrt::com::Type::pointer(), "refiid", true)
    }

    #[staticmethod]
    fn handle_value() -> Self {
        Self::new_scalar(
            dynwinrt::com::Type::borrowed_handle_output(),
            "handle_value",
            true,
            ComScalarKind::Handle,
        )
    }

    #[staticmethod]
    #[pyo3(signature = (*, nullable=false))]
    fn bstr(nullable: bool) -> Self {
        Self::new(
            if nullable {
                dynwinrt::com::Type::nullable_bstr()
            } else {
                dynwinrt::com::Type::bstr()
            },
            if nullable { "nullable_bstr" } else { "bstr" },
            false,
        )
    }

    #[staticmethod]
    fn hstring() -> Self {
        Self::new(
            dynwinrt::com::Type::winrt(TABLE.hstring()),
            "hstring",
            false,
        )
    }

    #[staticmethod]
    fn pwstr() -> Self {
        Self::new(dynwinrt::com::Type::pointer(), "pwstr", true)
    }

    #[staticmethod]
    fn pstr() -> Self {
        Self::new(dynwinrt::com::Type::pointer(), "pstr", true)
    }

    #[staticmethod]
    fn interface_type(iid: &Bound<'_, PyAny>) -> PyResult<Self> {
        let guid = parse_guid(iid, "iid")?;
        Ok(Self::new(
            dynwinrt::com::Type::winrt(TABLE.interface(guid)),
            "interface",
            false,
        ))
    }

    #[staticmethod]
    fn com_object() -> Self {
        Self::new(
            dynwinrt::com::Type::winrt(TABLE.interface(IUnknown::IID)),
            "com_object",
            false,
        )
    }

    #[staticmethod]
    fn owned_com_pointer() -> Self {
        Self::new(
            dynwinrt::com::Type::owned_com_pointer(),
            "owned_com_pointer",
            true,
        )
    }

    #[staticmethod]
    fn co_task_mem_pointer() -> Self {
        Self::new(
            dynwinrt::com::Type::co_task_mem_pointer(),
            "co_task_mem_pointer",
            true,
        )
    }

    #[staticmethod]
    fn co_task_mem_wide_string() -> Self {
        Self {
            inner: Some(dynwinrt::com::Type::co_task_mem_wide_string()),
            kind_name: "co_task_mem_wide_string",
            supports_direct_return: false,
            output_contract: PyOutputContract::CoTaskMemWideString,
            scalar_kind: None,
        }
    }

    #[staticmethod]
    fn delete_object_handle() -> Self {
        Self::new(
            dynwinrt::com::Type::owned_handle_output(
                dynwinrt::com::OwnedHandleCleanup::DeleteObject,
            ),
            "delete_object_handle",
            true,
        )
    }

    #[staticmethod]
    fn bstr_pointer() -> Self {
        Self::new(dynwinrt::com::Type::bstr_pointer(), "bstr_pointer", true)
    }

    #[staticmethod]
    fn native_struct(descriptor: &Bound<'_, PyAny>) -> PyResult<Self> {
        let (_, layout) = parse_native_struct_descriptor(descriptor)?;
        if layout.contains_union() {
            return Err(PyValueError::new_err(format!(
                "Semantic native struct `{}` contains a union; use DynComType.raw_native_struct()",
                layout.name()
            )));
        }
        Ok(Self::new(
            dynwinrt::com::Type::native_struct(layout),
            "native_struct",
            false,
        ))
    }

    #[staticmethod]
    #[pyo3(signature = (descriptor, *, nullable=false))]
    fn native_struct_pointer(descriptor: &Bound<'_, PyAny>, nullable: bool) -> PyResult<Self> {
        let (_, layout) = parse_native_struct_descriptor(descriptor)?;
        if layout.contains_union() {
            return Err(PyValueError::new_err(format!(
                "Semantic native struct `{}` contains a union; use DynComType.raw_native_struct_pointer()",
                layout.name()
            )));
        }
        let typ = if nullable {
            dynwinrt::com::Type::nullable_native_struct_pointer(layout)
        } else {
            dynwinrt::com::Type::native_struct_pointer(layout)
        };
        Ok(Self::new(typ, "native_struct_pointer", false))
    }

    #[staticmethod]
    fn native_union_pointer(descriptor: &Bound<'_, PyAny>) -> PyResult<Self> {
        let (_, layout) = parse_native_union_descriptor(descriptor)?;
        if layout.contains_nested_union() {
            return Err(PyValueError::new_err(format!(
                "Semantic native union `{}` contains a nested union; use DynComType.raw_native_union_pointer()",
                layout.name()
            )));
        }
        Ok(Self::new(
            dynwinrt::com::Type::native_union_pointer(layout),
            "native_union_pointer",
            false,
        ))
    }

    #[staticmethod]
    fn raw_native_struct(descriptor: &Bound<'_, PyAny>) -> PyResult<Self> {
        let (_, layout) = parse_native_struct_descriptor(descriptor)?;
        let typ = dynwinrt::com::Type::raw_native_struct(layout).map_err(map_com_error)?;
        Ok(Self::new(typ, "raw_native_struct", true))
    }

    #[staticmethod]
    #[pyo3(signature = (descriptor, *, nullable=false))]
    fn raw_native_struct_pointer(descriptor: &Bound<'_, PyAny>, nullable: bool) -> PyResult<Self> {
        let (_, layout) = parse_native_struct_descriptor(descriptor)?;
        Ok(Self::new(
            dynwinrt::com::Type::raw_native_struct_pointer(layout, nullable),
            "raw_native_struct_pointer",
            false,
        ))
    }

    #[staticmethod]
    fn raw_native_union(descriptor: &Bound<'_, PyAny>) -> PyResult<Self> {
        let (_, layout) = parse_native_union_descriptor(descriptor)?;
        let typ = dynwinrt::com::Type::raw_native_union(layout).map_err(map_com_error)?;
        Ok(Self::new(typ, "raw_native_union", true))
    }

    #[staticmethod]
    #[pyo3(signature = (descriptor, *, nullable=false))]
    fn raw_native_union_pointer(descriptor: &Bound<'_, PyAny>, nullable: bool) -> PyResult<Self> {
        let (_, layout) = parse_native_union_descriptor(descriptor)?;
        Ok(Self::new(
            dynwinrt::com::Type::raw_native_union_pointer(layout, nullable),
            "raw_native_union_pointer",
            false,
        ))
    }

    #[staticmethod]
    fn variant() -> Self {
        Self::new(dynwinrt::com::Type::variant(), "variant", false)
    }

    #[staticmethod]
    fn variant_by_value() -> Self {
        Self::new(
            dynwinrt::com::Type::variant_by_value(),
            "variant_by_value",
            false,
        )
    }

    #[staticmethod]
    #[pyo3(signature = (element_type=None, *, interface_iid=None, nullable=false))]
    fn safe_array(
        element_type: Option<&str>,
        interface_iid: Option<&Bound<'_, PyAny>>,
        nullable: bool,
    ) -> PyResult<Self> {
        let Some(elem_name) = element_type else {
            if interface_iid.is_some() || nullable {
                return Err(PyValueError::new_err(
                    "safe_array() with interface_iid or nullable=True requires an explicit element_type",
                ));
            }
            return Ok(Self::new(
                dynwinrt::com::Type::safe_array(),
                "safe_array",
                false,
            ));
        };
        let elem = safe_array_element_type_from_name(elem_name)?;
        let iid = interface_iid
            .map(|v| parse_guid(v, "interface_iid"))
            .transpose()?;
        let typ = match (iid, nullable) {
            (Some(iid), false) if elem == dynwinrt::com::SafeArrayElementType::Unknown => {
                dynwinrt::com::Type::typed_interface_safe_array(iid)
            }
            (Some(iid), true) if elem == dynwinrt::com::SafeArrayElementType::Unknown => {
                dynwinrt::com::Type::nullable_typed_interface_safe_array(iid)
            }
            (Some(_), _) => {
                return Err(PyValueError::new_err(
                    "Exact SAFEARRAY interface_iid requires element_type='unknown'",
                ));
            }
            (None, false) => dynwinrt::com::Type::typed_safe_array(elem),
            (None, true) => dynwinrt::com::Type::nullable_typed_safe_array(elem),
        };
        Ok(Self::new(typ, "safe_array", false))
    }

    #[staticmethod]
    fn prop_variant() -> Self {
        Self::new(dynwinrt::com::Type::prop_variant(), "prop_variant", false)
    }

    #[staticmethod]
    fn dispatch_params() -> Self {
        Self::new(
            dynwinrt::com::Type::dispatch_params(),
            "dispatch_params",
            false,
        )
    }

    #[staticmethod]
    fn excep_info() -> Self {
        Self::new(dynwinrt::com::Type::excep_info(), "excep_info", false)
    }

    #[staticmethod]
    fn stat_stg() -> Self {
        Self::new(dynwinrt::com::Type::stat_stg(), "stat_stg", false)
    }

    #[staticmethod]
    fn format_etc() -> Self {
        Self::new(dynwinrt::com::Type::format_etc(), "format_etc", false)
    }

    #[staticmethod]
    fn stg_medium() -> Self {
        Self::new(dynwinrt::com::Type::stg_medium(), "stg_medium", false)
    }

    #[staticmethod]
    fn audio_format() -> Self {
        Self::new(dynwinrt::com::Type::audio_format(), "audio_format", false)
    }

    #[staticmethod]
    fn data_pointer() -> Self {
        Self::new(dynwinrt::com::Type::pointer(), "data_pointer", true)
    }

    #[staticmethod]
    fn void_type() -> Self {
        Self {
            inner: None,
            kind_name: "void",
            supports_direct_return: false,
            output_contract: PyOutputContract::Default,
            scalar_kind: None,
        }
    }

    fn __repr__(&self) -> String {
        format!("DynComType({})", self.kind_name)
    }
}

#[derive(Clone, Copy)]
enum SigParamKind {
    In,
    NullableIn,
    Out,
    OptionalOut,
    InOut,
    NullableInOut,
    InputBuffer {
        count_param: usize,
        actual_length_param: Option<usize>,
    },
    InputStringArray {
        count_param: usize,
    },
    CallerOutputBuffer {
        capacity_param: usize,
        actual_length_param: Option<usize>,
    },
    EnumeratorNextBuffer {
        capacity_param: usize,
        fetched_param: usize,
    },
    CoTaskMemOutputBuffer {
        count_param: usize,
    },
}

#[derive(Clone, Copy)]
enum SigReturnMeta {
    HResult,
    SemanticHResult,
    EnumeratorNextHResult,
    DispatchInvokeHResult,
    Void,
    Direct(PyOutputContract, Option<ComScalarKind>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FastReturnKind {
    HResult,
    Void,
    Direct,
    SemanticHResult,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ComFastCallContract {
    return_kind: FastReturnKind,
    input_len: u8,
    inputs: [Option<ComScalarKind>; 3],
    output: Option<ComScalarKind>,
}

#[derive(Clone)]
struct MethodContractMeta {
    output_contracts: Arc<[PyOutputContract]>,
    input_requires_exclusive: Arc<[bool]>,
    fast_contract: Option<ComFastCallContract>,
}

impl Default for MethodContractMeta {
    fn default() -> Self {
        Self {
            output_contracts: Arc::from([]),
            input_requires_exclusive: Arc::from([]),
            fast_contract: None,
        }
    }
}

#[pyclass(frozen, from_py_object, module = "dynwinrt.com.abi")]
#[derive(Clone)]
pub struct DynComMethodSig {
    native: dynwinrt::com::MethodSignature,
    params: Vec<(SigParamKind, PyOutputContract, Option<ComScalarKind>)>,
    return_meta: SigReturnMeta,
    has_context_effect: bool,
    has_canonical_format_etc: bool,
}

impl DynComMethodSig {
    fn to_native_signature(&self) -> dynwinrt::com::MethodSignature {
        self.native.clone()
    }

    fn compute_fast_contract(&self) -> Option<ComFastCallContract> {
        if self.has_context_effect || self.has_canonical_format_etc {
            return None;
        }
        let (return_kind, mut output) = match self.return_meta {
            SigReturnMeta::HResult => (FastReturnKind::HResult, None),
            SigReturnMeta::Void => (FastReturnKind::Void, None),
            SigReturnMeta::SemanticHResult => (
                FastReturnKind::SemanticHResult,
                Some(ComScalarKind::HResult),
            ),
            SigReturnMeta::Direct(PyOutputContract::Default, Some(scalar)) => {
                (FastReturnKind::Direct, Some(scalar))
            }
            SigReturnMeta::Direct(_, _)
            | SigReturnMeta::EnumeratorNextHResult
            | SigReturnMeta::DispatchInvokeHResult => return None,
        };
        let mut inputs = [None; 3];
        let mut input_len = 0usize;
        for (kind, contract, scalar) in &self.params {
            if *contract != PyOutputContract::Default {
                return None;
            }
            match kind {
                SigParamKind::In => {
                    let scalar = (*scalar)?;
                    if input_len >= inputs.len() {
                        return None;
                    }
                    inputs[input_len] = Some(scalar);
                    input_len += 1;
                }
                SigParamKind::Out => {
                    let scalar = (*scalar)?;
                    if output.is_some() {
                        return None;
                    }
                    output = Some(scalar);
                }
                SigParamKind::NullableIn
                | SigParamKind::OptionalOut
                | SigParamKind::InOut
                | SigParamKind::NullableInOut
                | SigParamKind::InputBuffer { .. }
                | SigParamKind::InputStringArray { .. }
                | SigParamKind::CallerOutputBuffer { .. }
                | SigParamKind::EnumeratorNextBuffer { .. }
                | SigParamKind::CoTaskMemOutputBuffer { .. } => return None,
            }
        }
        Some(ComFastCallContract {
            return_kind,
            input_len: input_len as u8,
            inputs,
            output,
        })
    }

    fn contract_meta(&self) -> MethodContractMeta {
        let mut hidden_inputs = BTreeSet::new();
        let mut hidden_outputs = BTreeSet::new();
        let mut input_actual_outputs = BTreeSet::new();

        for (kind, _, _) in &self.params {
            match *kind {
                SigParamKind::InputBuffer {
                    count_param,
                    actual_length_param,
                } => {
                    hidden_inputs.insert(count_param);
                    if let Some(actual) = actual_length_param {
                        input_actual_outputs.insert(actual);
                    }
                }
                SigParamKind::InputStringArray { count_param } => {
                    hidden_inputs.insert(count_param);
                }
                SigParamKind::CallerOutputBuffer {
                    capacity_param,
                    actual_length_param,
                } => {
                    hidden_inputs.insert(capacity_param);
                    if let Some(actual) = actual_length_param {
                        hidden_outputs.insert(actual);
                    }
                }
                SigParamKind::EnumeratorNextBuffer {
                    capacity_param,
                    fetched_param,
                } => {
                    hidden_inputs.insert(capacity_param);
                    hidden_outputs.insert(fetched_param);
                }
                SigParamKind::CoTaskMemOutputBuffer { count_param } => {
                    hidden_outputs.insert(count_param);
                }
                _ => {}
            }
        }
        for idx in input_actual_outputs {
            hidden_outputs.remove(&idx);
        }

        let mut output_contracts = Vec::new();
        match self.return_meta {
            SigReturnMeta::HResult | SigReturnMeta::Void | SigReturnMeta::DispatchInvokeHResult => {
            }
            SigReturnMeta::SemanticHResult | SigReturnMeta::EnumeratorNextHResult => {
                output_contracts.push(PyOutputContract::Default);
            }
            SigReturnMeta::Direct(contract, _) => output_contracts.push(contract),
        }

        let mut input_requires_exclusive = Vec::new();
        for (idx, (kind, contract, _)) in self.params.iter().enumerate() {
            match kind {
                SigParamKind::In | SigParamKind::NullableIn | SigParamKind::OptionalOut => {
                    if !hidden_inputs.contains(&idx) {
                        input_requires_exclusive.push(false);
                    }
                }
                SigParamKind::InOut | SigParamKind::NullableInOut => {
                    if !hidden_inputs.contains(&idx) {
                        input_requires_exclusive.push(true);
                    }
                }
                SigParamKind::InputBuffer { .. } | SigParamKind::InputStringArray { .. } => {
                    input_requires_exclusive.push(false);
                }
                SigParamKind::CallerOutputBuffer { .. }
                | SigParamKind::EnumeratorNextBuffer { .. } => {
                    input_requires_exclusive.push(true);
                }
                SigParamKind::Out | SigParamKind::CoTaskMemOutputBuffer { .. } => {}
            }

            match kind {
                SigParamKind::CallerOutputBuffer { .. }
                | SigParamKind::EnumeratorNextBuffer { .. }
                | SigParamKind::CoTaskMemOutputBuffer { .. } => {
                    output_contracts.push(PyOutputContract::Default);
                }
                SigParamKind::Out
                | SigParamKind::OptionalOut
                | SigParamKind::InOut
                | SigParamKind::NullableInOut
                    if !hidden_outputs.contains(&idx) =>
                {
                    output_contracts.push(*contract);
                }
                _ => {}
            }
        }

        MethodContractMeta {
            output_contracts: output_contracts.into(),
            input_requires_exclusive: input_requires_exclusive.into(),
            fast_contract: self.compute_fast_contract(),
        }
    }

    #[cfg(test)]
    fn output_contracts(&self) -> Arc<[PyOutputContract]> {
        self.contract_meta().output_contracts
    }
}

#[pymethods]
impl DynComMethodSig {
    #[new]
    fn new() -> Self {
        Self {
            native: dynwinrt::com::MethodSignature::new(&TABLE),
            params: Vec::new(),
            return_meta: SigReturnMeta::HResult,
            has_context_effect: false,
            has_canonical_format_etc: false,
        }
    }

    fn add_in(&self, typ: &DynComType) -> PyResult<Self> {
        let native_typ = typ.require_param_type("add_in()")?;
        let mut next = self.clone();
        next.native = next.native.add_in(native_typ);
        next.params
            .push((SigParamKind::In, typ.output_contract, typ.scalar_kind));
        Ok(next)
    }

    fn add_nullable_in(&self, typ: &DynComType) -> PyResult<Self> {
        let native_typ = typ.require_param_type("add_nullable_in()")?;
        let mut next = self.clone();
        next.native = next.native.add_nullable_in(native_typ);
        next.params.push((
            SigParamKind::NullableIn,
            typ.output_contract,
            typ.scalar_kind,
        ));
        Ok(next)
    }

    fn add_out(&self, typ: &DynComType) -> PyResult<Self> {
        let native_typ = typ.require_param_type("add_out()")?;
        let mut next = self.clone();
        next.native = next.native.add_out(native_typ);
        next.params
            .push((SigParamKind::Out, typ.output_contract, typ.scalar_kind));
        Ok(next)
    }

    fn add_optional_out(&self, typ: &DynComType) -> PyResult<Self> {
        let native_typ = typ.require_param_type("add_optional_out()")?;
        let mut next = self.clone();
        next.native = next.native.add_optional_out(native_typ);
        next.params.push((
            SigParamKind::OptionalOut,
            typ.output_contract,
            typ.scalar_kind,
        ));
        Ok(next)
    }

    fn add_in_out(&self, typ: &DynComType) -> PyResult<Self> {
        let native_typ = typ.require_param_type("add_in_out()")?;
        let mut next = self.clone();
        next.native = next.native.add_in_out(native_typ);
        next.params
            .push((SigParamKind::InOut, typ.output_contract, typ.scalar_kind));
        Ok(next)
    }

    fn add_nullable_in_out(&self, typ: &DynComType) -> PyResult<Self> {
        let native_typ = typ.require_param_type("add_nullable_in_out()")?;
        let mut next = self.clone();
        next.native = next.native.add_nullable_in_out(native_typ);
        next.params.push((
            SigParamKind::NullableInOut,
            typ.output_contract,
            typ.scalar_kind,
        ));
        Ok(next)
    }

    #[pyo3(signature = (element_type, count_param_index, actual_length_param_index=None, *, count_in_bytes=false))]
    fn add_input_buffer(
        &self,
        element_type: &DynComType,
        count_param_index: &Bound<'_, PyAny>,
        actual_length_param_index: Option<&Bound<'_, PyAny>>,
        count_in_bytes: bool,
    ) -> PyResult<Self> {
        let native_typ = element_type.require_param_type("add_input_buffer()")?;
        let count_param = parse_usize(count_param_index, "count_param_index")?;
        let actual_length_param = actual_length_param_index
            .map(|v| parse_usize(v, "actual_length_param_index"))
            .transpose()?;
        let unit = if count_in_bytes {
            dynwinrt::com::BufferCountUnit::Bytes
        } else {
            dynwinrt::com::BufferCountUnit::Elements
        };
        let mut next = self.clone();
        next.native = next
            .native
            .add_input_buffer(native_typ, count_param, actual_length_param, unit)
            .map_err(map_com_error)?;
        next.params.push((
            SigParamKind::InputBuffer {
                count_param,
                actual_length_param,
            },
            PyOutputContract::Default,
            None,
        ));
        Ok(next)
    }

    #[pyo3(signature = (count_param_index, *, wide=true))]
    fn add_input_string_array(
        &self,
        count_param_index: &Bound<'_, PyAny>,
        wide: bool,
    ) -> PyResult<Self> {
        let count_param = parse_usize(count_param_index, "count_param_index")?;
        let encoding = if wide {
            dynwinrt::com::StringEncoding::Utf16
        } else {
            dynwinrt::com::StringEncoding::Ansi
        };
        let mut next = self.clone();
        next.native = next
            .native
            .add_input_string_array(encoding, count_param)
            .map_err(map_com_error)?;
        next.params.push((
            SigParamKind::InputStringArray { count_param },
            PyOutputContract::Default,
            None,
        ));
        Ok(next)
    }

    #[pyo3(signature = (element_type, capacity_param_index, actual_length_param_index=None, *, count_in_bytes=false, two_call=false))]
    fn add_caller_output_buffer(
        &self,
        element_type: &DynComType,
        capacity_param_index: &Bound<'_, PyAny>,
        actual_length_param_index: Option<&Bound<'_, PyAny>>,
        count_in_bytes: bool,
        two_call: bool,
    ) -> PyResult<Self> {
        let native_typ = element_type.require_param_type("add_caller_output_buffer()")?;
        let capacity_param = parse_usize(capacity_param_index, "capacity_param_index")?;
        let actual_length_param = actual_length_param_index
            .map(|v| parse_usize(v, "actual_length_param_index"))
            .transpose()?;
        let unit = if count_in_bytes {
            dynwinrt::com::BufferCountUnit::Bytes
        } else {
            dynwinrt::com::BufferCountUnit::Elements
        };
        let mut next = self.clone();
        next.native = next
            .native
            .add_caller_output_buffer(
                native_typ,
                capacity_param,
                actual_length_param,
                unit,
                two_call,
            )
            .map_err(map_com_error)?;
        next.params.push((
            SigParamKind::CallerOutputBuffer {
                capacity_param,
                actual_length_param,
            },
            PyOutputContract::Default,
            None,
        ));
        Ok(next)
    }

    fn add_enumerator_next_buffer(
        &self,
        element_type: &DynComType,
        capacity_param_index: &Bound<'_, PyAny>,
        fetched_param_index: &Bound<'_, PyAny>,
    ) -> PyResult<Self> {
        let native_typ = element_type.require_param_type("add_enumerator_next_buffer()")?;
        let capacity_param = parse_usize(capacity_param_index, "capacity_param_index")?;
        let fetched_param = parse_usize(fetched_param_index, "fetched_param_index")?;
        let mut next = self.clone();
        next.native = next
            .native
            .add_enumerator_next_buffer(native_typ, capacity_param, fetched_param)
            .map_err(map_com_error)?;
        next.params.push((
            SigParamKind::EnumeratorNextBuffer {
                capacity_param,
                fetched_param,
            },
            PyOutputContract::Default,
            None,
        ));
        Ok(next)
    }

    #[pyo3(signature = (element_type, count_param_index, *, count_in_bytes=false))]
    fn add_co_task_mem_output_buffer(
        &self,
        element_type: &DynComType,
        count_param_index: &Bound<'_, PyAny>,
        count_in_bytes: bool,
    ) -> PyResult<Self> {
        let native_typ = element_type.require_param_type("add_co_task_mem_output_buffer()")?;
        let count_param = parse_usize(count_param_index, "count_param_index")?;
        let unit = if count_in_bytes {
            dynwinrt::com::BufferCountUnit::Bytes
        } else {
            dynwinrt::com::BufferCountUnit::Elements
        };
        let mut next = self.clone();
        next.native = next
            .native
            .add_callee_allocated_buffer(
                native_typ,
                count_param,
                unit,
                dynwinrt::com::BufferAllocator::CoTaskMem,
            )
            .map_err(map_com_error)?;
        next.params.push((
            SigParamKind::CoTaskMemOutputBuffer { count_param },
            PyOutputContract::Default,
            None,
        ));
        Ok(next)
    }

    fn hresult(&self) -> Self {
        let mut next = self.clone();
        next.native = next.native.returns_hresult();
        next.return_meta = SigReturnMeta::HResult;
        next
    }

    fn semantic_hresult(&self) -> Self {
        let mut next = self.clone();
        next.native = next.native.preserve_hresult();
        next.return_meta = SigReturnMeta::SemanticHResult;
        next
    }

    fn outputs_on_success(&self, empty_status: &Bound<'_, PyAny>) -> PyResult<Self> {
        let status = i32::try_from(parse_usize(empty_status, "empty_status")?)
            .map_err(|_| PyValueError::new_err("empty_status must fit a signed HRESULT"))?;
        let mut next = self.clone();
        next.native = next.native.outputs_on_success(status);
        Ok(next)
    }

    #[pyo3(signature = (vtable_index = StrictUsizeArg::ENUMERATOR_NEXT_SLOT))]
    fn enumerator_next_hresult(&self, vtable_index: StrictUsizeArg) -> Self {
        let mut next = self.clone();
        next.native = next
            .native
            .preserve_enumerator_next_hresult_at(vtable_index.0);
        next.return_meta = SigReturnMeta::EnumeratorNextHResult;
        next
    }

    fn capture_dispatch_invoke_hresult(&self) -> Self {
        let mut next = self.clone();
        next.native = next.native.capture_dispatch_invoke_hresult();
        next.return_meta = SigReturnMeta::DispatchInvokeHResult;
        next
    }

    fn canonical_format_etc_result(
        &self,
        input_param_index: &Bound<'_, PyAny>,
        output_param_index: &Bound<'_, PyAny>,
    ) -> PyResult<Self> {
        let input = parse_usize(input_param_index, "input_param_index")?;
        let output = parse_usize(output_param_index, "output_param_index")?;
        let mut next = self.clone();
        next.native = next.native.canonical_format_etc_result(input, output);
        next.has_canonical_format_etc = true;
        Ok(next)
    }

    fn with_context_effect(&self, descriptor: &str) -> PyResult<Self> {
        let effect = parse_context_effect(descriptor)?;
        let mut next = self.clone();
        next.native = next.native.with_context_effect(effect);
        next.has_context_effect = true;
        Ok(next)
    }

    fn void_return(&self) -> Self {
        let mut next = self.clone();
        next.native = next.native.returns_void();
        next.return_meta = SigReturnMeta::Void;
        next
    }

    fn direct(&self, ret_type: &DynComType) -> PyResult<Self> {
        let mut next = self.clone();
        match &ret_type.inner {
            None => {
                next.native = next.native.returns_void();
                next.return_meta = SigReturnMeta::Void;
                Ok(next)
            }
            Some(typ) if ret_type.supports_direct_return => {
                next.native = next.native.returns(typ.clone());
                next.return_meta =
                    SigReturnMeta::Direct(ret_type.output_contract, ret_type.scalar_kind);
                Ok(next)
            }
            Some(_) => Err(PyValueError::new_err(format!(
                "DynComType.{}() is not supported as a direct native return type",
                ret_type.kind_name
            ))),
        }
    }
}

#[pyclass(frozen, module = "dynwinrt.com.abi")]
pub struct DynComInterface {
    inner: dynwinrt::com::Interface,
    method_meta: Arc<RwLock<BTreeMap<usize, MethodContractMeta>>>,
}

impl DynComInterface {
    pub(crate) fn inner(&self) -> &dynwinrt::com::Interface {
        &self.inner
    }

    #[cfg(test)]
    pub(crate) fn register_iunknown_for_test(name: &str, iid: windows::core::GUID) -> Self {
        Self {
            inner: dynwinrt::com::register_interface(
                &TABLE,
                name,
                iid,
                dynwinrt::com::InterfaceBase::IUnknown,
            ),
            method_meta: Arc::new(RwLock::new(BTreeMap::new())),
        }
    }

    #[cfg(test)]
    pub(crate) fn add_method_at_for_test(
        &self,
        slot: usize,
        name: &str,
        sig: &DynComMethodSig,
    ) -> Self {
        let meta = sig.contract_meta();
        let mut meta_map = self
            .method_meta
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let inner = self
            .inner
            .clone()
            .add_method_at(slot, name, sig.to_native_signature())
            .expect("add_method_at_for_test");
        meta_map.insert(slot, meta);
        drop(meta_map);
        Self {
            inner,
            method_meta: Arc::clone(&self.method_meta),
        }
    }

    #[cfg(test)]
    pub(crate) fn method_for_test(&self, slot: usize) -> DynComMethodHandle {
        let meta_map = self
            .method_meta
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let handle = self.inner.method(slot).expect("method_for_test");
        let meta = meta_map.get(&slot).cloned().unwrap_or_default();
        drop(meta_map);
        DynComMethodHandle {
            inner: handle,
            output_contracts: meta.output_contracts,
            input_requires_exclusive: meta.input_requires_exclusive,
            fast_contract: meta.fast_contract,
        }
    }
}

#[cfg(test)]
impl DynComMethodSig {
    pub(crate) fn new_for_test() -> Self {
        Self::new()
    }

    pub(crate) fn add_in_for_test(&self, typ: &DynComType) -> Self {
        self.add_in(typ).expect("add_in_for_test")
    }
}

#[pymethods]
impl DynComInterface {
    #[new]
    #[pyo3(signature = (name, iid, *, inspectable=false))]
    fn new(name: String, iid: &Bound<'_, PyAny>, inspectable: bool) -> PyResult<Self> {
        let guid = parse_guid(iid, "iid")?;
        let base = if inspectable {
            dynwinrt::com::InterfaceBase::IInspectable
        } else {
            dynwinrt::com::InterfaceBase::IUnknown
        };
        Ok(Self {
            inner: dynwinrt::com::register_interface(&TABLE, &name, guid, base),
            method_meta: Arc::new(RwLock::new(BTreeMap::new())),
        })
    }

    #[staticmethod]
    fn register_iunknown(name: String, iid: &Bound<'_, PyAny>) -> PyResult<Self> {
        let guid = parse_guid(iid, "iid")?;
        Ok(Self {
            inner: dynwinrt::com::register_interface(
                &TABLE,
                &name,
                guid,
                dynwinrt::com::InterfaceBase::IUnknown,
            ),
            method_meta: Arc::new(RwLock::new(BTreeMap::new())),
        })
    }

    #[staticmethod]
    fn register_iinspectable(name: String, iid: &Bound<'_, PyAny>) -> PyResult<Self> {
        let guid = parse_guid(iid, "iid")?;
        Ok(Self {
            inner: dynwinrt::com::register_interface(
                &TABLE,
                &name,
                guid,
                dynwinrt::com::InterfaceBase::IInspectable,
            ),
            method_meta: Arc::new(RwLock::new(BTreeMap::new())),
        })
    }

    #[getter]
    fn name(&self) -> String {
        self.inner.name().to_owned()
    }

    #[getter]
    fn iid(&self) -> WinGUID {
        WinGUID(self.inner.iid())
    }

    fn add_base_interface(&self, iid: &Bound<'_, PyAny>) -> PyResult<Self> {
        let guid = parse_guid(iid, "iid")?;
        let inner = self
            .inner
            .clone()
            .add_base_interface(guid)
            .map_err(map_com_error)?;
        Ok(Self {
            inner,
            method_meta: Arc::clone(&self.method_meta),
        })
    }

    fn add_method_at(
        &self,
        vtable_index: &Bound<'_, PyAny>,
        name: String,
        sig: &DynComMethodSig,
    ) -> PyResult<Self> {
        let slot = parse_usize(vtable_index, "vtable_index")?;
        let meta = sig.contract_meta();
        let mut meta_map = self
            .method_meta
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let inner = self
            .inner
            .clone()
            .add_method_at(slot, &name, sig.to_native_signature())
            .map_err(map_com_error)?;
        meta_map.insert(slot, meta);
        drop(meta_map);
        Ok(Self {
            inner,
            method_meta: Arc::clone(&self.method_meta),
        })
    }

    fn method(&self, vtable_index: &Bound<'_, PyAny>) -> PyResult<DynComMethodHandle> {
        let slot = parse_usize(vtable_index, "vtable_index")?;
        let meta_map = self
            .method_meta
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let handle = self.inner.method(slot).ok_or_else(|| {
            PyRuntimeError::new_err(format!("No COM method at vtable index {slot}"))
        })?;
        let meta = meta_map.get(&slot).cloned().unwrap_or_default();
        drop(meta_map);
        Ok(DynComMethodHandle {
            inner: handle,
            output_contracts: meta.output_contracts,
            input_requires_exclusive: meta.input_requires_exclusive,
            fast_contract: meta.fast_contract,
        })
    }

    fn __repr__(&self) -> String {
        format!(
            "DynComInterface(name={:?}, iid={:?})",
            self.inner.name(),
            self.inner.iid()
        )
    }
}

#[pyclass(frozen, module = "dynwinrt.com.abi")]
pub struct DynComMethodHandle {
    inner: dynwinrt::com::MethodHandle,
    output_contracts: Arc<[PyOutputContract]>,
    input_requires_exclusive: Arc<[bool]>,
    fast_contract: Option<ComFastCallContract>,
}

/// Stack-allocated carrier for up to 3 pure scalar COM arguments so fast-path
/// calls cross `detach_native` with zero `Vec` or `DynComValue` heap allocations.
struct FastScalarArgs {
    len: u8,
    a0: Option<dynwinrt::WinRTValue>,
    a1: Option<dynwinrt::WinRTValue>,
    a2: Option<dynwinrt::WinRTValue>,
}

impl FastScalarArgs {
    const fn empty() -> Self {
        Self {
            len: 0,
            a0: None,
            a1: None,
            a2: None,
        }
    }

    const fn one(a0: dynwinrt::WinRTValue) -> Self {
        Self {
            len: 1,
            a0: Some(a0),
            a1: None,
            a2: None,
        }
    }

    const fn two(a0: dynwinrt::WinRTValue, a1: dynwinrt::WinRTValue) -> Self {
        Self {
            len: 2,
            a0: Some(a0),
            a1: Some(a1),
            a2: None,
        }
    }

    const fn three(
        a0: dynwinrt::WinRTValue,
        a1: dynwinrt::WinRTValue,
        a2: dynwinrt::WinRTValue,
    ) -> Self {
        Self {
            len: 3,
            a0: Some(a0),
            a1: Some(a1),
            a2: Some(a2),
        }
    }
}

// Safety: holds only pure scalar `WinRTValue` variants (numeric, bool, HRESULT,
// or borrowed pointer bits), never Python objects or owned COM interfaces, and
// executes synchronously on the calling OS thread.
unsafe impl SameThreadNative for FastScalarArgs {}

fn output_requires_post_publish_cleanup(
    value: &dynwinrt::com::Value,
    kind: dynwinrt::com::PointerOutputKind,
    has_com: bool,
    slot: &Option<OwnedContextSlot>,
) -> bool {
    has_com
        || slot.is_some()
        || matches!(
            (value, kind),
            (
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ptr)),
                dynwinrt::com::PointerOutputKind::Com,
            ) if !ptr.is_null()
        )
}

fn dynwinrt_to_windows_result(res: dynwinrt::Result<()>) -> windows::core::Result<()> {
    res.map_err(|err| match err {
        dynwinrt::Error::WindowsError(win_err) => win_err,
        other => {
            windows::core::Error::new(windows::Win32::Foundation::E_INVALIDARG, other.message())
        }
    })
}

/// Holds all pinned COM invocation inputs, context slots, and leases so both
/// normal completion and early argument-preparation errors drop `pinned_args`
/// and context slots BEFORE `arg_pins` and `receiver_pin`, always off-GIL.
struct DetachedInvokeCleanup {
    pinned_args: Vec<PinnedComArg>,
    arg_slots: Vec<OwnedContextSlot>,
    receiver_slot: Option<OwnedContextSlot>,
    arg_pins: Vec<ComInvocationPin>,
    receiver_pin: Option<ComInvocationPin>,
}

// Safety: holds only pure native COM/WinRT values, thread-checked context slots,
// and invocation leases; never touches Python objects and executes synchronously
// on the same OS thread.
unsafe impl SameThreadNative for DetachedInvokeCleanup {}

impl DetachedInvokeCleanup {
    fn release(self) {
        drop(self.pinned_args);
        for slot in self.arg_slots {
            slot.release_while_pinned();
        }
        if let Some(slot) = self.receiver_slot {
            slot.release_while_pinned();
        }
        drop(self.arg_pins);
        drop(self.receiver_pin);
    }
}

impl DynComMethodHandle {
    fn prepare_invoke_cleanup(
        &self,
        py: Python<'_>,
        receiver: &Bound<'_, DynComValue>,
        args: Option<&Bound<'_, PyAny>>,
        operation: &str,
    ) -> PyResult<(*mut c_void, DetachedInvokeCleanup)> {
        drain_foreign_com_drops(Some(py));
        let (raw_obj, receiver_pin, receiver_slot) =
            receiver.get().pin_receiver_with_context(operation)?;
        let mut pinned_args = Vec::new();
        let mut arg_slots = Vec::new();
        let mut arg_pins = Vec::new();
        let prepare_res: PyResult<()> = (|| {
            if let Some(args) = args {
                let seq = args.cast::<PySequence>().map_err(|_| {
                    PyTypeError::new_err(format!(
                        "{operation} args must be a sequence of DynComValue"
                    ))
                })?;
                let len = seq.len()?;
                pinned_args.reserve(len);
                arg_pins.reserve(len);
                for index in 0..len {
                    let item = seq.get_item(index)?;
                    let com_arg = item.cast::<DynComValue>().map_err(|_| {
                        PyTypeError::new_err(format!(
                            "{operation} argument {index} must be a DynComValue, not {}",
                            item.get_type()
                                .name()
                                .map_or_else(|_| "unknown".to_string(), |n| n.to_string())
                        ))
                    })?;
                    let exclusive_hint = self
                        .input_requires_exclusive
                        .get(index)
                        .copied()
                        .unwrap_or(false);
                    let (pinned_val, pin, slots) = com_arg
                        .get()
                        .pin_argument_with_mode(operation, exclusive_hint)?;
                    pinned_args.push(pinned_val);
                    arg_pins.push(pin);
                    arg_slots.extend(slots);
                }
            }
            if !receiver_slot.factory_origin
                && arg_slots.iter().any(|slot| slot.subsystem.is_some())
            {
                return Err(PyValueError::new_err(format!(
                    "{operation}: cannot transfer a subsystem-dependent COM reference to a receiver without subsystem retention from a direct factory call"
                )));
            }
            Ok(())
        })();
        let cleanup = DetachedInvokeCleanup {
            pinned_args,
            arg_slots,
            receiver_slot: Some(receiver_slot),
            arg_pins,
            receiver_pin: Some(receiver_pin),
        };
        if let Err(err) = prepare_res {
            detach_native(py, cleanup, DetachedInvokeCleanup::release);
            return Err(err);
        }
        Ok((raw_obj, cleanup))
    }

    pub(crate) fn invoke_all_tracked_impl(
        &self,
        py: Python<'_>,
        receiver: &Bound<'_, DynComValue>,
        args: Option<&Bound<'_, PyAny>>,
        dispatch_state: Arc<AtomicU8>,
    ) -> PyResult<Vec<DynComValue>> {
        self.invoke_common_inner(
            py,
            receiver,
            args,
            "DynComRaw._invoke_all_tracked()",
            Some(dispatch_state),
        )
    }

    fn invoke_common(
        &self,
        py: Python<'_>,
        receiver: &Bound<'_, DynComValue>,
        args: Option<&Bound<'_, PyAny>>,
        operation: &str,
    ) -> PyResult<Vec<DynComValue>> {
        self.invoke_common_inner(py, receiver, args, operation, None)
    }

    fn invoke_common_inner(
        &self,
        py: Python<'_>,
        receiver: &Bound<'_, DynComValue>,
        args: Option<&Bound<'_, PyAny>>,
        operation: &str,
        dispatch_state: Option<Arc<AtomicU8>>,
    ) -> PyResult<Vec<DynComValue>> {
        let (raw_obj, cleanup) = self.prepare_invoke_cleanup(py, receiver, args, operation)?;
        let _flush = self
            .inner
            .has_context_effect()
            .then(DeferredTerminalFlushGuard::new);
        let method = &self.inner;
        let (raw_results, cleanup) = detach_native(
            py,
            (
                method,
                RawComPtr(raw_obj),
                cleanup,
                NativeSend(dispatch_state),
            ),
            move |(method, raw_obj, mut cleanup, NativeSend(dispatch_state))| {
                // Keep `native_args` alive until after `DetachedComError::capture_off_gil`
                // so releasing COM arguments on error cannot clobber TLS `IErrorInfo`.
                let mut native_args: Vec<dynwinrt::com::Value> = Vec::new();
                let res: dynwinrt::Result<
                    Vec<(
                        dynwinrt::com::Value,
                        dynwinrt::com::PointerOutputKind,
                        Option<OwnedContextSlot>,
                    )>,
                > = (|| {
                    ensure_slots_idle_off_gil(&cleanup.arg_slots)?;
                    let receiver_slot = cleanup
                        .receiver_slot
                        .as_ref()
                        .ok_or_else(|| borrowed_invalid_argument("Missing receiver context"))?;
                    let borrowed_view = unsafe { IUnknown::from_raw_borrowed(&raw_obj.0) }
                        .ok_or_else(|| {
                            dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(
                                E_POINTER,
                            ))
                        })?;
                    if method.has_context_effect() {
                        let context =
                            receiver_slot.get_or_create_identity_off_gil(borrowed_view)?;
                        native_args = cleanup
                            .pinned_args
                            .drain(..)
                            .map(|arg| match arg {
                                PinnedComArg::Owned(v) => v,
                                PinnedComArg::Shared(arc) => arc.0.clone(),
                            })
                            .collect();
                        // Revalidate owner and idle state after argument cloning (COM AddRef
                        // can synchronously reenter), and revalidate owner at the vtable
                        // admission boundary after Transaction::enter and native arg prep.
                        receiver_slot.ensure_tracked_idle_off_gil(borrowed_view)?;
                        let managed = unsafe {
                            dynwinrt::com::borrowed::invoke_managed_guarded(
                                method,
                                &context,
                                borrowed_view,
                                native_args.as_slice(),
                                || {
                                    dynwinrt_to_windows_result(
                                        receiver_slot.verify_owner_native(),
                                    )?;
                                    if let Some(ref state) = dispatch_state {
                                        let _ = state.compare_exchange(
                                            DISPATCH_STATE_IN_FLIGHT,
                                            DISPATCH_STATE_ENTERED,
                                            Ordering::AcqRel,
                                            Ordering::Acquire,
                                        );
                                    }
                                    Ok(())
                                },
                            )
                        }?;
                        let owner = ComOwner::current();
                        let output_context = managed.output_context;
                        let mut out = Vec::with_capacity(managed.values.len());
                        let mut iter = managed.values.into_iter();
                        let attach_res: dynwinrt::Result<()> = (|| {
                            for (value, kind) in iter.by_ref() {
                                let retained_slot = if let Some(ref ctx) = output_context {
                                    match (&value, kind) {
                                        (
                                            dynwinrt::com::Value::WinRt(
                                                dynwinrt::WinRTValue::Object(obj),
                                            ),
                                            _,
                                        ) => {
                                            let slot =
                                                OwnedContextSlot::for_object_off_gil(obj, owner);
                                            slot.retain_identity_off_gil(ctx.clone())?;
                                            Some(slot)
                                        }
                                        (
                                            dynwinrt::com::Value::WinRt(
                                                dynwinrt::WinRTValue::RawPtr(ptr),
                                            ),
                                            dynwinrt::com::PointerOutputKind::Com,
                                        ) if !ptr.is_null() => {
                                            let borrowed =
                                                unsafe { IUnknown::from_raw_borrowed(ptr) }
                                                    .ok_or_else(|| {
                                                        borrowed_invalid_argument(
                                                            "COM context output is null",
                                                        )
                                                    })?;
                                            let slot = OwnedContextSlot::for_object_off_gil(
                                                borrowed, owner,
                                            );
                                            if let Err(err) =
                                                slot.retain_identity_off_gil(ctx.clone())
                                            {
                                                drop(unsafe { IUnknown::from_raw(*ptr) });
                                                return Err(err);
                                            }
                                            Some(slot)
                                        }
                                        _ => None,
                                    }
                                } else {
                                    None
                                };
                                out.push((value, kind, retained_slot));
                            }
                            Ok(())
                        })();
                        drop(output_context);
                        drop(context);
                        if let Err(err) = attach_res {
                            for (value, kind) in iter {
                                if let (
                                    dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ptr)),
                                    dynwinrt::com::PointerOutputKind::Com,
                                ) = (value, kind)
                                    && !ptr.is_null()
                                {
                                    drop(unsafe { IUnknown::from_raw(ptr) });
                                }
                            }
                            for (value, kind, _) in out {
                                if let (
                                    dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ptr)),
                                    dynwinrt::com::PointerOutputKind::Com,
                                ) = (value, kind)
                                    && !ptr.is_null()
                                {
                                    drop(unsafe { IUnknown::from_raw(ptr) });
                                }
                            }
                            return Err(err);
                        }
                        Ok(out)
                    } else {
                        // Full late owner + idle verification before cloning arguments
                        // (after Python `Sequence` callbacks) AND again at the guarded
                        // vtable admission boundary after COM argument cloning / QI prep.
                        receiver_slot.ensure_tracked_idle_off_gil(borrowed_view)?;
                        native_args = cleanup
                            .pinned_args
                            .drain(..)
                            .map(|arg| match arg {
                                PinnedComArg::Owned(v) => v,
                                PinnedComArg::Shared(arc) => arc.0.clone(),
                            })
                            .collect();
                        let pairs = unsafe {
                            method.invoke_values_with_output_kinds_guarded(
                                raw_obj.0,
                                native_args.as_slice(),
                                || {
                                    dynwinrt_to_windows_result(
                                        receiver_slot.ensure_tracked_idle_off_gil(borrowed_view),
                                    )?;
                                    if let Some(ref state) = dispatch_state {
                                        let _ = state.compare_exchange(
                                            DISPATCH_STATE_IN_FLIGHT,
                                            DISPATCH_STATE_ENTERED,
                                            Ordering::AcqRel,
                                            Ordering::Acquire,
                                        );
                                    }
                                    Ok(())
                                },
                            )
                        }?;
                        let mut owner: Option<ComOwner> = None;
                        let mut out = Vec::with_capacity(pairs.len());
                        for (value, kind) in pairs {
                            let prebound_slot = match (&value, kind) {
                                (
                                    dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Object(obj)),
                                    _,
                                ) => {
                                    let current = *owner.get_or_insert_with(ComOwner::current);
                                    (current.apartment != ApartmentCategory::Uninitialized)
                                        .then(|| OwnedContextSlot::for_object_off_gil(obj, current))
                                }
                                (
                                    dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ptr)),
                                    dynwinrt::com::PointerOutputKind::Com,
                                ) if !ptr.is_null() => {
                                    let current = *owner.get_or_insert_with(ComOwner::current);
                                    if current.apartment != ApartmentCategory::Uninitialized {
                                        unsafe { IUnknown::from_raw_borrowed(ptr) }.map(
                                            |borrowed| {
                                                OwnedContextSlot::for_object_off_gil(
                                                    borrowed, current,
                                                )
                                            },
                                        )
                                    } else {
                                        None
                                    }
                                }
                                _ => None,
                            };
                            out.push((value, kind, prebound_slot));
                        }
                        Ok(out)
                    }
                })();
                // Capture COM error / TLS `IErrorInfo` and dispose `windows::core::Error`
                // strictly off-GIL BEFORE releasing `native_args` or `cleanup`.
                let classified = match res {
                    Ok(triples) => Ok(NativeSend(
                        triples
                            .into_iter()
                            .map(|(value, kind, slot)| {
                                let has_com = value_has_com_interfaces_off_gil(&value);
                                (value, kind, has_com, slot)
                            })
                            .collect::<Vec<_>>(),
                    )),
                    Err(err) => Err(DetachedComError::capture_off_gil(err)),
                };
                drop(native_args);
                // Keep `receiver_pin` and `arg_pins` alive across Python publication only
                // when outputs need apartment registration / context slots or on context-effect
                // successes. Errors and pure-value calls release `cleanup` right here in a
                // single `detach_native`.
                let keep_cleanup = match &classified {
                    Ok(quads) => {
                        method.has_context_effect()
                            || quads.0.iter().any(|(value, kind, has_com, slot)| {
                                output_requires_post_publish_cleanup(value, *kind, *has_com, slot)
                            })
                    }
                    Err(_) => false,
                };
                let remaining_cleanup = if keep_cleanup {
                    Some(cleanup)
                } else {
                    cleanup.release();
                    None
                };
                (classified, remaining_cleanup)
            },
        );
        let published = match raw_results {
            Ok(quads) => DynComValue::from_invoke_outputs_detached(
                py,
                quads.0,
                &self.output_contracts,
                cleanup
                    .as_ref()
                    .and_then(|c| c.receiver_slot.as_ref())
                    .and_then(|slot| slot.subsystem.as_ref()),
            ),
            Err(err) => Err(err.into_py_err()),
        };
        if let Some(cleanup) = cleanup {
            detach_native(py, cleanup, DetachedInvokeCleanup::release);
        }
        published
    }

    fn require_fast_contract(&self, operation: &str) -> PyResult<ComFastCallContract> {
        if self.inner.has_context_effect() {
            return Err(PyValueError::new_err(format!(
                "{operation} does not support COM methods with borrowed-storage context effects; use invoke()"
            )));
        }
        self.fast_contract.ok_or_else(|| {
            PyValueError::new_err(format!(
                "{operation} requires a pure scalar/HRESULT COM method signature; use invoke()"
            ))
        })
    }

    /// Execute a validated pure-scalar COM fast path in a single `detach_native`.
    ///
    /// # Precondition
    /// Callers MUST finish all Python argument conversions (`SupportsIndex`,
    /// `f64`, `bool`, etc.) BEFORE calling `invoke_fast_raw`, so zero Python
    /// code runs between `pin_receiver_with_context()` and `detach_native()`.
    fn invoke_fast_raw(
        &self,
        py: Python<'_>,
        receiver: &Bound<'_, DynComValue>,
        args: FastScalarArgs,
        expected_output: Option<ComScalarKind>,
        operation: &str,
    ) -> PyResult<Option<dynwinrt::WinRTValue>> {
        drain_foreign_com_drops(Some(py));
        let (raw_obj, receiver_pin, receiver_slot) =
            receiver.get().pin_receiver_with_context(operation)?;
        let method = &self.inner;
        let result = detach_native(
            py,
            (
                method,
                (RawComPtr(raw_obj), receiver_pin, receiver_slot),
                args,
            ),
            move |(method, (raw_obj, receiver_pin, receiver_slot), args)| {
                let res: Result<Option<dynwinrt::WinRTValue>, DetachedComError> = (|| {
                    let borrowed_view = unsafe { IUnknown::from_raw_borrowed(&raw_obj.0) }
                        .ok_or_else(|| {
                            dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(
                                E_POINTER,
                            ))
                        })?;
                    receiver_slot.ensure_tracked_idle_off_gil_verified(borrowed_view)?;
                    let mut pairs = match args.len {
                        0 => unsafe { method.invoke_values_with_output_kinds(raw_obj.0, &[]) }?,
                        1 => {
                            let native = [dynwinrt::com::Value::WinRt(args.a0.unwrap())];
                            unsafe { method.invoke_values_with_output_kinds(raw_obj.0, &native) }?
                        }
                        2 => {
                            let native = [
                                dynwinrt::com::Value::WinRt(args.a0.unwrap()),
                                dynwinrt::com::Value::WinRt(args.a1.unwrap()),
                            ];
                            unsafe { method.invoke_values_with_output_kinds(raw_obj.0, &native) }?
                        }
                        3 => {
                            let native = [
                                dynwinrt::com::Value::WinRt(args.a0.unwrap()),
                                dynwinrt::com::Value::WinRt(args.a1.unwrap()),
                                dynwinrt::com::Value::WinRt(args.a2.unwrap()),
                            ];
                            unsafe { method.invoke_values_with_output_kinds(raw_obj.0, &native) }?
                        }
                        _ => unreachable!("FastScalarArgs supports at most 3 inputs"),
                    };
                    match (expected_output, pairs.len()) {
                        (None, 0) => Ok(None),
                        (Some(expected_kind), 1) => {
                            let (value, kind) = pairs.pop().unwrap();
                            let kind_ok = match expected_kind {
                                ComScalarKind::Handle => matches!(
                                    kind,
                                    dynwinrt::com::PointerOutputKind::Unclassified
                                        | dynwinrt::com::PointerOutputKind::None
                                ),
                                _ => matches!(kind, dynwinrt::com::PointerOutputKind::None),
                            };
                            match (value, kind_ok) {
                                (dynwinrt::com::Value::WinRt(v), true) => Ok(Some(v)),
                                _ => Err(borrowed_invalid_argument(
                                    "COM scalar fast path received unexpected non-scalar output",
                                )),
                            }
                        }
                        (_, actual) => Err(borrowed_invalid_argument(format!(
                            "COM scalar fast path result count mismatch: received {actual} output(s)"
                        ))),
                    }
                })()
                .map_err(DetachedComError::capture_off_gil);
                // Drop context slot before receiver pin while still off-GIL in this single
                // detach, strictly AFTER `DetachedComError::capture_off_gil` has consumed
                // TLS `IErrorInfo` and disposed any `windows::core::Error`.
                receiver_slot.release_while_pinned();
                drop(receiver_pin);
                res
            },
        );
        result.map_err(DetachedComError::into_py_err)
    }

    fn require_getter(
        &self,
        expected: ComScalarKind,
        operation: &str,
    ) -> PyResult<ComFastCallContract> {
        let contract = self.require_fast_contract(operation)?;
        let return_ok = matches!(
            contract.return_kind,
            FastReturnKind::HResult | FastReturnKind::Direct | FastReturnKind::Void
        );
        if return_ok && contract.input_len == 0 && contract.output == Some(expected) {
            Ok(contract)
        } else {
            Err(PyValueError::new_err(format!(
                "{operation} requires a 0-input, 1-output {expected:?} COM method (HResult/Direct/Void return)"
            )))
        }
    }

    fn require_setter_void(
        &self,
        expected: ComScalarKind,
        operation: &str,
    ) -> PyResult<ComFastCallContract> {
        let contract = self.require_fast_contract(operation)?;
        let return_ok = matches!(
            contract.return_kind,
            FastReturnKind::HResult | FastReturnKind::Void
        );
        if return_ok
            && contract.input_len == 1
            && contract.inputs[0] == Some(expected)
            && contract.output.is_none()
        {
            Ok(contract)
        } else {
            Err(PyValueError::new_err(format!(
                "{operation} requires a 1-input ({expected:?}), 0-output COM method (HResult/Void return)"
            )))
        }
    }

    fn require_scalar_1_to_1(
        &self,
        in_kind: ComScalarKind,
        out_kind: ComScalarKind,
        operation: &str,
    ) -> PyResult<ComFastCallContract> {
        let contract = self.require_fast_contract(operation)?;
        let return_ok = matches!(
            contract.return_kind,
            FastReturnKind::HResult | FastReturnKind::Direct | FastReturnKind::Void
        );
        if return_ok
            && contract.input_len == 1
            && contract.inputs[0] == Some(in_kind)
            && contract.output == Some(out_kind)
        {
            Ok(contract)
        } else {
            Err(PyValueError::new_err(format!(
                "{operation} requires a 1-input ({in_kind:?}), 1-output ({out_kind:?}) COM method (HResult/Direct/Void return)"
            )))
        }
    }
}

#[pymethods]
impl DynComMethodHandle {
    #[pyo3(signature = (receiver, args=None))]
    fn invoke(
        &self,
        py: Python<'_>,
        receiver: &Bound<'_, DynComValue>,
        args: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Option<DynComValue>> {
        if self.inner.result_count() > 1 {
            return Err(PyRuntimeError::new_err(
                "invoke() cannot discard multiple COM results; use invoke_all()",
            ));
        }
        let mut results = self.invoke_common(py, receiver, args, "DynComMethodHandle.invoke()")?;
        Ok(results.pop())
    }

    #[pyo3(signature = (receiver, args=None))]
    fn invoke_all(
        &self,
        py: Python<'_>,
        receiver: &Bound<'_, DynComValue>,
        args: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Vec<DynComValue>> {
        self.invoke_common(py, receiver, args, "DynComMethodHandle.invoke_all()")
    }

    #[pyo3(signature = (receiver, args=None))]
    fn invoke_dispatch(
        &self,
        py: Python<'_>,
        receiver: &Bound<'_, DynComValue>,
        args: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<DynComDispatchInvokeResult> {
        let (raw_obj, cleanup) = self.prepare_invoke_cleanup(
            py,
            receiver,
            args,
            "DynComMethodHandle.invoke_dispatch()",
        )?;
        let method = &self.inner;
        let (captured, cleanup) = detach_native(
            py,
            (method, RawComPtr(raw_obj), cleanup),
            move |(method, raw_obj, mut cleanup)| {
                let mut native_args: Vec<dynwinrt::com::Value> = Vec::new();
                let res = (|| {
                    ensure_slots_idle_off_gil(&cleanup.arg_slots)?;
                    let receiver_slot = cleanup
                        .receiver_slot
                        .as_ref()
                        .ok_or_else(|| borrowed_invalid_argument("Missing receiver context"))?;
                    let borrowed_view = unsafe { IUnknown::from_raw_borrowed(&raw_obj.0) }
                        .ok_or_else(|| {
                            dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(
                                E_POINTER,
                            ))
                        })?;
                    // Full late owner + idle verification before cloning arguments
                    // (after Python `Sequence` callbacks), immediately after cloning
                    // arguments, AND at the guarded vtable admission boundary.
                    receiver_slot.ensure_tracked_idle_off_gil(borrowed_view)?;
                    native_args = cleanup
                        .pinned_args
                        .drain(..)
                        .map(|arg| match arg {
                            PinnedComArg::Owned(v) => v,
                            PinnedComArg::Shared(arc) => arc.0.clone(),
                        })
                        .collect();
                    receiver_slot.ensure_tracked_idle_off_gil(borrowed_view)?;
                    unsafe {
                        method.invoke_dispatch_guarded(raw_obj.0, native_args.as_slice(), || {
                            dynwinrt_to_windows_result(
                                receiver_slot.ensure_tracked_idle_off_gil(borrowed_view),
                            )
                        })
                    }
                })();
                let classified = match res {
                    Ok(invoke_result) => {
                        let (hresult, result, excep_info, arg_err, finalization_error) =
                            invoke_result.into_parts();
                        // Capture nested identities before releasing the invocation pins.
                        let captured = match &result {
                            Some(var) => {
                                capture_variant_context_slots_off_gil(var, ComOwner::current())
                            }
                            None => Some(Vec::new()),
                        };
                        match captured {
                            Some(mut slots) => {
                                if let Some(receiver) = &cleanup.receiver_slot {
                                    for slot in &mut slots {
                                        slot.subsystem = receiver.subsystem.clone();
                                    }
                                }
                                Ok(NativeSend((
                                    hresult,
                                    result,
                                    slots,
                                    excep_info,
                                    arg_err,
                                    finalization_error.map(|e| e.message()),
                                )))
                            }
                            None => Err(DetachedComError::Runtime(
                                "Cannot verify COM dispatch result provenance".into(),
                            )),
                        }
                    }
                    Err(err) => Err(DetachedComError::capture_off_gil(err)),
                };
                drop(native_args);
                let keep_cleanup = match &classified {
                    Ok(NativeSend((_, _, slots, _, _, _))) => !slots.is_empty(),
                    Err(_) => false,
                };
                let remaining_cleanup = if keep_cleanup {
                    Some(cleanup)
                } else {
                    cleanup.release();
                    None
                };
                (classified, remaining_cleanup)
            },
        );
        let published = match captured {
            Ok(NativeSend((hresult, result, slots, excep_info, arg_err, finalization_error))) => {
                DynComDispatchInvokeResult::from_core(
                    hresult,
                    result,
                    slots,
                    excep_info,
                    arg_err,
                    finalization_error,
                )
            }
            Err(err) => Err(err.into_py_err()),
        };
        if let Some(cleanup) = cleanup {
            detach_native(py, cleanup, DetachedInvokeCleanup::release);
        }
        published
    }

    // -- Zero-list, zero-DynComValue scalar / HRESULT fast paths --

    fn invoke_void_hr(&self, py: Python<'_>, receiver: &Bound<'_, DynComValue>) -> PyResult<()> {
        let op = "DynComMethodHandle.invoke_void_hr()";
        let contract = self.require_fast_contract(op)?;
        if contract.return_kind != FastReturnKind::HResult
            || contract.input_len != 0
            || contract.output.is_some()
        {
            return Err(PyValueError::new_err(format!(
                "{op} requires a 0-input, 0-output HRESULT COM method"
            )));
        }
        let _ = self.invoke_fast_raw(py, receiver, FastScalarArgs::empty(), None, op)?;
        Ok(())
    }

    fn invoke_void(&self, py: Python<'_>, receiver: &Bound<'_, DynComValue>) -> PyResult<()> {
        let op = "DynComMethodHandle.invoke_void()";
        let contract = self.require_fast_contract(op)?;
        if contract.return_kind != FastReturnKind::Void
            || contract.input_len != 0
            || contract.output.is_some()
        {
            return Err(PyValueError::new_err(format!(
                "{op} requires a 0-input, 0-output void-return COM method"
            )));
        }
        let _ = self.invoke_fast_raw(py, receiver, FastScalarArgs::empty(), None, op)?;
        Ok(())
    }

    fn invoke_semantic_hr(
        &self,
        py: Python<'_>,
        receiver: &Bound<'_, DynComValue>,
    ) -> PyResult<i32> {
        let op = "DynComMethodHandle.invoke_semantic_hr()";
        let contract = self.require_fast_contract(op)?;
        if contract.return_kind != FastReturnKind::SemanticHResult
            || contract.input_len != 0
            || contract.output != Some(ComScalarKind::HResult)
        {
            return Err(PyValueError::new_err(format!(
                "{op} requires a 0-input, 0-out-param semantic_hresult() COM method"
            )));
        }
        match self.invoke_fast_raw(
            py,
            receiver,
            FastScalarArgs::empty(),
            Some(ComScalarKind::HResult),
            op,
        )? {
            Some(dynwinrt::WinRTValue::HResult(hr)) => Ok(hr.0),
            _ => Err(PyRuntimeError::new_err(format!(
                "{op} did not receive an HRESULT output"
            ))),
        }
    }

    fn get_bool(&self, py: Python<'_>, receiver: &Bound<'_, DynComValue>) -> PyResult<bool> {
        let op = "DynComMethodHandle.get_bool()";
        self.require_getter(ComScalarKind::Bool, op)?;
        match self.invoke_fast_raw(
            py,
            receiver,
            FastScalarArgs::empty(),
            Some(ComScalarKind::Bool),
            op,
        )? {
            Some(dynwinrt::WinRTValue::Bool(v)) => Ok(v),
            _ => Err(PyRuntimeError::new_err(format!(
                "{op} did not receive a bool output"
            ))),
        }
    }

    fn get_win32_bool(&self, py: Python<'_>, receiver: &Bound<'_, DynComValue>) -> PyResult<bool> {
        let op = "DynComMethodHandle.get_win32_bool()";
        self.require_getter(ComScalarKind::Win32Bool, op)?;
        match self.invoke_fast_raw(
            py,
            receiver,
            FastScalarArgs::empty(),
            Some(ComScalarKind::Win32Bool),
            op,
        )? {
            Some(dynwinrt::WinRTValue::I32(v)) => Ok(v != 0),
            _ => Err(PyRuntimeError::new_err(format!(
                "{op} did not receive a Win32 BOOL (i32) output"
            ))),
        }
    }

    fn get_u16(&self, py: Python<'_>, receiver: &Bound<'_, DynComValue>) -> PyResult<u16> {
        let op = "DynComMethodHandle.get_u16()";
        self.require_getter(ComScalarKind::U16, op)?;
        match self.invoke_fast_raw(
            py,
            receiver,
            FastScalarArgs::empty(),
            Some(ComScalarKind::U16),
            op,
        )? {
            Some(dynwinrt::WinRTValue::U16(v)) => Ok(v),
            _ => Err(PyRuntimeError::new_err(format!(
                "{op} did not receive a u16 output"
            ))),
        }
    }

    fn get_i32(&self, py: Python<'_>, receiver: &Bound<'_, DynComValue>) -> PyResult<i32> {
        let op = "DynComMethodHandle.get_i32()";
        self.require_getter(ComScalarKind::I32, op)?;
        match self.invoke_fast_raw(
            py,
            receiver,
            FastScalarArgs::empty(),
            Some(ComScalarKind::I32),
            op,
        )? {
            Some(dynwinrt::WinRTValue::I32(v)) => Ok(v),
            _ => Err(PyRuntimeError::new_err(format!(
                "{op} did not receive an i32 output"
            ))),
        }
    }

    fn get_u32(&self, py: Python<'_>, receiver: &Bound<'_, DynComValue>) -> PyResult<u32> {
        let op = "DynComMethodHandle.get_u32()";
        self.require_getter(ComScalarKind::U32, op)?;
        match self.invoke_fast_raw(
            py,
            receiver,
            FastScalarArgs::empty(),
            Some(ComScalarKind::U32),
            op,
        )? {
            Some(dynwinrt::WinRTValue::U32(v)) => Ok(v),
            _ => Err(PyRuntimeError::new_err(format!(
                "{op} did not receive a u32 output"
            ))),
        }
    }

    fn get_i64(&self, py: Python<'_>, receiver: &Bound<'_, DynComValue>) -> PyResult<i64> {
        let op = "DynComMethodHandle.get_i64()";
        self.require_getter(ComScalarKind::I64, op)?;
        match self.invoke_fast_raw(
            py,
            receiver,
            FastScalarArgs::empty(),
            Some(ComScalarKind::I64),
            op,
        )? {
            Some(dynwinrt::WinRTValue::I64(v)) => Ok(v),
            _ => Err(PyRuntimeError::new_err(format!(
                "{op} did not receive an i64 output"
            ))),
        }
    }

    fn get_u64(&self, py: Python<'_>, receiver: &Bound<'_, DynComValue>) -> PyResult<u64> {
        let op = "DynComMethodHandle.get_u64()";
        self.require_getter(ComScalarKind::U64, op)?;
        match self.invoke_fast_raw(
            py,
            receiver,
            FastScalarArgs::empty(),
            Some(ComScalarKind::U64),
            op,
        )? {
            Some(dynwinrt::WinRTValue::U64(v)) => Ok(v),
            _ => Err(PyRuntimeError::new_err(format!(
                "{op} did not receive a u64 output"
            ))),
        }
    }

    fn get_f32(&self, py: Python<'_>, receiver: &Bound<'_, DynComValue>) -> PyResult<f64> {
        let op = "DynComMethodHandle.get_f32()";
        self.require_getter(ComScalarKind::F32, op)?;
        match self.invoke_fast_raw(
            py,
            receiver,
            FastScalarArgs::empty(),
            Some(ComScalarKind::F32),
            op,
        )? {
            Some(dynwinrt::WinRTValue::F32(v)) => Ok(f64::from(v)),
            _ => Err(PyRuntimeError::new_err(format!(
                "{op} did not receive an f32 output"
            ))),
        }
    }

    fn get_f64(&self, py: Python<'_>, receiver: &Bound<'_, DynComValue>) -> PyResult<f64> {
        let op = "DynComMethodHandle.get_f64()";
        self.require_getter(ComScalarKind::F64, op)?;
        match self.invoke_fast_raw(
            py,
            receiver,
            FastScalarArgs::empty(),
            Some(ComScalarKind::F64),
            op,
        )? {
            Some(dynwinrt::WinRTValue::F64(v)) => Ok(v),
            _ => Err(PyRuntimeError::new_err(format!(
                "{op} did not receive an f64 output"
            ))),
        }
    }

    fn invoke_bool_void(
        &self,
        py: Python<'_>,
        receiver: &Bound<'_, DynComValue>,
        arg0: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let op = "DynComMethodHandle.invoke_bool_void()";
        self.require_setter_void(ComScalarKind::Bool, op)?;
        let v0 = dynwinrt::WinRTValue::Bool(parse_bool_strict(arg0, "arg0")?);
        let _ = self.invoke_fast_raw(py, receiver, FastScalarArgs::one(v0), None, op)?;
        Ok(())
    }

    fn invoke_win32_bool_void(
        &self,
        py: Python<'_>,
        receiver: &Bound<'_, DynComValue>,
        arg0: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let op = "DynComMethodHandle.invoke_win32_bool_void()";
        self.require_setter_void(ComScalarKind::Win32Bool, op)?;
        let v0 = dynwinrt::WinRTValue::I32(i32::from(parse_bool_strict(arg0, "arg0")?));
        let _ = self.invoke_fast_raw(py, receiver, FastScalarArgs::one(v0), None, op)?;
        Ok(())
    }

    fn invoke_u16_void(
        &self,
        py: Python<'_>,
        receiver: &Bound<'_, DynComValue>,
        arg0: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let op = "DynComMethodHandle.invoke_u16_void()";
        self.require_setter_void(ComScalarKind::U16, op)?;
        let v0 = dynwinrt::WinRTValue::U16(parse_u16(arg0, "arg0")?);
        let _ = self.invoke_fast_raw(py, receiver, FastScalarArgs::one(v0), None, op)?;
        Ok(())
    }

    fn invoke_i32_void(
        &self,
        py: Python<'_>,
        receiver: &Bound<'_, DynComValue>,
        arg0: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let op = "DynComMethodHandle.invoke_i32_void()";
        self.require_setter_void(ComScalarKind::I32, op)?;
        let v0 = dynwinrt::WinRTValue::I32(parse_i32(arg0, "arg0")?);
        let _ = self.invoke_fast_raw(py, receiver, FastScalarArgs::one(v0), None, op)?;
        Ok(())
    }

    fn invoke_u32_void(
        &self,
        py: Python<'_>,
        receiver: &Bound<'_, DynComValue>,
        arg0: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let op = "DynComMethodHandle.invoke_u32_void()";
        self.require_setter_void(ComScalarKind::U32, op)?;
        let v0 = dynwinrt::WinRTValue::U32(parse_u32(arg0, "arg0")?);
        let _ = self.invoke_fast_raw(py, receiver, FastScalarArgs::one(v0), None, op)?;
        Ok(())
    }

    fn invoke_i64_void(
        &self,
        py: Python<'_>,
        receiver: &Bound<'_, DynComValue>,
        arg0: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let op = "DynComMethodHandle.invoke_i64_void()";
        self.require_setter_void(ComScalarKind::I64, op)?;
        let v0 = dynwinrt::WinRTValue::I64(parse_i64(arg0, "arg0")?);
        let _ = self.invoke_fast_raw(py, receiver, FastScalarArgs::one(v0), None, op)?;
        Ok(())
    }

    fn invoke_u64_void(
        &self,
        py: Python<'_>,
        receiver: &Bound<'_, DynComValue>,
        arg0: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let op = "DynComMethodHandle.invoke_u64_void()";
        self.require_setter_void(ComScalarKind::U64, op)?;
        let v0 = dynwinrt::WinRTValue::U64(parse_u64(arg0, "arg0")?);
        let _ = self.invoke_fast_raw(py, receiver, FastScalarArgs::one(v0), None, op)?;
        Ok(())
    }

    fn invoke_f32_void(
        &self,
        py: Python<'_>,
        receiver: &Bound<'_, DynComValue>,
        arg0: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let op = "DynComMethodHandle.invoke_f32_void()";
        self.require_setter_void(ComScalarKind::F32, op)?;
        let v0 = dynwinrt::WinRTValue::F32(parse_f32_strict(arg0, "arg0")?);
        let _ = self.invoke_fast_raw(py, receiver, FastScalarArgs::one(v0), None, op)?;
        Ok(())
    }

    fn invoke_f64_void(
        &self,
        py: Python<'_>,
        receiver: &Bound<'_, DynComValue>,
        arg0: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let op = "DynComMethodHandle.invoke_f64_void()";
        self.require_setter_void(ComScalarKind::F64, op)?;
        let v0 = dynwinrt::WinRTValue::F64(parse_f64_strict(arg0, "arg0")?);
        let _ = self.invoke_fast_raw(py, receiver, FastScalarArgs::one(v0), None, op)?;
        Ok(())
    }

    fn invoke_handle_void(
        &self,
        py: Python<'_>,
        receiver: &Bound<'_, DynComValue>,
        arg0: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let op = "DynComMethodHandle.invoke_handle_void()";
        self.require_setter_void(ComScalarKind::Handle, op)?;
        let v0 = dynwinrt::WinRTValue::RawPtr(parse_handle(arg0, "arg0")? as *mut c_void);
        let _ = self.invoke_fast_raw(py, receiver, FastScalarArgs::one(v0), None, op)?;
        Ok(())
    }

    fn invoke_u32_to_u32(
        &self,
        py: Python<'_>,
        receiver: &Bound<'_, DynComValue>,
        arg0: &Bound<'_, PyAny>,
    ) -> PyResult<u32> {
        let op = "DynComMethodHandle.invoke_u32_to_u32()";
        self.require_scalar_1_to_1(ComScalarKind::U32, ComScalarKind::U32, op)?;
        let v0 = dynwinrt::WinRTValue::U32(parse_u32(arg0, "arg0")?);
        match self.invoke_fast_raw(
            py,
            receiver,
            FastScalarArgs::one(v0),
            Some(ComScalarKind::U32),
            op,
        )? {
            Some(dynwinrt::WinRTValue::U32(v)) => Ok(v),
            _ => Err(PyRuntimeError::new_err(format!(
                "{op} did not receive a u32 output"
            ))),
        }
    }

    fn invoke_u32_to_f32(
        &self,
        py: Python<'_>,
        receiver: &Bound<'_, DynComValue>,
        arg0: &Bound<'_, PyAny>,
    ) -> PyResult<f64> {
        let op = "DynComMethodHandle.invoke_u32_to_f32()";
        self.require_scalar_1_to_1(ComScalarKind::U32, ComScalarKind::F32, op)?;
        let v0 = dynwinrt::WinRTValue::U32(parse_u32(arg0, "arg0")?);
        match self.invoke_fast_raw(
            py,
            receiver,
            FastScalarArgs::one(v0),
            Some(ComScalarKind::F32),
            op,
        )? {
            Some(dynwinrt::WinRTValue::F32(v)) => Ok(f64::from(v)),
            _ => Err(PyRuntimeError::new_err(format!(
                "{op} did not receive an f32 output"
            ))),
        }
    }

    fn invoke_scalar1(
        &self,
        py: Python<'_>,
        receiver: &Bound<'_, DynComValue>,
        arg0: &Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let op = "DynComMethodHandle.invoke_scalar1()";
        let contract = self.require_fast_contract(op)?;
        if contract.input_len != 1 {
            return Err(PyValueError::new_err(format!(
                "{op} requires a 1-input scalar COM method (signature has {} inputs)",
                contract.input_len
            )));
        }
        let v0 = contract.inputs[0].unwrap().parse_input(arg0, "arg0")?;
        let raw =
            self.invoke_fast_raw(py, receiver, FastScalarArgs::one(v0), contract.output, op)?;
        match (contract.output, raw) {
            (None, None) => Ok(py.None()),
            (Some(out_kind), Some(v)) => out_kind.decode_output_py(py, v),
            _ => Err(PyRuntimeError::new_err(format!(
                "{op} received mismatched output presence"
            ))),
        }
    }

    fn invoke_scalar2(
        &self,
        py: Python<'_>,
        receiver: &Bound<'_, DynComValue>,
        arg0: &Bound<'_, PyAny>,
        arg1: &Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let op = "DynComMethodHandle.invoke_scalar2()";
        let contract = self.require_fast_contract(op)?;
        if contract.input_len != 2 {
            return Err(PyValueError::new_err(format!(
                "{op} requires a 2-input scalar COM method (signature has {} inputs)",
                contract.input_len
            )));
        }
        let v0 = contract.inputs[0].unwrap().parse_input(arg0, "arg0")?;
        let v1 = contract.inputs[1].unwrap().parse_input(arg1, "arg1")?;
        let raw = self.invoke_fast_raw(
            py,
            receiver,
            FastScalarArgs::two(v0, v1),
            contract.output,
            op,
        )?;
        match (contract.output, raw) {
            (None, None) => Ok(py.None()),
            (Some(out_kind), Some(v)) => out_kind.decode_output_py(py, v),
            _ => Err(PyRuntimeError::new_err(format!(
                "{op} received mismatched output presence"
            ))),
        }
    }

    fn invoke_scalar3(
        &self,
        py: Python<'_>,
        receiver: &Bound<'_, DynComValue>,
        arg0: &Bound<'_, PyAny>,
        arg1: &Bound<'_, PyAny>,
        arg2: &Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let op = "DynComMethodHandle.invoke_scalar3()";
        let contract = self.require_fast_contract(op)?;
        if contract.input_len != 3 {
            return Err(PyValueError::new_err(format!(
                "{op} requires a 3-input scalar COM method (signature has {} inputs)",
                contract.input_len
            )));
        }
        let v0 = contract.inputs[0].unwrap().parse_input(arg0, "arg0")?;
        let v1 = contract.inputs[1].unwrap().parse_input(arg1, "arg1")?;
        let v2 = contract.inputs[2].unwrap().parse_input(arg2, "arg2")?;
        let raw = self.invoke_fast_raw(
            py,
            receiver,
            FastScalarArgs::three(v0, v1, v2),
            contract.output,
            op,
        )?;
        match (contract.output, raw) {
            (None, None) => Ok(py.None()),
            (Some(out_kind), Some(v)) => out_kind.decode_output_py(py, v),
            _ => Err(PyRuntimeError::new_err(format!(
                "{op} received mismatched output presence"
            ))),
        }
    }
}

// ======================================================================
// WinRT <-> Classic COM bridge helpers
// ======================================================================

fn clone_com_receiver_detached(
    py: Python<'_>,
    com_val: &Bound<'_, DynComValue>,
    operation: &str,
) -> PyResult<(IUnknown, OwnedContextSlot)> {
    let (raw_ptr, pin, slot) = com_val.get().pin_receiver_with_context(operation)?;
    let pair = detach_native(py, (RawComPtr(raw_ptr), pin, slot), |(ptr, pin, slot)| {
        let res = (|| {
            let borrowed = unsafe { IUnknown::from_raw_borrowed(&ptr.0) }.ok_or_else(|| {
                dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(E_POINTER))
            })?;
            slot.ensure_tracked_idle_off_gil(borrowed)?;
            Ok::<NativeSend<(IUnknown, OwnedContextSlot)>, dynwinrt::Error>(NativeSend((
                borrowed.clone(),
                slot,
            )))
        })();
        drop(pin);
        res
    })
    .map_err(map_com_error)?
    .0;
    Ok(pair)
}

fn extract_iunknown_with_context(
    py: Python<'_>,
    value: &Bound<'_, PyAny>,
    operation: &str,
) -> PyResult<(IUnknown, Option<OwnedContextSlot>)> {
    if let Ok(com_val) = value.cast::<DynComValue>() {
        let (unk, slot) = clone_com_receiver_detached(py, com_val, operation)?;
        return Ok((unk, Some(slot)));
    }
    if let Ok(winrt_val) = value.cast::<DynWinRTValue>() {
        return winrt_val
            .get()
            .extract_com_iunknown_with_context(py, operation);
    }
    if let Some(inner) = value.getattr_opt("_obj")? {
        if let Ok(com_val) = inner.cast::<DynComValue>() {
            let (unk, slot) = clone_com_receiver_detached(py, com_val, operation)?;
            return Ok((unk, Some(slot)));
        }
        if let Ok(winrt_val) = inner.cast::<DynWinRTValue>() {
            return winrt_val
                .get()
                .extract_com_iunknown_with_context(py, operation);
        }
    }
    Err(PyTypeError::new_err(format!(
        "{operation} requires a managed DynComValue, DynWinRTValue, or generated wrapper, not {}",
        value.get_type().name()?
    )))
}

#[pyfunction]
fn from_winrt(py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<DynComValue> {
    if let Ok(winrt_val) = value.cast::<DynWinRTValue>() {
        let (unk, slot) = winrt_val
            .get()
            .extract_com_iunknown_with_context(py, "from_winrt()")?;
        return match slot {
            Some(slot) => DynComValue::from_com_object_with_slot(unk, slot),
            None => DynComValue::from_com_object(unk),
        };
    }
    if let Some(inner) = value.getattr_opt("_obj")?
        && let Ok(winrt_val) = inner.cast::<DynWinRTValue>()
    {
        let (unk, slot) = winrt_val
            .get()
            .extract_com_iunknown_with_context(py, "from_winrt()")?;
        return match slot {
            Some(slot) => DynComValue::from_com_object_with_slot(unk, slot),
            None => DynComValue::from_com_object(unk),
        };
    }
    Err(PyTypeError::new_err(format!(
        "from_winrt() requires a DynWinRTValue or generated WinRT wrapper, not {}",
        value.get_type().name()?
    )))
}

#[pyfunction]
fn to_winrt(py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<Py<DynWinRTValue>> {
    if let Ok(com_val) = value.cast::<DynComValue>() {
        return com_val.get().to_winrt_value_impl(py);
    }
    if let Some(inner) = value.getattr_opt("_obj")?
        && let Ok(com_val) = inner.cast::<DynComValue>()
    {
        return com_val.get().to_winrt_value_impl(py);
    }
    Err(PyTypeError::new_err(format!(
        "to_winrt() requires a DynComValue or generated COM wrapper, not {}",
        value.get_type().name()?
    )))
}

// ======================================================================
// F01 PyCapsule Interop (to_capsule / from_capsule)
// ======================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CapsuleState {
    Live,
    Adopting,
    Consumed,
}

struct CapsuleInner {
    state: CapsuleState,
    borrows: usize,
    raw_unk: usize,
    context_slot: Option<OwnedContextSlot>,
    /// Non-owning pointer to the live PyCapsuleObject, valid ONLY while
    /// `com_capsule_destructor` has not begun and adoption has not detached
    /// context. Always accessed under `CAPSULE_REGISTRY` -> `ctx.inner`.
    capsule_obj: usize,
    tracked: bool,
}

struct ComCapsuleContext {
    owner: ComOwner,
    foreign_drops: Option<Arc<ForeignComDropQueue>>,
    inner: Mutex<CapsuleInner>,
    /// Owns the backing C-string when the caller supplied a non-default capsule name.
    _owned_name: Option<CString>,
}

// Safety: all access to raw_unk checks owner thread/apartment, capsule_obj is
// always synchronized under CAPSULE_REGISTRY -> inner, and cross-thread drops
// route back to the owning thread via foreign_drops.
unsafe impl Send for ComCapsuleContext {}
unsafe impl Sync for ComCapsuleContext {}

fn track_capsule_if_in_apartment(ctx: &Arc<ComCapsuleContext>) -> bool {
    if total_managed_apartment_depth() == 0 {
        return false;
    }
    let pushed = COM_APARTMENT_CAPSULES
        .try_with(|list| {
            if let Ok(mut list) = list.try_borrow_mut() {
                if list.len() >= 256 {
                    list.retain(|weak| weak.strong_count() > 0);
                }
                list.push(Arc::downgrade(ctx));
                true
            } else {
                false
            }
        })
        .unwrap_or(false);
    if pushed {
        increment_tracked_handle(&ctx.foreign_drops);
    }
    pushed
}

fn drain_com_apartment_capsules(py: Python<'_>) -> PyResult<bool> {
    let batch = COM_APARTMENT_CAPSULES
        .try_with(|list| {
            list.try_borrow_mut()
                .map(|mut entries| std::mem::take(&mut *entries))
                .map_err(|_| {
                    PyRuntimeError::new_err(
                        "COM apartment capsule registry is already borrowed on this thread",
                    )
                })
        })
        .map_err(|_| {
            PyRuntimeError::new_err(
                "COM apartment capsule registry is unavailable during thread teardown",
            )
        })??;
    if batch.is_empty() {
        return Ok(false);
    }
    // Preflight: fail closed if any tracked capsule is mid-adoption or actively borrowed.
    for weak in &batch {
        if let Some(ctx) = weak.upgrade() {
            let _reg = CAPSULE_REGISTRY
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let guard = ctx
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.state == CapsuleState::Adopting || guard.borrows > 0 {
                drop(guard);
                drop(_reg);
                let _ = COM_APARTMENT_CAPSULES.try_with(|list| {
                    if let Ok(mut entries) = list.try_borrow_mut() {
                        entries.extend(batch);
                    }
                });
                return Err(PyRuntimeError::new_err(
                    "Cannot close ComApartment while a COM PyCapsule import or adoption is in flight",
                ));
            }
        }
    }
    let current = ComOwner::current();
    let mut drained_any = false;
    for weak in batch.into_iter().rev() {
        let Some(ctx) = weak.upgrade() else {
            continue;
        };
        let (raw_unk, context_slot, was_tracked) = {
            let _reg = CAPSULE_REGISTRY
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut guard = ctx
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.state != CapsuleState::Live {
                continue;
            }
            guard.state = CapsuleState::Consumed;
            let raw_unk = std::mem::replace(&mut guard.raw_unk, 0);
            let context_slot = guard.context_slot.take();
            let was_tracked = std::mem::replace(&mut guard.tracked, false);
            // Invalidate the public PyCapsule header pointer and name immediately so
            // C-API / ctypes callers cannot retrieve a dangling IUnknown*. Do NOT
            // clear destructor or context here: under free-threaded CPython,
            // capsule_dealloc may already be entering com_capsule_destructor, which
            // synchronizes on CAPSULE_REGISTRY -> ctx.inner and reclaims the Arc
            // (and keeps `_owned_name` valid until deallocation).
            //
            // Free-threaded caveat (CPython 3.14t/3.15t): CPython's
            // PyCapsule_SetPointer / PyCapsule_SetName write the PyCapsule header
            // fields non-atomically without an internal lock. All dynwinrt.com
            // callers serialize header inspection and mutation under
            // CAPSULE_REGISTRY; external C-API callers must not concurrently read
            // a capsule while it is being drained or adopted.
            if guard.capsule_obj != 0 {
                let cap_ptr = guard.capsule_obj as *mut ffi::PyObject;
                unsafe {
                    let _ = ffi::PyCapsule_SetPointer(cap_ptr, consumed_sentinel_ptr());
                    if !ffi::PyErr_Occurred().is_null() {
                        ffi::PyErr_Clear();
                    }
                    let _ = ffi::PyCapsule_SetName(cap_ptr, ADOPTED_CAPSULE_NAME_CSTR.as_ptr());
                    if !ffi::PyErr_Occurred().is_null() {
                        ffi::PyErr_Clear();
                    }
                }
            }
            (raw_unk, context_slot, was_tracked)
        };
        drained_any = true;
        if raw_unk != 0 || context_slot.is_some() {
            if ctx.owner == current {
                detach_native(
                    py,
                    (RawComPtr(raw_unk as *mut c_void), NativeSend(context_slot)),
                    |(ptr, slot)| {
                        if !ptr.0.is_null() {
                            drop(unsafe { IUnknown::from_raw(ptr.0) });
                        }
                        drop(slot);
                    },
                );
            } else {
                std::mem::forget(context_slot);
                log_unsafe_native_owner_drop();
            }
        }
        if was_tracked {
            decrement_tracked_handle(&ctx.foreign_drops);
        }
    }
    Ok(drained_any)
}

/// Save active Python exception across a C destructor and restore it on drop.
struct SavedPyErr {
    #[cfg(Py_3_12)]
    exc: *mut ffi::PyObject,
    #[cfg(not(Py_3_12))]
    ptype: *mut ffi::PyObject,
    #[cfg(not(Py_3_12))]
    pvalue: *mut ffi::PyObject,
    #[cfg(not(Py_3_12))]
    ptb: *mut ffi::PyObject,
}

impl SavedPyErr {
    unsafe fn save() -> Self {
        #[cfg(Py_3_12)]
        {
            Self {
                exc: unsafe { ffi::PyErr_GetRaisedException() },
            }
        }
        #[cfg(not(Py_3_12))]
        {
            let mut ptype = std::ptr::null_mut();
            let mut pvalue = std::ptr::null_mut();
            let mut ptb = std::ptr::null_mut();
            unsafe { ffi::PyErr_Fetch(&mut ptype, &mut pvalue, &mut ptb) };
            Self { ptype, pvalue, ptb }
        }
    }
}

impl Drop for SavedPyErr {
    fn drop(&mut self) {
        #[cfg(Py_3_12)]
        unsafe {
            ffi::PyErr_SetRaisedException(self.exc);
        }
        #[cfg(not(Py_3_12))]
        unsafe {
            ffi::PyErr_Restore(self.ptype, self.pvalue, self.ptb);
        }
    }
}

unsafe extern "C" fn com_capsule_destructor(capsule: *mut ffi::PyObject) {
    let _ = dynwinrt::diagnostics::catch_ffi_unwind(|| unsafe {
        if capsule.is_null() {
            return;
        }
        let _saved_err = SavedPyErr::save();
        let (ctx, raw_unk, context_slot, was_tracked) = {
            let _reg = CAPSULE_REGISTRY
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let ctx_ptr = ffi::PyCapsule_GetContext(capsule);
            if !ffi::PyErr_Occurred().is_null() {
                ffi::PyErr_Clear();
            }
            let _ = ffi::PyCapsule_SetContext(capsule, std::ptr::null_mut());
            if !ffi::PyErr_Occurred().is_null() {
                ffi::PyErr_Clear();
            }
            if ctx_ptr.is_null() {
                return;
            }
            let ctx = Arc::from_raw(ctx_ptr.cast::<ComCapsuleContext>());
            let mut guard = ctx
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.capsule_obj = 0;
            let (raw_unk, context_slot, was_tracked) = if guard.state == CapsuleState::Consumed {
                (
                    0,
                    guard.context_slot.take(),
                    std::mem::replace(&mut guard.tracked, false),
                )
            } else {
                guard.state = CapsuleState::Consumed;
                (
                    std::mem::replace(&mut guard.raw_unk, 0),
                    guard.context_slot.take(),
                    std::mem::replace(&mut guard.tracked, false),
                )
            };
            drop(guard);
            (ctx, raw_unk, context_slot, was_tracked)
        };
        if raw_unk != 0 {
            let raw_ptr = raw_unk as *mut c_void;
            if ctx.owner == ComOwner::current() {
                crate::com_automation::drop_detached_if_attached(NativeSend((
                    IUnknown::from_raw(raw_ptr),
                    context_slot,
                )));
                if was_tracked {
                    decrement_tracked_handle(&ctx.foreign_drops);
                }
            } else if thread::current().id() != ctx.owner.thread {
                enqueue_foreign_com_drop_with_slots(
                    &ctx.foreign_drops,
                    ctx.owner,
                    raw_ptr,
                    context_slot.into_iter().collect(),
                    was_tracked,
                );
            } else {
                std::mem::forget(context_slot);
                log_unsafe_native_owner_drop();
                if was_tracked {
                    decrement_tracked_handle(&ctx.foreign_drops);
                }
            }
        } else {
            if let Some(slot) = context_slot {
                if ctx.owner == ComOwner::current() {
                    crate::com_automation::drop_detached_if_attached(slot);
                } else if thread::current().id() != ctx.owner.thread {
                    enqueue_foreign_payload(
                        &ctx.foreign_drops,
                        ctx.owner,
                        ForeignDropPayload::ContextSlot(slot),
                        false,
                    );
                } else {
                    std::mem::forget(slot);
                    log_unsafe_native_owner_drop();
                }
            }
            if was_tracked {
                decrement_tracked_handle(&ctx.foreign_drops);
            }
        }
        drop(ctx);
    });
}

fn validate_capsule_name_str(name: &str) -> PyResult<&str> {
    if name.is_empty() {
        return Err(PyValueError::new_err("capsule name must not be empty"));
    }
    if name.contains('\0') {
        return Err(PyValueError::new_err(
            "capsule name must not contain embedded NUL characters",
        ));
    }
    if name == ADOPTED_CAPSULE_NAME {
        return Err(PyValueError::new_err(format!(
            "capsule name {ADOPTED_CAPSULE_NAME:?} is reserved for consumed capsules"
        )));
    }
    Ok(name)
}

/// Mark a `dynwinrt.com`-created PyCapsule as consumed without detaching its
/// `ComCapsuleContext` or `com_capsule_destructor`. Retaining the context until
/// `capsule_dealloc` satisfies CPython's requirement that any custom capsule
/// name buffer (`_owned_name`) outlives the capsule object and prevents UAFs
/// against cached `PyCapsule_GetName()` pointers or concurrent `repr(cap)` on
/// free-threaded builds.
fn mark_our_capsule_consumed_unlocked(
    py: Python<'_>,
    capsule_ptr: *mut ffi::PyObject,
) -> PyResult<()> {
    if unsafe { ffi::PyCapsule_SetPointer(capsule_ptr, consumed_sentinel_ptr()) } != 0 {
        return Err(PyErr::fetch(py));
    }
    if unsafe { ffi::PyCapsule_SetName(capsule_ptr, ADOPTED_CAPSULE_NAME_CSTR.as_ptr()) } != 0 {
        return Err(PyErr::fetch(py));
    }
    Ok(())
}

/// Mark a foreign PyCapsule as consumed, clearing its destructor so the
/// original producer cannot double-release the adopted COM interface.
fn mark_foreign_capsule_consumed_unlocked(
    py: Python<'_>,
    capsule_ptr: *mut ffi::PyObject,
) -> PyResult<()> {
    if unsafe { ffi::PyCapsule_SetPointer(capsule_ptr, consumed_sentinel_ptr()) } != 0 {
        return Err(PyErr::fetch(py));
    }
    if unsafe { ffi::PyCapsule_SetName(capsule_ptr, ADOPTED_CAPSULE_NAME_CSTR.as_ptr()) } != 0 {
        return Err(PyErr::fetch(py));
    }
    if unsafe { ffi::PyCapsule_SetDestructor(capsule_ptr, None) } != 0 {
        return Err(PyErr::fetch(py));
    }
    Ok(())
}

#[pyfunction]
#[pyo3(signature = (value, name = "dynwinrt.com.IUnknown"))]
fn to_capsule<'py>(
    py: Python<'py>,
    value: &Bound<'py, PyAny>,
    name: &str,
) -> PyResult<Bound<'py, PyAny>> {
    drain_foreign_com_drops(Some(py));
    let name_str = validate_capsule_name_str(name)?;
    let owner = ComOwner::require_initialized()?;
    let (unk, opt_slot) = extract_iunknown_with_context(py, value, "to_capsule()")?;
    let (unk, slot) = match opt_slot {
        Some(slot) => (unk, slot),
        None => {
            detach_native(py, NativeSend((unk, owner)), |NativeSend((unk, owner))| {
                let slot = OwnedContextSlot::for_object_off_gil(&unk, owner);
                NativeSend((unk, slot))
            })
            .0
        }
    };
    let owned_name = if name_str == DEFAULT_CAPSULE_NAME {
        None
    } else {
        match CString::new(name_str) {
            Ok(s) => Some(s),
            Err(_) => {
                detach_native(py, NativeSend((unk, slot)), drop);
                return Err(PyValueError::new_err("capsule name contains embedded NUL"));
            }
        }
    };
    // Transfer +1 AddRef'd ownership and canonical borrowed-copy context slot
    // into the PyCapsule + ComCapsuleContext.
    let raw_unk = unk.into_raw();
    let ctx = Arc::new(ComCapsuleContext {
        owner,
        foreign_drops: current_thread_foreign_drops(),
        inner: Mutex::new(CapsuleInner {
            state: CapsuleState::Live,
            borrows: 0,
            raw_unk: raw_unk as usize,
            context_slot: Some(slot),
            capsule_obj: 0,
            tracked: false,
        }),
        _owned_name: owned_name,
    });
    let name_ptr: *const c_char = ctx
        ._owned_name
        .as_ref()
        .map_or(DEFAULT_CAPSULE_NAME_CSTR.as_ptr(), |s| s.as_ptr());
    let capsule_ptr =
        unsafe { ffi::PyCapsule_New(raw_unk, name_ptr, Some(com_capsule_destructor)) };
    if capsule_ptr.is_null() {
        let taken_slot = ctx
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .context_slot
            .take();
        detach_native(
            py,
            (RawComPtr(raw_unk), NativeSend(taken_slot)),
            |(ptr, slot)| {
                drop(unsafe { IUnknown::from_raw(ptr.0) });
                drop(slot);
            },
        );
        return Err(PyErr::fetch(py));
    }
    ctx.inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .capsule_obj = capsule_ptr as usize;
    let ctx_raw = Arc::into_raw(Arc::clone(&ctx));
    if unsafe { ffi::PyCapsule_SetContext(capsule_ptr, ctx_raw.cast_mut().cast::<c_void>()) } != 0 {
        let taken_slot = ctx
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .context_slot
            .take();
        unsafe {
            let _ = ffi::PyCapsule_SetDestructor(capsule_ptr, None);
            ffi::Py_DECREF(capsule_ptr);
            drop(Arc::from_raw(ctx_raw));
        }
        detach_native(
            py,
            (RawComPtr(raw_unk), NativeSend(taken_slot)),
            |(ptr, slot)| {
                drop(unsafe { IUnknown::from_raw(ptr.0) });
                drop(slot);
            },
        );
        return Err(PyErr::fetch(py));
    }
    if track_capsule_if_in_apartment(&ctx) {
        ctx.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .tracked = true;
    }
    Ok(unsafe { Bound::from_owned_ptr(py, capsule_ptr) })
}

struct OurCapsuleGuard {
    ctx: Arc<ComCapsuleContext>,
    adopt: bool,
    active: bool,
}

impl OurCapsuleGuard {
    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for OurCapsuleGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let mut guard = self
            .ctx
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.adopt {
            if guard.state == CapsuleState::Adopting {
                guard.state = CapsuleState::Live;
            }
        } else if guard.borrows > 0 {
            guard.borrows -= 1;
        }
    }
}

struct ForeignCapsuleGuard {
    key: usize,
    adopt: bool,
    active: bool,
}

impl ForeignCapsuleGuard {
    fn release_locked(&mut self, reg: &mut CapsuleRegistry) {
        if !self.active {
            return;
        }
        self.active = false;
        if let Some(entry) = reg.foreign.get_mut(&self.key) {
            if self.adopt {
                entry.adopting = false;
            } else if entry.readers > 0 {
                entry.readers -= 1;
            }
            if entry.readers == 0 && !entry.adopting {
                reg.foreign.remove(&self.key);
            }
        }
    }
}

impl Drop for ForeignCapsuleGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let mut reg = CAPSULE_REGISTRY
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.release_locked(&mut reg);
    }
}

enum CapsuleReservation {
    Ours {
        ctx: Arc<ComCapsuleContext>,
        raw_ptr: *mut c_void,
        slot: Option<OwnedContextSlot>,
        guard: OurCapsuleGuard,
    },
    Foreign {
        raw_ptr: *mut c_void,
        guard: ForeignCapsuleGuard,
    },
}

#[pyfunction]
#[pyo3(signature = (capsule, iid = None, name = "dynwinrt.com.IUnknown", *, adopt = false))]
fn from_capsule(
    py: Python<'_>,
    capsule: &Bound<'_, PyAny>,
    iid: Option<&Bound<'_, PyAny>>,
    name: &str,
    adopt: bool,
) -> PyResult<DynComValue> {
    drain_foreign_com_drops(Some(py));
    if unsafe { ffi::PyCapsule_CheckExact(capsule.as_ptr()) } == 0 {
        return Err(PyTypeError::new_err(format!(
            "from_capsule() requires a PyCapsule, not {}",
            capsule.get_type().name()?
        )));
    }
    let name_str = validate_capsule_name_str(name)?;
    let c_name = CString::new(name_str)
        .map_err(|_| PyValueError::new_err("capsule name contains embedded NUL"))?;
    let target_iid = iid.map(|v| parse_guid(v, "iid")).transpose()?;
    let current_owner = ComOwner::require_initialized()?;

    // Atomically validate the PyCapsule header and reserve reader/adopter state
    // under one CAPSULE_REGISTRY acquisition so concurrent borrows and adoptions
    // cannot interleave across detached native calls.
    let reservation = {
        let mut reg = CAPSULE_REGISTRY
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let actual_name_ptr = unsafe { ffi::PyCapsule_GetName(capsule.as_ptr()) };
        if !actual_name_ptr.is_null()
            && unsafe { CStr::from_ptr(actual_name_ptr) } == ADOPTED_CAPSULE_NAME_CSTR
        {
            return Err(PyValueError::new_err(
                "PyCapsule has already been consumed or adopted",
            ));
        }
        if unsafe { ffi::PyCapsule_IsValid(capsule.as_ptr(), c_name.as_ptr()) } == 0 {
            return Err(PyValueError::new_err(format!(
                "PyCapsule is invalid or its name does not match {name_str:?}"
            )));
        }
        let ptr = unsafe { ffi::PyCapsule_GetPointer(capsule.as_ptr(), c_name.as_ptr()) };
        if ptr.is_null() {
            if unsafe { !ffi::PyErr_Occurred().is_null() } {
                unsafe { ffi::PyErr_Clear() };
            }
            return Err(PyValueError::new_err("PyCapsule contains a null pointer"));
        }
        if ptr == consumed_sentinel_ptr() {
            return Err(PyValueError::new_err(
                "PyCapsule has already been consumed or adopted",
            ));
        }
        let is_ours =
            unsafe { ffi::PyCapsule_GetDestructor(capsule.as_ptr()) }.is_some_and(|dtor| {
                std::ptr::fn_addr_eq(
                    dtor as unsafe extern "C" fn(*mut ffi::PyObject),
                    com_capsule_destructor as unsafe extern "C" fn(*mut ffi::PyObject),
                )
            });
        let our_ctx = if is_ours {
            let ctx_ptr = unsafe { ffi::PyCapsule_GetContext(capsule.as_ptr()) };
            if !ctx_ptr.is_null() {
                let typed = ctx_ptr.cast::<ComCapsuleContext>();
                unsafe { Arc::increment_strong_count(typed) };
                Some(unsafe { Arc::from_raw(typed) })
            } else {
                None
            }
        } else {
            None
        };

        if let Some(ctx) = our_ctx {
            let mut inner = ctx
                .inner
                .lock()
                .map_err(|_| PyRuntimeError::new_err("COM PyCapsule state is poisoned"))?;
            let verified_raw = match inner.state {
                CapsuleState::Consumed => {
                    return Err(PyValueError::new_err(
                        "PyCapsule has already been consumed or released",
                    ));
                }
                CapsuleState::Adopting => {
                    return Err(PyRuntimeError::new_err(
                        "PyCapsule is currently being adopted by another call",
                    ));
                }
                CapsuleState::Live => {
                    if ctx.owner != current_owner {
                        return Err(PyRuntimeError::new_err(
                            "Cannot import apartment-bound COM PyCapsule from a different thread or COM apartment",
                        ));
                    }
                    if inner.raw_unk == 0 {
                        return Err(PyValueError::new_err("PyCapsule contains a null pointer"));
                    }
                    if adopt {
                        if inner.borrows > 0 {
                            return Err(PyRuntimeError::new_err(
                                "Cannot adopt PyCapsule while another import is in flight",
                            ));
                        }
                        inner.state = CapsuleState::Adopting;
                    } else {
                        inner.borrows = inner.borrows.checked_add(1).ok_or_else(|| {
                            PyRuntimeError::new_err("PyCapsule borrow counter overflow")
                        })?;
                    }
                    let slot = inner
                        .context_slot
                        .as_ref()
                        .map(|s| s.clone_on_owner_thread("from_capsule()"))
                        .transpose()?;
                    (inner.raw_unk as *mut c_void, slot)
                }
            };
            drop(inner);
            CapsuleReservation::Ours {
                guard: OurCapsuleGuard {
                    ctx: Arc::clone(&ctx),
                    adopt,
                    active: true,
                },
                ctx,
                raw_ptr: verified_raw.0,
                slot: verified_raw.1,
            }
        } else {
            let key = capsule.as_ptr() as usize;
            let entry = reg.foreign.entry(key).or_default();
            if adopt {
                if entry.adopting || entry.readers > 0 {
                    return Err(PyRuntimeError::new_err(
                        "PyCapsule is currently in use or being adopted by another call",
                    ));
                }
                entry.adopting = true;
            } else {
                if entry.adopting {
                    return Err(PyRuntimeError::new_err(
                        "PyCapsule is currently being adopted by another call",
                    ));
                }
                entry.readers = entry
                    .readers
                    .checked_add(1)
                    .ok_or_else(|| PyRuntimeError::new_err("PyCapsule borrow counter overflow"))?;
            }
            CapsuleReservation::Foreign {
                raw_ptr: ptr,
                guard: ForeignCapsuleGuard {
                    key,
                    adopt,
                    active: true,
                },
            }
        }
    };

    match reservation {
        CapsuleReservation::Ours {
            ctx,
            raw_ptr,
            slot,
            mut guard,
        } => {
            let mut finalize_our_adoption = || -> PyResult<Option<OwnedContextSlot>> {
                let (old_slot, was_tracked) = {
                    let _reg = CAPSULE_REGISTRY
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let mut inner = ctx
                        .inner
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    inner.state = CapsuleState::Consumed;
                    inner.raw_unk = 0;
                    inner.capsule_obj = 0;
                    let old_slot = inner.context_slot.take();
                    let was_tracked = std::mem::replace(&mut inner.tracked, false);
                    mark_our_capsule_consumed_unlocked(py, capsule.as_ptr())?;
                    (old_slot, was_tracked)
                };
                guard.disarm();
                if was_tracked {
                    decrement_tracked_handle(&ctx.foreign_drops);
                }
                Ok(old_slot)
            };

            if let Some(target_iid) = target_iid {
                let (queried, slot) = detach_native(
                    py,
                    (RawComPtr(raw_ptr), NativeSend(slot)),
                    move |(ptr, NativeSend(slot))| {
                        let borrowed =
                            unsafe { IUnknown::from_raw_borrowed(&ptr.0) }.ok_or_else(|| {
                                dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(
                                    E_POINTER,
                                ))
                            })?;
                        if let Some(ref s) = slot {
                            s.ensure_tracked_idle_off_gil(borrowed)?;
                        }
                        let mut out = std::ptr::null_mut();
                        let hr = unsafe { borrowed.query(&target_iid, &mut out) };
                        if hr.is_err() {
                            return Err(dynwinrt::Error::WindowsError(
                                dynwinrt::com::com_error_from_hresult(hr),
                            ));
                        }
                        if out.is_null() {
                            return Err(dynwinrt::Error::WindowsError(
                                dynwinrt::com::com_error_from_hresult(E_NOINTERFACE),
                            ));
                        }
                        Ok::<NativeSend<(IUnknown, Option<OwnedContextSlot>)>, dynwinrt::Error>(
                            NativeSend((unsafe { IUnknown::from_raw(out) }, slot)),
                        )
                    },
                )
                .map_err(map_com_error)?
                .0;
                if adopt {
                    let old_slot = match finalize_our_adoption() {
                        Ok(old_slot) => old_slot,
                        Err(err) => {
                            detach_native(py, NativeSend((queried, slot)), drop);
                            return Err(err);
                        }
                    };
                    detach_native(
                        py,
                        (RawComPtr(raw_ptr), NativeSend(old_slot)),
                        |(ptr, old_slot)| {
                            drop(unsafe { IUnknown::from_raw(ptr.0) });
                            drop(old_slot);
                        },
                    );
                }
                match slot {
                    Some(slot) => DynComValue::from_com_object_with_slot(queried, slot),
                    None => DynComValue::from_com_object(queried),
                }
            } else if adopt {
                // Verify idle BEFORE consuming the capsule so adopting a poisoned
                // capsule fails closed without reviving or destroying it.
                let slot = detach_native(
                    py,
                    (RawComPtr(raw_ptr), NativeSend(slot)),
                    |(ptr, NativeSend(slot))| {
                        let borrowed =
                            unsafe { IUnknown::from_raw_borrowed(&ptr.0) }.ok_or_else(|| {
                                dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(
                                    E_POINTER,
                                ))
                            })?;
                        if let Some(ref s) = slot {
                            s.ensure_tracked_idle_off_gil(borrowed)?;
                        }
                        Ok::<NativeSend<Option<OwnedContextSlot>>, dynwinrt::Error>(NativeSend(
                            slot,
                        ))
                    },
                )
                .map_err(map_com_error)?
                .0;
                let old_slot = match finalize_our_adoption() {
                    Ok(old_slot) => old_slot,
                    Err(err) => {
                        if let Some(slot) = slot {
                            detach_native(py, slot, drop);
                        }
                        return Err(err);
                    }
                };
                if let Some(old_slot) = old_slot {
                    detach_native(py, old_slot, drop);
                }
                let adopted = unsafe { IUnknown::from_raw(raw_ptr) };
                match slot {
                    Some(slot) => DynComValue::from_com_object_with_slot(adopted, slot),
                    None => DynComValue::from_com_object(adopted),
                }
            } else {
                let (cloned, slot) = detach_native(
                    py,
                    (RawComPtr(raw_ptr), NativeSend(slot)),
                    |(ptr, NativeSend(slot))| {
                        let borrowed =
                            unsafe { IUnknown::from_raw_borrowed(&ptr.0) }.ok_or_else(|| {
                                dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(
                                    E_POINTER,
                                ))
                            })?;
                        if let Some(ref s) = slot {
                            s.ensure_tracked_idle_off_gil(borrowed)?;
                        }
                        Ok::<NativeSend<(IUnknown, Option<OwnedContextSlot>)>, dynwinrt::Error>(
                            NativeSend((borrowed.clone(), slot)),
                        )
                    },
                )
                .map_err(map_com_error)?
                .0;
                match slot {
                    Some(slot) => DynComValue::from_com_object_with_slot(cloned, slot),
                    None => DynComValue::from_com_object(cloned),
                }
            }
        }
        CapsuleReservation::Foreign { raw_ptr, mut guard } => {
            let mut consume_foreign = || -> PyResult<()> {
                let mut reg = CAPSULE_REGISTRY
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let current_ptr =
                    unsafe { ffi::PyCapsule_GetPointer(capsule.as_ptr(), c_name.as_ptr()) };
                if current_ptr.is_null()
                    || current_ptr == consumed_sentinel_ptr()
                    || current_ptr != raw_ptr
                {
                    if unsafe { !ffi::PyErr_Occurred().is_null() } {
                        unsafe { ffi::PyErr_Clear() };
                    }
                    return Err(PyValueError::new_err(
                        "PyCapsule has already been consumed or modified",
                    ));
                }
                mark_foreign_capsule_consumed_unlocked(py, capsule.as_ptr())?;
                guard.release_locked(&mut reg);
                Ok(())
            };

            if let Some(target_iid) = target_iid {
                let queried = detach_native(py, RawComPtr(raw_ptr), move |ptr| {
                    let borrowed =
                        unsafe { IUnknown::from_raw_borrowed(&ptr.0) }.ok_or_else(|| {
                            dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(
                                E_POINTER,
                            ))
                        })?;
                    if dynwinrt::com::borrowed::has_live_contexts()?
                        && let Some(id) = dynwinrt::com::borrowed::Identity::lookup(borrowed)?
                    {
                        id.ensure_idle()?;
                    }
                    let mut out = std::ptr::null_mut();
                    let hr = unsafe { borrowed.query(&target_iid, &mut out) };
                    if hr.is_err() {
                        return Err(dynwinrt::Error::WindowsError(
                            dynwinrt::com::com_error_from_hresult(hr),
                        ));
                    }
                    if out.is_null() {
                        return Err(dynwinrt::Error::WindowsError(
                            dynwinrt::com::com_error_from_hresult(E_NOINTERFACE),
                        ));
                    }
                    Ok::<IUnknown, dynwinrt::Error>(unsafe { IUnknown::from_raw(out) })
                })
                .map_err(map_com_error)?;
                if adopt {
                    if let Err(err) = consume_foreign() {
                        detach_native(py, queried, drop);
                        return Err(err);
                    }
                    detach_native(py, RawComPtr(raw_ptr), |ptr| {
                        drop(unsafe { IUnknown::from_raw(ptr.0) });
                    });
                }
                DynComValue::from_com_object(queried)
            } else if adopt {
                detach_native(py, RawComPtr(raw_ptr), |ptr| {
                    let borrowed =
                        unsafe { IUnknown::from_raw_borrowed(&ptr.0) }.ok_or_else(|| {
                            dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(
                                E_POINTER,
                            ))
                        })?;
                    if dynwinrt::com::borrowed::has_live_contexts()?
                        && let Some(id) = dynwinrt::com::borrowed::Identity::lookup(borrowed)?
                    {
                        id.ensure_idle()?;
                    }
                    Ok::<(), dynwinrt::Error>(())
                })
                .map_err(map_com_error)?;
                consume_foreign()?;
                let adopted = unsafe { IUnknown::from_raw(raw_ptr) };
                DynComValue::from_com_object(adopted)
            } else {
                let cloned = detach_native(py, RawComPtr(raw_ptr), |ptr| {
                    let borrowed =
                        unsafe { IUnknown::from_raw_borrowed(&ptr.0) }.ok_or_else(|| {
                            dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(
                                E_POINTER,
                            ))
                        })?;
                    if dynwinrt::com::borrowed::has_live_contexts()?
                        && let Some(id) = dynwinrt::com::borrowed::Identity::lookup(borrowed)?
                    {
                        id.ensure_idle()?;
                    }
                    Ok::<IUnknown, dynwinrt::Error>(borrowed.clone())
                })
                .map_err(map_com_error)?;
                DynComValue::from_com_object(cloned)
            }
        }
    }
}

#[pyfunction]
fn parse_guid_value(value: &Bound<'_, PyAny>) -> PyResult<WinGUID> {
    parse_guid(value, "iid").map(WinGUID)
}

// ======================================================================
// Submodule registration (`dynwinrt.dynwinrt._com`)
// ======================================================================

pub(crate) fn register_com_submodule(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = parent.py();
    let m = PyModule::new(py, "_com")?;

    // Constants
    m.add("COINIT_MULTITHREADED", COINIT_MULTITHREADED)?;
    m.add("COINIT_APARTMENTTHREADED", COINIT_APARTMENTTHREADED)?;
    m.add("CLSCTX_INPROC_SERVER", CLSCTX_INPROC_SERVER)?;
    m.add("CLSCTX_INPROC_HANDLER", CLSCTX_INPROC_HANDLER)?;
    m.add("CLSCTX_LOCAL_SERVER", CLSCTX_LOCAL_SERVER)?;
    m.add("CLSCTX_REMOTE_SERVER", CLSCTX_REMOTE_SERVER)?;
    m.add("CLSCTX_ALL", CLSCTX_ALL)?;

    // Classes
    m.add_class::<ComApartment>()?;
    m.add_class::<DynComNativeStruct>()?;
    m.add_class::<DynComNativeStructArray>()?;
    m.add_class::<DynComNativeUnion>()?;
    m.add_class::<DynComOwnedHandle>()?;
    m.add_class::<DynComAllocation>()?;
    m.add_class::<DynComVariant>()?;
    m.add_class::<DynComSafeArrayBound>()?;
    m.add_class::<DynComSafeArray>()?;
    m.add_class::<DynComPropVariant>()?;
    m.add_class::<DynComDispatchParams>()?;
    m.add_class::<DynComExcepInfo>()?;
    m.add_class::<DynComDispatchInvokeResult>()?;
    m.add_class::<DynComStatStg>()?;
    m.add_class::<DynComFormatEtc>()?;
    m.add_class::<DynComStgMedium>()?;
    m.add_class::<DynComAudioFormat>()?;
    m.add_class::<DynComCapturePacketCopy>()?;
    m.add_class::<DynComBitmapCopy>()?;
    m.add_class::<DynComSinkHandle>()?;
    m.add_class::<DynComType>()?;
    m.add_class::<DynComMethodSig>()?;
    m.add_class::<DynComInterface>()?;
    m.add_class::<DynComMethodHandle>()?;
    m.add_class::<DynComValue>()?;
    m.add_class::<DynComBorrowedCopyPlan>()?;
    m.add_class::<DynComAsync>()?;
    m.add_class::<DynComRaw>()?;
    m.add_class::<DynComRawApartmentGuard>()?;
    m.add_class::<DynComRawDispatchState>()?;
    m.add_class::<DynComRawCleanup>()?;
    m.add_class::<DynComRawMemory>()?;
    m.add_class::<DynComRawPointer>()?;
    m.add_class::<DynComRawOwnedComPointer>()?;
    m.add_class::<DynComRawStructLayout>()?;
    m.add_class::<DynComRawUnionLayout>()?;

    // Functions
    m.add_function(wrap_pyfunction!(initialize_com, &m)?)?;
    m.add_function(wrap_pyfunction!(uninitialize_com, &m)?)?;
    m.add_function(wrap_pyfunction!(co_create_instance, &m)?)?;
    m.add_function(wrap_pyfunction!(set_proxy_impersonation, &m)?)?;
    m.add_function(wrap_pyfunction!(co_get_class_object, &m)?)?;
    m.add_function(wrap_pyfunction!(co_get_malloc, &m)?)?;
    m.add_function(wrap_pyfunction!(get_running_object_table, &m)?)?;
    m.add_function(wrap_pyfunction!(co_get_object, &m)?)?;
    m.add_function(wrap_pyfunction!(create_error_info, &m)?)?;
    m.add_function(wrap_pyfunction!(get_error_info, &m)?)?;
    m.add_function(wrap_pyfunction!(set_error_info, &m)?)?;
    m.add_function(wrap_pyfunction!(adopt_owned_handle, &m)?)?;
    m.add_function(wrap_pyfunction!(adopt_owned_com_pointer, &m)?)?;
    m.add_function(wrap_pyfunction!(borrow_com_pointer, &m)?)?;
    m.add_function(wrap_pyfunction!(malloc_alloc, &m)?)?;
    m.add_function(wrap_pyfunction!(malloc_get_size, &m)?)?;
    m.add_function(wrap_pyfunction!(malloc_realloc, &m)?)?;
    m.add_function(wrap_pyfunction!(create_sink_handle, &m)?)?;
    m.add_function(wrap_pyfunction!(create_object_handle, &m)?)?;
    m.add_function(wrap_pyfunction!(copy_callback_wide_string, &m)?)?;
    m.add_function(wrap_pyfunction!(copy_callback_ansi_string, &m)?)?;
    m.add_function(wrap_pyfunction!(copy_callback_guid, &m)?)?;
    m.add_function(wrap_pyfunction!(copy_callback_bstr, &m)?)?;
    m.add_function(wrap_pyfunction!(from_winrt, &m)?)?;
    m.add_function(wrap_pyfunction!(to_winrt, &m)?)?;
    m.add_function(wrap_pyfunction!(to_capsule, &m)?)?;
    m.add_function(wrap_pyfunction!(from_capsule, &m)?)?;
    m.add_function(wrap_pyfunction!(parse_guid_value, &m)?)?;
    m.add_function(wrap_pyfunction!(activate_audio_interface_async, &m)?)?;
    m.add_function(wrap_pyfunction!(_dispatch_com_completion, &m)?)?;
    m.add_function(wrap_pyfunction!(_abort_com_completion_for_shutdown, &m)?)?;

    #[cfg(feature = "test-hooks")]
    {
        m.add_class::<crate::com_borrowed::DynComBorrowedCopyTestFixture>()?;
        m.add_function(wrap_pyfunction!(
            crate::com_borrowed::_test_com_borrowed_descriptor,
            &m
        )?)?;
        m.add_function(wrap_pyfunction!(
            crate::com_borrowed::_test_com_effect_descriptor,
            &m
        )?)?;
        m.add_function(wrap_pyfunction!(
            crate::com_completion::test_hooks::_test_com_completion_configure,
            &m
        )?)?;
        m.add_function(wrap_pyfunction!(
            crate::com_completion::test_hooks::_test_com_completion_stats,
            &m
        )?)?;
        m.add_function(wrap_pyfunction!(
            crate::com_completion::test_hooks::_test_com_completion_release,
            &m
        )?)?;
        m.add_function(wrap_pyfunction!(
            crate::com_completion::test_hooks::_test_com_completion_close_owner,
            &m
        )?)?;
        m.add_function(wrap_pyfunction!(
            crate::com_completion::test_hooks::_test_com_completion_descriptor,
            &m
        )?)?;
    }

    parent.add_submodule(&m)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foreign_capsule_registry_enforces_rw_exclusion_and_prunes_entries() {
        let key = 0xDEAD_BEEFusize;
        // Acquire two concurrent readers (borrows)
        let r1 = {
            let mut reg = CAPSULE_REGISTRY.lock().unwrap();
            let entry = reg.foreign.entry(key).or_default();
            assert!(!entry.adopting);
            entry.readers += 1;
            ForeignCapsuleGuard {
                key,
                adopt: false,
                active: true,
            }
        };
        let r2 = {
            let mut reg = CAPSULE_REGISTRY.lock().unwrap();
            let entry = reg.foreign.entry(key).or_default();
            assert!(!entry.adopting);
            entry.readers += 1;
            ForeignCapsuleGuard {
                key,
                adopt: false,
                active: true,
            }
        };

        // Adopt must be blocked while readers > 0
        {
            let reg = CAPSULE_REGISTRY.lock().unwrap();
            let entry = reg.foreign.get(&key).unwrap();
            assert_eq!(entry.readers, 2);
            assert!(entry.readers > 0 || entry.adopting);
        }

        drop(r1);
        drop(r2);
        assert!(
            !CAPSULE_REGISTRY.lock().unwrap().foreign.contains_key(&key),
            "empty foreign capsule entry must be pruned after readers finish"
        );

        // Acquire adopter lock: blocks both readers and second adopter
        let a1 = {
            let mut reg = CAPSULE_REGISTRY.lock().unwrap();
            let entry = reg.foreign.entry(key).or_default();
            assert_eq!(entry.readers, 0);
            assert!(!entry.adopting);
            entry.adopting = true;
            ForeignCapsuleGuard {
                key,
                adopt: true,
                active: true,
            }
        };
        {
            let reg = CAPSULE_REGISTRY.lock().unwrap();
            let entry = reg.foreign.get(&key).unwrap();
            assert!(entry.adopting);
        }
        drop(a1);
        assert!(
            !CAPSULE_REGISTRY.lock().unwrap().foreign.contains_key(&key),
            "foreign capsule entry must be pruned after adopter finishes"
        );
    }

    #[test]
    fn method_sig_output_contracts_preserve_result_slot_order() {
        let sig = DynComMethodSig::new()
            .add_in(&DynComType::u32())
            .unwrap()
            .add_out(&DynComType::co_task_mem_pointer())
            .unwrap()
            .add_out(&DynComType::co_task_mem_wide_string())
            .unwrap()
            .semantic_hresult();
        let contracts = sig.output_contracts();
        assert_eq!(
            &*contracts,
            &[
                PyOutputContract::Default,             // semantic HRESULT return
                PyOutputContract::Default,             // co_task_mem_pointer out
                PyOutputContract::CoTaskMemWideString, // co_task_mem_wide_string out
            ]
        );
    }

    #[test]
    fn capsule_destructor_preserves_pending_c_api_exception() {
        Python::initialize();
        Python::attach(|py| {
            let mut apt =
                dynwinrt::com::enter_com_apartment(dynwinrt::com::ApartmentType::SingleThreaded)
                    .expect("enter_com_apartment")
                    .into_explicit();
            let malloc = DynComValue::from_com_winrt_value(
                dynwinrt::com::co_get_malloc().expect("co_get_malloc"),
            )
            .expect("from_com_winrt_value");
            let py_malloc = Py::new(py, malloc).expect("Py::new");
            let cap = to_capsule(py, py_malloc.bind(py).as_any(), DEFAULT_CAPSULE_NAME)
                .expect("to_capsule");
            let cap_ptr = cap.into_ptr();

            unsafe {
                // Set a genuine pending C-API exception, then drop the capsule's last
                // reference so com_capsule_destructor executes with PyErr_Occurred() != NULL.
                ffi::PyErr_SetString(ffi::PyExc_KeyError, c"pending-c-api-exc".as_ptr());
                assert!(!ffi::PyErr_Occurred().is_null());
                ffi::Py_DECREF(cap_ptr);
                assert!(
                    !ffi::PyErr_Occurred().is_null(),
                    "com_capsule_destructor must not clear a pending Python exception"
                );
            }
            let err = PyErr::fetch(py);
            assert!(err.is_instance_of::<pyo3::exceptions::PyKeyError>(py));
            assert!(err.to_string().contains("pending-c-api-exc"));

            py_malloc.borrow(py).release_for_test(py).expect("release");
            apt.dispose().expect("dispose");
        });
    }

    #[test]
    fn concurrent_add_method_at_and_lookup_publish_output_contracts_atomically() {
        Python::initialize();
        let iid = windows::core::GUID::from_u128(0x43826d1e_e718_42ee_bc55_a1e261c37bfe);
        let sig = DynComMethodSig::new()
            .add_in(&DynComType::u32())
            .unwrap()
            .add_out(&DynComType::co_task_mem_wide_string())
            .unwrap();
        let iface = Arc::new(DynComInterface {
            inner: dynwinrt::com::register_interface(
                &TABLE,
                "IShellItem_ConcurrentPublish",
                iid,
                dynwinrt::com::InterfaceBase::IUnknown,
            ),
            method_meta: Arc::new(RwLock::new(BTreeMap::new())),
        });

        let barrier = Arc::new(std::sync::Barrier::new(4));
        let mut readers = Vec::new();
        for _ in 0..3 {
            let iface = Arc::clone(&iface);
            let barrier = Arc::clone(&barrier);
            readers.push(thread::spawn(move || {
                barrier.wait();
                for slot in 3usize..67 {
                    loop {
                        let meta_map = iface
                            .method_meta
                            .read()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        if iface.inner.method(slot).is_some() {
                            let meta = meta_map
                                .get(&slot)
                                .expect("method handle must never be visible before its contracts");
                            assert_eq!(
                                &*meta.output_contracts,
                                &[PyOutputContract::CoTaskMemWideString]
                            );
                            break;
                        }
                        drop(meta_map);
                        thread::yield_now();
                    }
                }
            }));
        }

        barrier.wait();
        for slot in 3usize..67 {
            let meta = sig.contract_meta();
            let mut meta_map = iface
                .method_meta
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let _ = iface
                .inner
                .clone()
                .add_method_at(slot, &format!("M{slot}"), sig.to_native_signature())
                .expect("add_method_at");
            meta_map.insert(slot, meta);
        }

        for reader in readers {
            reader.join().expect("reader thread");
        }
    }

    #[test]
    fn custom_named_capsule_keeps_owned_name_alive_until_dealloc() {
        Python::initialize();
        Python::attach(|py| {
            let mut apt =
                dynwinrt::com::enter_com_apartment(dynwinrt::com::ApartmentType::SingleThreaded)
                    .expect("enter_com_apartment")
                    .into_explicit();
            let malloc = DynComValue::from_com_winrt_value(
                dynwinrt::com::co_get_malloc().expect("co_get_malloc"),
            )
            .expect("from_com_winrt_value");
            let py_malloc = Py::new(py, malloc).expect("Py::new");
            let cap = to_capsule(py, py_malloc.bind(py).as_any(), "custom.Lifetime.Name")
                .expect("to_capsule");

            let (old_name_ptr, weak_ctx) = unsafe {
                let name_ptr = ffi::PyCapsule_GetName(cap.as_ptr());
                assert!(!name_ptr.is_null());
                assert_eq!(
                    CStr::from_ptr(name_ptr).to_str(),
                    Ok("custom.Lifetime.Name")
                );
                let ctx_ptr = ffi::PyCapsule_GetContext(cap.as_ptr()).cast::<ComCapsuleContext>();
                assert!(!ctx_ptr.is_null());
                Arc::increment_strong_count(ctx_ptr);
                let arc = Arc::from_raw(ctx_ptr);
                (name_ptr, Arc::downgrade(&arc))
            };
            assert_eq!(weak_ctx.strong_count(), 1);

            let adopted = from_capsule(py, &cap, None, "custom.Lifetime.Name", true)
                .expect("adopt custom-named capsule");
            // Context (and its `_owned_name: Option<CString>`) MUST remain alive
            // until `cap` itself is deallocated.
            assert_eq!(
                weak_ctx.strong_count(),
                1,
                "ComCapsuleContext must outlive adoption until PyCapsule dealloc"
            );
            unsafe {
                assert_eq!(
                    CStr::from_ptr(old_name_ptr).to_str(),
                    Ok("custom.Lifetime.Name"),
                    "original custom capsule name CString must not be freed while capsule is alive"
                );
                let new_name = ffi::PyCapsule_GetName(cap.as_ptr());
                assert_eq!(CStr::from_ptr(new_name), ADOPTED_CAPSULE_NAME_CSTR);
            }
            let repr = cap.repr().expect("repr(cap)").to_string();
            assert!(repr.contains(ADOPTED_CAPSULE_NAME), "{repr}");

            // Once `cap` itself drops, com_capsule_destructor reclaims the context cleanly.
            drop(cap);
            assert_eq!(
                weak_ctx.strong_count(),
                0,
                "ComCapsuleContext must be reclaimed once PyCapsule is deallocated"
            );

            adopted.release_for_test(py).expect("release adopted");
            py_malloc.borrow(py).release_for_test(py).expect("release");
            apt.dispose().expect("dispose");
        });
    }

    #[test]
    fn com_apartment_close_and_shared_drain_reject_reentrancy_and_allow_cross_thread_repr() {
        const CHILD_ENV: &str = "DYNWINRT_PY_TEST_COM_APT_REENTRANCY";
        if std::env::var_os(CHILD_ENV).is_none() {
            let exe = std::env::current_exe().expect("current_exe");
            let status = std::process::Command::new(exe)
                .args([
                    "--exact",
                    "com::tests::com_apartment_close_and_shared_drain_reject_reentrancy_and_allow_cross_thread_repr",
                    "--nocapture",
                ])
                .env(CHILD_ENV, "1")
                .status()
                .expect("spawn child test process");
            assert!(status.success(), "child process test failed: {status}");
            return;
        }

        Python::initialize();
        Python::attach(|py| {
            // Register a minimal stub `dynwinrt.dynwinrt` module in this isolated
            // child process so `drain_all_shared_apartment_owners` exercises both
            // COM and WinRT teardown paths.
            py.run(
                c"
import sys, types
pkg = types.ModuleType('dynwinrt')
sub = types.ModuleType('dynwinrt.dynwinrt')
sub._reentrant_hook = None
def _drain():
    hook = sub._reentrant_hook
    if hook is not None:
        sub._reentrant_hook = None
        hook()
    return False
sub._dynwinrt_drain_apartment_owners = _drain
pkg.dynwinrt = sub
sys.modules['dynwinrt'] = pkg
sys.modules['dynwinrt.dynwinrt'] = sub
",
                None,
                None,
            )
            .expect("register test module");

            let apt = ComApartment::new(ApartmentArg::MULTITHREADED).expect("ComApartment::new");
            let py_apt = Py::new(py, apt).expect("Py::new");
            let entered = ComApartment::__enter__(py_apt.clone_ref(py), py).expect("__enter__");

            // Cross-thread repr must succeed without raising.
            let apt_for_thread = entered.clone_ref(py);
            let cross_repr = py.detach(move || {
                thread::spawn(move || Python::attach(|py| apt_for_thread.borrow(py).__repr__()))
                    .join()
                    .expect("worker thread")
            });
            assert!(cross_repr.contains("ComApartment("), "{cross_repr}");
            assert!(cross_repr.contains("active=true"), "{cross_repr}");

            // Trigger REAL reentrancy during final teardown via the drain hook!
            let locals = pyo3::types::PyDict::new(py);
            locals.set_item("apt", entered.bind(py)).expect("set apt");
            py.run(
                c"
import sys
sub = sys.modules['dynwinrt.dynwinrt']
sub._reentrant_hook = lambda _apt=apt: _apt.close()
",
                Some(&locals),
                Some(&locals),
            )
            .expect("install reentrant hook");

            let err = entered
                .borrow(py)
                .close(py)
                .err()
                .expect("reentrant close during drain must fail closed");
            assert!(
                err.is_instance_of::<PyRuntimeError>(py),
                "expected RuntimeError, got {err}"
            );
            assert!(err.to_string().contains("reenter"), "{err}");

            // Also verify direct drain_all_shared_apartment_owners reentrancy guard
            // when entered directly (independent of ComApartmentState.closing).
            py.run(
                c"
import sys
sub = sys.modules['dynwinrt.dynwinrt']
sub._reentrant_hook = None
",
                Some(&locals),
                Some(&locals),
            )
            .expect("clear hook");

            // After the reentrant attempt fails closed, the apartment remains
            // active and closes cleanly once the hook is cleared.
            assert!(entered.borrow(py).is_active());
            entered.borrow(py).close(py).expect("clean close");
            assert!(!entered.borrow(py).is_active());
        });
    }

    #[test]
    fn get_error_info_preserves_tls_when_thread_is_uninitialized() {
        const CHILD_ENV: &str = "DYNWINRT_PY_TEST_COM_UNINIT_ERROR_INFO";
        if std::env::var_os(CHILD_ENV).is_none() {
            let exe = std::env::current_exe().expect("current_exe");
            let status = std::process::Command::new(exe)
                .args([
                    "--exact",
                    "com::tests::get_error_info_preserves_tls_when_thread_is_uninitialized",
                    "--nocapture",
                ])
                .env(CHILD_ENV, "1")
                .status()
                .expect("spawn child test process");
            assert!(status.success(), "child process test failed: {status}");
            return;
        }

        Python::initialize();
        Python::attach(|py| {
            // Fresh process with no COM initialization: oleaut32!CreateErrorInfo /
            // SetErrorInfo succeed without CoInitializeEx.
            assert_eq!(
                current_apartment_category(),
                ApartmentCategory::Uninitialized
            );
            let created = dynwinrt::com::create_error_info().expect("native create_error_info");
            dynwinrt::com::set_error_info(Some(&created)).expect("native set_error_info");

            // Python wrappers must reject uninitialized threads BEFORE calling GetErrorInfo(0).
            let err = get_error_info(py)
                .err()
                .expect("get_error_info must fail uninitialized");
            assert!(err.is_instance_of::<pyo3::exceptions::PyOSError>(py));
            assert!(co_get_malloc(py).is_err());
            assert!(create_error_info(py).is_err());

            // Verify TLS IErrorInfo was NOT popped by the failed get_error_info() call!
            let mut apt =
                dynwinrt::com::enter_com_apartment(dynwinrt::com::ApartmentType::MultiThreaded)
                    .expect("enter_com_apartment")
                    .into_explicit();
            let preserved = get_error_info(py)
                .expect("get_error_info after init")
                .expect("TLS IErrorInfo must still be present");
            preserved.release_for_test(py).expect("release");
            drop(created);
            apt.dispose().expect("dispose");
        });
    }

    #[test]
    fn method_sig_buffer_contracts_match_core_result_counts() {
        Python::initialize();
        Python::attach(|py| {
            let p0 = pyo3::types::PyInt::new(py, 0usize);
            let p1 = pyo3::types::PyInt::new(py, 1usize);
            let p2 = pyo3::types::PyInt::new(py, 2usize);
            let slot3 = pyo3::types::PyInt::new(py, 3usize);

            // 1. ISequentialStream::Write(pv: InputBuffer(u8, 1, Some(2), bytes), cb: u32, pcbWritten: Out u32)
            let write_sig = DynComMethodSig::new()
                .add_input_buffer(&DynComType::u8(), p1.as_any(), Some(p2.as_any()), true)
                .unwrap()
                .add_in(&DynComType::u32())
                .unwrap()
                .add_out(&DynComType::u32())
                .unwrap();
            let write_iface = DynComInterface::register_iunknown(
                "Test.IStreamWrite".to_owned(),
                pyo3::types::PyString::new(py, "0c733a30-2a1c-11ce-ade5-00aa0044773d").as_any(),
            )
            .unwrap()
            .add_method_at(slot3.as_any(), "Write".to_owned(), &write_sig)
            .unwrap();
            let write_handle = write_iface.method(slot3.as_any()).unwrap();
            assert_eq!(
                write_handle.output_contracts.len(),
                write_handle.inner.result_count()
            );
            assert_eq!(write_handle.output_contracts.len(), 1); // pcbWritten

            // 2. ISequentialStream::Read(pv: CallerOutputBuffer(u8, 1, Some(2), bytes), cb: u32, pcbRead: Out u32)
            let read_sig = DynComMethodSig::new()
                .add_caller_output_buffer(
                    &DynComType::u8(),
                    p1.as_any(),
                    Some(p2.as_any()),
                    true,
                    false,
                )
                .unwrap()
                .add_in(&DynComType::u32())
                .unwrap()
                .add_out(&DynComType::u32())
                .unwrap();
            let read_iface = DynComInterface::register_iunknown(
                "Test.IStreamRead".to_owned(),
                pyo3::types::PyString::new(py, "0c733a30-2a1c-11ce-ade5-00aa0044773d").as_any(),
            )
            .unwrap()
            .add_method_at(slot3.as_any(), "Read".to_owned(), &read_sig)
            .unwrap();
            let read_handle = read_iface.method(slot3.as_any()).unwrap();
            assert_eq!(
                read_handle.output_contracts.len(),
                read_handle.inner.result_count()
            );
            assert_eq!(read_handle.output_contracts.len(), 1); // ComBufferValue (pcbRead hidden)

            // 3. IEnumString::Next(celt: u32, rgelt: EnumeratorNextBuffer(co_task_mem_wide_string, 0, 2), pceltFetched: Out u32)
            let enum_sig = DynComMethodSig::new()
                .add_in(&DynComType::u32())
                .unwrap()
                .add_enumerator_next_buffer(
                    &DynComType::co_task_mem_wide_string(),
                    p0.as_any(),
                    p2.as_any(),
                )
                .unwrap()
                .add_out(&DynComType::u32())
                .unwrap()
                .enumerator_next_hresult(StrictUsizeArg::ENUMERATOR_NEXT_SLOT);
            let enum_iface = DynComInterface::register_iunknown(
                "Test.IEnumString".to_owned(),
                pyo3::types::PyString::new(py, "00000101-0000-0000-c000-000000000046").as_any(),
            )
            .unwrap()
            .add_method_at(slot3.as_any(), "Next".to_owned(), &enum_sig)
            .unwrap();
            let enum_handle = enum_iface.method(slot3.as_any()).unwrap();
            assert_eq!(
                enum_handle.output_contracts.len(),
                enum_handle.inner.result_count()
            );
            assert_eq!(enum_handle.output_contracts.len(), 2); // HRESULT + ComBufferValue

            // 4. CoTaskMem callee-allocated output buffer
            let callee_sig = DynComMethodSig::new()
                .add_co_task_mem_output_buffer(&DynComType::u32(), p1.as_any(), false)
                .unwrap()
                .add_out(&DynComType::u32())
                .unwrap();
            let callee_iface = DynComInterface::register_iunknown(
                "Test.ICalleeBuf".to_owned(),
                pyo3::types::PyString::new(py, "22222222-3333-4444-5555-666666666666").as_any(),
            )
            .unwrap()
            .add_method_at(slot3.as_any(), "GetItems".to_owned(), &callee_sig)
            .unwrap();
            let callee_handle = callee_iface.method(slot3.as_any()).unwrap();
            assert_eq!(
                callee_handle.output_contracts.len(),
                callee_handle.inner.result_count()
            );
            assert_eq!(callee_handle.output_contracts.len(), 1);
        });
    }

    #[test]
    fn native_sink_exercises_bstr_embedded_nul_hstring_two_call_and_ierrorinfo() {
        Python::initialize();
        Python::attach(|py| {
            let mut apt =
                dynwinrt::com::enter_com_apartment(dynwinrt::com::ApartmentType::SingleThreaded)
                    .expect("enter_com_apartment")
                    .into_explicit();

            let iid_str = "6e391b92-b040-494f-a9c6-72bf1942d811";
            let slot3 = pyo3::types::PyInt::new(py, 3usize);
            let slot4 = pyo3::types::PyInt::new(py, 4usize);
            let slot5 = pyo3::types::PyInt::new(py, 5usize);
            let slot6 = pyo3::types::PyInt::new(py, 6usize);

            // Slot 3: EchoBstr(In BSTR, Out BSTR, InOut BSTR) -> HRESULT
            let bstr_sig = DynComMethodSig::new()
                .add_in(&DynComType::bstr(false))
                .unwrap()
                .add_out(&DynComType::bstr(false))
                .unwrap()
                .add_in_out(&DynComType::bstr(false))
                .unwrap();
            // Slot 4: EchoHString(In HSTRING, Out HSTRING) -> HRESULT
            let hs_sig = DynComMethodSig::new()
                .add_in(&DynComType::hstring())
                .unwrap()
                .add_out(&DynComType::hstring())
                .unwrap();
            // Slot 5: FailWithErrorInfo() -> E_ACCESSDENIED with TLS IErrorInfo
            let fail_sig = DynComMethodSig::new();
            // Slot 6: CalleeCoTaskMem(Out ptr, Out u32) -> HRESULT
            let p1 = pyo3::types::PyInt::new(py, 1usize);
            let ctm_sig = DynComMethodSig::new()
                .add_co_task_mem_output_buffer(&DynComType::u32(), p1.as_any(), false)
                .unwrap()
                .add_out(&DynComType::u32())
                .unwrap();

            let iface = DynComInterface::register_iunknown(
                "Test.IPyComPhase12Sink".to_owned(),
                pyo3::types::PyString::new(py, iid_str).as_any(),
            )
            .unwrap()
            .add_method_at(slot3.as_any(), "EchoBstr".to_owned(), &bstr_sig)
            .unwrap()
            .add_method_at(slot4.as_any(), "EchoHString".to_owned(), &hs_sig)
            .unwrap()
            .add_method_at(slot5.as_any(), "FailWithErrorInfo".to_owned(), &fail_sig)
            .unwrap()
            .add_method_at(slot6.as_any(), "CalleeCoTaskMem".to_owned(), &ctm_sig)
            .unwrap();

            let sink_unk = dynwinrt::com::create_sink(
                &iface.inner,
                Arc::new(|_iid, slot, args, _contract| match slot {
                    3 => {
                        let dynwinrt::com::Value::Bstr(in_bstr) = &args[0] else {
                            panic!("expected BSTR in");
                        };
                        let dynwinrt::com::Value::Bstr(inout_bstr) = &args[1] else {
                            panic!("expected BSTR inout");
                        };
                        assert_eq!(in_bstr.as_deref(), Some("a\0b"));
                        assert_eq!(inout_bstr.as_deref(), Some("orig\0val"));
                        dynwinrt::com::SinkCallbackResult::with_outputs(
                            windows::core::HRESULT(0),
                            vec![
                                dynwinrt::com::Value::Bstr(dynwinrt::com::BstrValue::new(
                                    "out\0bstr",
                                )),
                                dynwinrt::com::Value::Bstr(dynwinrt::com::BstrValue::new(
                                    "replaced\0bstr",
                                )),
                            ],
                        )
                    }
                    4 => {
                        let dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::HString(hs)) =
                            &args[0]
                        else {
                            panic!("expected HSTRING in");
                        };
                        assert_eq!(hs.to_string(), "hs\0in");
                        dynwinrt::com::SinkCallbackResult::with_output(
                            windows::core::HRESULT(0),
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::HString(
                                windows::core::HSTRING::from("hs\0out"),
                            )),
                        )
                    }
                    5 => {
                        let created = dynwinrt::com::create_error_info().unwrap();
                        let creator: windows::Win32::System::Ole::ICreateErrorInfo =
                            created.as_object().unwrap().cast().unwrap();
                        let src: Vec<u16> =
                            "DynWinRT.PyComSink".encode_utf16().chain(Some(0)).collect();
                        let desc: Vec<u16> = "Detailed sink COM failure"
                            .encode_utf16()
                            .chain(Some(0))
                            .collect();
                        unsafe {
                            creator
                                .SetSource(windows::core::PCWSTR(src.as_ptr()))
                                .unwrap();
                            creator
                                .SetDescription(windows::core::PCWSTR(desc.as_ptr()))
                                .unwrap();
                        }
                        dynwinrt::com::set_error_info(Some(&created)).unwrap();
                        dynwinrt::com::SinkCallbackResult::hresult(windows::core::HRESULT(
                            0x80070005u32 as i32,
                        ))
                    }
                    6 => {
                        let bytes: Vec<u8> = [10u32, 20u32, 30u32]
                            .into_iter()
                            .flat_map(u32::to_ne_bytes)
                            .collect();
                        dynwinrt::com::SinkCallbackResult::with_output(
                            windows::core::HRESULT(0),
                            dynwinrt::com::Value::Buffer(
                                dynwinrt::com::ComBufferValue::from_owned_bytes(bytes, 3),
                            ),
                        )
                    }
                    other => panic!("unexpected slot {other}"),
                }),
            )
            .expect("create_sink");

            let receiver = Py::new(py, DynComValue::from_com_object(sink_unk).unwrap()).unwrap();

            // 1. BSTR with embedded NULs (In + Out + InOut replacement)
            let bstr_in = Py::new(
                py,
                DynComValue::new_scalar(
                    dynwinrt::com::Value::Bstr(dynwinrt::com::BstrValue::new("a\0b")),
                    crate::com_value::ComValueKind::Bstr,
                ),
            )
            .unwrap();
            let bstr_inout = Py::new(
                py,
                DynComValue::new_scalar(
                    dynwinrt::com::Value::Bstr(dynwinrt::com::BstrValue::new("orig\0val")),
                    crate::com_value::ComValueKind::Bstr,
                ),
            )
            .unwrap();
            let bstr_args = pyo3::types::PyList::new(py, [bstr_in, bstr_inout]).unwrap();
            let bstr_res = iface
                .method(slot3.as_any())
                .unwrap()
                .invoke_all(py, receiver.bind(py), Some(bstr_args.as_any()))
                .expect("EchoBstr");
            assert_eq!(bstr_res.len(), 2);
            let out_py = Py::new(py, bstr_res.into_iter().next().unwrap()).unwrap();
            assert_eq!(
                out_py
                    .bind(py)
                    .call_method0("to_bstr")
                    .unwrap()
                    .extract::<Option<String>>()
                    .unwrap(),
                Some("out\0bstr".to_owned())
            );

            // 2. HSTRING with embedded NUL (and confirm it cannot be projected as pointer)
            let hs_in = Py::new(
                py,
                DynComValue::new_scalar(
                    dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::HString(
                        windows::core::HSTRING::from("hs\0in"),
                    )),
                    crate::com_value::ComValueKind::HString,
                ),
            )
            .unwrap();
            let hs_args = pyo3::types::PyList::new(py, [hs_in]).unwrap();
            let hs_out = iface
                .method(slot4.as_any())
                .unwrap()
                .invoke(py, receiver.bind(py), Some(hs_args.as_any()))
                .expect("EchoHString")
                .expect("HSTRING output");
            let hs_py = Py::new(py, hs_out).unwrap();
            assert_eq!(
                hs_py
                    .bind(py)
                    .call_method0("to_str")
                    .unwrap()
                    .extract::<String>()
                    .unwrap(),
                "hs\0out"
            );
            assert!(hs_py.bind(py).call_method0("to_pointer").is_err());
            assert!(hs_py.bind(py).call_method0("to_handle").is_err());

            // 3. Rich IErrorInfo propagation through DynComMethodHandle.invoke()
            let err = iface
                .method(slot5.as_any())
                .unwrap()
                .invoke(py, receiver.bind(py), None)
                .err()
                .expect("FailWithErrorInfo must raise OSError");
            assert!(err.is_instance_of::<PyOSError>(py));
            let winerror: i32 = err
                .value(py)
                .getattr("winerror")
                .unwrap()
                .extract()
                .unwrap();
            assert_eq!(winerror, 0x80070005u32 as i32);
            let msg = err.to_string();
            assert!(msg.contains("DynWinRT.PyComSink"), "{msg}");
            assert!(msg.contains("Detailed sink COM failure"), "{msg}");
            assert!(get_error_info(py).unwrap().is_none());

            // 4. Callee-allocated CoTaskMem output buffer
            let ctm_out = iface
                .method(slot6.as_any())
                .unwrap()
                .invoke(py, receiver.bind(py), None)
                .expect("CalleeCoTaskMem")
                .expect("buffer output");
            let ctm_py = Py::new(py, ctm_out).unwrap();
            assert_eq!(
                ctm_py
                    .bind(py)
                    .call_method0("buffer_count")
                    .unwrap()
                    .extract::<usize>()
                    .unwrap(),
                3
            );
            let raw_bytes: Vec<u8> = ctm_py
                .bind(py)
                .call_method0("to_bytes")
                .unwrap()
                .extract()
                .unwrap();
            let ints: Vec<u32> = raw_bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| u32::from_ne_bytes(*c))
                .collect();
            assert_eq!(ints, vec![10, 20, 30]);

            receiver.borrow(py).release_for_test(py).expect("release");
            apt.dispose().expect("dispose");
        });
    }

    #[test]
    fn fast_paths_validate_contracts_fail_closed_run_off_gil_and_preserve_ierrorinfo() {
        Python::initialize();
        Python::attach(|py| {
            let mut apt =
                dynwinrt::com::enter_com_apartment(dynwinrt::com::ApartmentType::SingleThreaded)
                    .expect("enter_com_apartment")
                    .into_explicit();

            let iid_str = "b41c7d1a-5d22-4f9b-98a4-7b4d2a1c3f90";
            let slot = |n: usize| pyo3::types::PyInt::new(py, n);
            let py_int = |n: i64| pyo3::types::PyInt::new(py, n);
            let py_u64 = |n: u64| pyo3::types::PyInt::new(py, n);
            let py_f64 = |n: f64| pyo3::types::PyFloat::new(py, n);
            let py_bool = |b: bool| pyo3::types::PyBool::new(py, b);

            let sig_void_hr = DynComMethodSig::new();
            let sig_void = DynComMethodSig::new().void_return();
            let sig_sem_hr = DynComMethodSig::new().semantic_hresult();
            let sig_get_bool = DynComMethodSig::new()
                .add_out(&DynComType::bool_type())
                .unwrap();
            let sig_get_wbool = DynComMethodSig::new()
                .add_out(&DynComType::win32_bool())
                .unwrap();
            let sig_get_u16 = DynComMethodSig::new().add_out(&DynComType::u16()).unwrap();
            let sig_get_i32 = DynComMethodSig::new().add_out(&DynComType::i32()).unwrap();
            let sig_get_u32_direct = DynComMethodSig::new().direct(&DynComType::u32()).unwrap();
            let sig_get_i64 = DynComMethodSig::new().add_out(&DynComType::i64()).unwrap();
            let sig_get_u64 = DynComMethodSig::new().add_out(&DynComType::u64()).unwrap();
            let sig_get_f32 = DynComMethodSig::new().add_out(&DynComType::f32()).unwrap();
            let sig_get_f64 = DynComMethodSig::new().add_out(&DynComType::f64()).unwrap();
            let sig_set_i32 = DynComMethodSig::new().add_in(&DynComType::i32()).unwrap();
            let sig_set_u32_void = DynComMethodSig::new()
                .add_in(&DynComType::u32())
                .unwrap()
                .void_return();
            let sig_set_f32 = DynComMethodSig::new().add_in(&DynComType::f32()).unwrap();
            let sig_set_wbool = DynComMethodSig::new()
                .add_in(&DynComType::win32_bool())
                .unwrap();
            let sig_set_handle = DynComMethodSig::new()
                .add_in(&DynComType::handle_value())
                .unwrap();
            let sig_u32_to_u32 = DynComMethodSig::new()
                .add_in(&DynComType::u32())
                .unwrap()
                .add_out(&DynComType::u32())
                .unwrap();
            let sig_u32_to_f32 = DynComMethodSig::new()
                .add_in(&DynComType::u32())
                .unwrap()
                .add_out(&DynComType::f32())
                .unwrap();
            let sig_scalar1_sem = DynComMethodSig::new()
                .add_in(&DynComType::u32())
                .unwrap()
                .semantic_hresult();
            let sig_scalar2 = DynComMethodSig::new()
                .add_in(&DynComType::i64())
                .unwrap()
                .add_in(&DynComType::u32())
                .unwrap()
                .add_out(&DynComType::u64())
                .unwrap();
            let sig_scalar3 = DynComMethodSig::new()
                .add_in(&DynComType::handle_value())
                .unwrap()
                .add_in(&DynComType::u64())
                .unwrap()
                .add_in(&DynComType::u64())
                .unwrap();
            let sig_fail_ei = DynComMethodSig::new();

            let iface = DynComInterface::register_iunknown(
                "Test.IFastComSink".to_owned(),
                pyo3::types::PyString::new(py, iid_str).as_any(),
            )
            .unwrap()
            .add_method_at(slot(3).as_any(), "VoidHr".into(), &sig_void_hr)
            .unwrap()
            .add_method_at(slot(4).as_any(), "Void".into(), &sig_void)
            .unwrap()
            .add_method_at(slot(5).as_any(), "SemHr".into(), &sig_sem_hr)
            .unwrap()
            .add_method_at(slot(6).as_any(), "GetBool".into(), &sig_get_bool)
            .unwrap()
            .add_method_at(slot(7).as_any(), "GetWBool".into(), &sig_get_wbool)
            .unwrap()
            .add_method_at(slot(8).as_any(), "GetU16".into(), &sig_get_u16)
            .unwrap()
            .add_method_at(slot(9).as_any(), "GetI32".into(), &sig_get_i32)
            .unwrap()
            .add_method_at(
                slot(10).as_any(),
                "GetU32Direct".into(),
                &sig_get_u32_direct,
            )
            .unwrap()
            .add_method_at(slot(11).as_any(), "GetI64".into(), &sig_get_i64)
            .unwrap()
            .add_method_at(slot(12).as_any(), "GetU64".into(), &sig_get_u64)
            .unwrap()
            .add_method_at(slot(13).as_any(), "GetF32".into(), &sig_get_f32)
            .unwrap()
            .add_method_at(slot(14).as_any(), "GetF64".into(), &sig_get_f64)
            .unwrap()
            .add_method_at(slot(15).as_any(), "SetI32".into(), &sig_set_i32)
            .unwrap()
            .add_method_at(slot(16).as_any(), "SetU32Void".into(), &sig_set_u32_void)
            .unwrap()
            .add_method_at(slot(17).as_any(), "SetF32".into(), &sig_set_f32)
            .unwrap()
            .add_method_at(slot(18).as_any(), "SetWBool".into(), &sig_set_wbool)
            .unwrap()
            .add_method_at(slot(19).as_any(), "SetHandle".into(), &sig_set_handle)
            .unwrap()
            .add_method_at(slot(20).as_any(), "U32ToU32".into(), &sig_u32_to_u32)
            .unwrap()
            .add_method_at(slot(21).as_any(), "U32ToF32".into(), &sig_u32_to_f32)
            .unwrap()
            .add_method_at(slot(22).as_any(), "Scalar1Sem".into(), &sig_scalar1_sem)
            .unwrap()
            .add_method_at(slot(23).as_any(), "Scalar2".into(), &sig_scalar2)
            .unwrap()
            .add_method_at(slot(24).as_any(), "Scalar3".into(), &sig_scalar3)
            .unwrap()
            .add_method_at(slot(25).as_any(), "FailEi".into(), &sig_fail_ei)
            .unwrap();

            let gil_held_observed = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let gil_flag = Arc::clone(&gil_held_observed);
            let sink_unk = dynwinrt::com::create_sink(
                &iface.inner,
                Arc::new(move |_iid, s, args, _contract| {
                    #[cfg(not(Py_GIL_DISABLED))]
                    if unsafe { ffi::PyGILState_Check() } != 0 {
                        gil_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                    let _ = &gil_flag;
                    match s {
                        3 | 4 => dynwinrt::com::SinkCallbackResult::hresult(windows::core::HRESULT(0)),
                        5 => dynwinrt::com::SinkCallbackResult::hresult(windows::core::HRESULT(1)),
                        6 => dynwinrt::com::SinkCallbackResult::with_output(
                            windows::core::HRESULT(0),
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Bool(true)),
                        ),
                        7 => dynwinrt::com::SinkCallbackResult::with_output(
                            windows::core::HRESULT(0),
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I32(1)),
                        ),
                        8 => dynwinrt::com::SinkCallbackResult::with_output(
                            windows::core::HRESULT(0),
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U16(0x1234)),
                        ),
                        9 => dynwinrt::com::SinkCallbackResult::with_output(
                            windows::core::HRESULT(0),
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I32(-42)),
                        ),
                        10 => dynwinrt::com::SinkCallbackResult::with_return(
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U32(9001)),
                        ),
                        11 => dynwinrt::com::SinkCallbackResult::with_output(
                            windows::core::HRESULT(0),
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I64(-9_000_000_000)),
                        ),
                        12 => dynwinrt::com::SinkCallbackResult::with_output(
                            windows::core::HRESULT(0),
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U64(18_000_000_000)),
                        ),
                        13 => dynwinrt::com::SinkCallbackResult::with_output(
                            windows::core::HRESULT(0),
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::F32(0.5)),
                        ),
                        14 => dynwinrt::com::SinkCallbackResult::with_output(
                            windows::core::HRESULT(0),
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::F64(3.25)),
                        ),
                        15 => {
                            assert!(matches!(args[0], dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I32(-7))));
                            dynwinrt::com::SinkCallbackResult::hresult(windows::core::HRESULT(0))
                        }
                        16 => {
                            assert!(matches!(args[0], dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U32(55))));
                            dynwinrt::com::SinkCallbackResult::hresult(windows::core::HRESULT(0))
                        }
                        17 => {
                            assert!(matches!(args[0], dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::F32(v)) if (v - 0.25).abs() < 1e-6));
                            dynwinrt::com::SinkCallbackResult::hresult(windows::core::HRESULT(0))
                        }
                        18 => {
                            assert!(matches!(args[0], dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I32(1))));
                            dynwinrt::com::SinkCallbackResult::hresult(windows::core::HRESULT(0))
                        }
                        19 => {
                            assert!(matches!(args[0], dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(p)) if p as usize == 0x1234));
                            dynwinrt::com::SinkCallbackResult::hresult(windows::core::HRESULT(0))
                        }
                        20 => {
                            let dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U32(n)) = args[0] else {
                                panic!("expected u32");
                            };
                            dynwinrt::com::SinkCallbackResult::with_output(
                                windows::core::HRESULT(0),
                                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U32(n + 10)),
                            )
                        }
                        21 => {
                            let dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U32(n)) = args[0] else {
                                panic!("expected u32");
                            };
                            dynwinrt::com::SinkCallbackResult::with_output(
                                windows::core::HRESULT(0),
                                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::F32(n as f32 * 0.5)),
                            )
                        }
                        22 => {
                            let dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U32(n)) = args[0] else {
                                panic!("expected u32");
                            };
                            dynwinrt::com::SinkCallbackResult::hresult(windows::core::HRESULT(i32::from(n == 0)))
                        }
                        23 => {
                            let dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I64(a)) = args[0] else {
                                panic!("expected i64");
                            };
                            let dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U32(b)) = args[1] else {
                                panic!("expected u32");
                            };
                            dynwinrt::com::SinkCallbackResult::with_output(
                                windows::core::HRESULT(0),
                                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U64((a as u64) + u64::from(b))),
                            )
                        }
                        24 => {
                            assert!(matches!(args[0], dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(p)) if p as usize == 0x44));
                            assert!(matches!(args[1], dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U64(30))));
                            assert!(matches!(args[2], dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U64(100))));
                            dynwinrt::com::SinkCallbackResult::hresult(windows::core::HRESULT(0))
                        }
                        25 => {
                            let created = dynwinrt::com::create_error_info().unwrap();
                            let creator: windows::Win32::System::Ole::ICreateErrorInfo =
                                created.as_object().unwrap().cast().unwrap();
                            let src: Vec<u16> = "DynWinRT.FastPath".encode_utf16().chain(Some(0)).collect();
                            let desc: Vec<u16> = "Fast path COM failure".encode_utf16().chain(Some(0)).collect();
                            unsafe {
                                creator.SetSource(windows::core::PCWSTR(src.as_ptr())).unwrap();
                                creator.SetDescription(windows::core::PCWSTR(desc.as_ptr())).unwrap();
                            }
                            dynwinrt::com::set_error_info(Some(&created)).unwrap();
                            dynwinrt::com::SinkCallbackResult::hresult(windows::core::HRESULT(
                                0x80004005u32 as i32,
                            ))
                        }
                        other => panic!("unexpected slot {other}"),
                    }
                }),
            )
            .expect("create_sink");

            let receiver = Py::new(py, DynComValue::from_com_object(sink_unk).unwrap()).unwrap();
            let recv = receiver.bind(py);

            iface
                .method(slot(3).as_any())
                .unwrap()
                .invoke_void_hr(py, recv)
                .unwrap();
            iface
                .method(slot(4).as_any())
                .unwrap()
                .invoke_void(py, recv)
                .unwrap();
            assert_eq!(
                iface
                    .method(slot(5).as_any())
                    .unwrap()
                    .invoke_semantic_hr(py, recv)
                    .unwrap(),
                1
            );
            assert!(
                iface
                    .method(slot(6).as_any())
                    .unwrap()
                    .get_bool(py, recv)
                    .unwrap()
            );
            assert!(
                iface
                    .method(slot(7).as_any())
                    .unwrap()
                    .get_win32_bool(py, recv)
                    .unwrap()
            );
            assert_eq!(
                iface
                    .method(slot(8).as_any())
                    .unwrap()
                    .get_u16(py, recv)
                    .unwrap(),
                0x1234
            );
            assert_eq!(
                iface
                    .method(slot(9).as_any())
                    .unwrap()
                    .get_i32(py, recv)
                    .unwrap(),
                -42
            );
            assert_eq!(
                iface
                    .method(slot(10).as_any())
                    .unwrap()
                    .get_u32(py, recv)
                    .unwrap(),
                9001
            );
            assert_eq!(
                iface
                    .method(slot(11).as_any())
                    .unwrap()
                    .get_i64(py, recv)
                    .unwrap(),
                -9_000_000_000
            );
            assert_eq!(
                iface
                    .method(slot(12).as_any())
                    .unwrap()
                    .get_u64(py, recv)
                    .unwrap(),
                18_000_000_000
            );
            assert!(
                (iface
                    .method(slot(13).as_any())
                    .unwrap()
                    .get_f32(py, recv)
                    .unwrap()
                    - 0.5)
                    .abs()
                    < 1e-6
            );
            assert!(
                (iface
                    .method(slot(14).as_any())
                    .unwrap()
                    .get_f64(py, recv)
                    .unwrap()
                    - 3.25)
                    .abs()
                    < 1e-12
            );
            iface
                .method(slot(15).as_any())
                .unwrap()
                .invoke_i32_void(py, recv, py_int(-7).as_any())
                .unwrap();
            iface
                .method(slot(16).as_any())
                .unwrap()
                .invoke_u32_void(py, recv, py_int(55).as_any())
                .unwrap();
            iface
                .method(slot(17).as_any())
                .unwrap()
                .invoke_f32_void(py, recv, py_f64(0.25).as_any())
                .unwrap();
            iface
                .method(slot(18).as_any())
                .unwrap()
                .invoke_win32_bool_void(py, recv, py_bool(true).as_any())
                .unwrap();
            iface
                .method(slot(19).as_any())
                .unwrap()
                .invoke_handle_void(py, recv, py_int(0x1234).as_any())
                .unwrap();
            assert_eq!(
                iface
                    .method(slot(20).as_any())
                    .unwrap()
                    .invoke_u32_to_u32(py, recv, py_int(7).as_any())
                    .unwrap(),
                17
            );
            assert!(
                (iface
                    .method(slot(21).as_any())
                    .unwrap()
                    .invoke_u32_to_f32(py, recv, py_int(3).as_any())
                    .unwrap()
                    - 1.5)
                    .abs()
                    < 1e-6
            );
            assert_eq!(
                iface
                    .method(slot(22).as_any())
                    .unwrap()
                    .invoke_scalar1(py, recv, py_int(0).as_any())
                    .unwrap()
                    .extract::<i32>(py)
                    .unwrap(),
                1
            );
            assert_eq!(
                iface
                    .method(slot(23).as_any())
                    .unwrap()
                    .invoke_scalar2(py, recv, py_int(100).as_any(), py_int(23).as_any())
                    .unwrap()
                    .extract::<u64>(py)
                    .unwrap(),
                123
            );
            assert!(
                iface
                    .method(slot(24).as_any())
                    .unwrap()
                    .invoke_scalar3(
                        py,
                        recv,
                        py_int(0x44).as_any(),
                        py_u64(30).as_any(),
                        py_u64(100).as_any()
                    )
                    .unwrap()
                    .is_none(py)
            );
            assert!(
                !gil_held_observed.load(std::sync::atomic::Ordering::SeqCst),
                "COM fast paths MUST release the GIL before native vtable dispatch"
            );

            // Rich IErrorInfo propagation through fast path.
            let err = iface
                .method(slot(25).as_any())
                .unwrap()
                .invoke_void_hr(py, recv)
                .err()
                .expect("FailEi must raise OSError");
            assert!(err.is_instance_of::<PyOSError>(py));
            assert!(err.to_string().contains("DynWinRT.FastPath"));
            assert!(err.to_string().contains("Fast path COM failure"));
            assert!(get_error_info(py).unwrap().is_none());

            // Fail-closed contract checks: mismatched signatures MUST reject before dispatch.
            assert!(
                iface
                    .method(slot(4).as_any())
                    .unwrap()
                    .invoke_void_hr(py, recv)
                    .is_err()
            );
            assert!(
                iface
                    .method(slot(3).as_any())
                    .unwrap()
                    .invoke_void(py, recv)
                    .is_err()
            );
            assert!(
                iface
                    .method(slot(5).as_any())
                    .unwrap()
                    .get_i32(py, recv)
                    .is_err()
            );
            assert!(
                iface
                    .method(slot(9).as_any())
                    .unwrap()
                    .get_u32(py, recv)
                    .is_err()
            );
            assert!(
                iface
                    .method(slot(9).as_any())
                    .unwrap()
                    .get_win32_bool(py, recv)
                    .is_err()
            );
            assert!(
                iface
                    .method(slot(7).as_any())
                    .unwrap()
                    .get_bool(py, recv)
                    .is_err()
            );
            assert!(
                iface
                    .method(slot(7).as_any())
                    .unwrap()
                    .get_i32(py, recv)
                    .is_err()
            );
            assert!(
                iface
                    .method(slot(6).as_any())
                    .unwrap()
                    .get_win32_bool(py, recv)
                    .is_err()
            );
            assert!(
                iface
                    .method(slot(15).as_any())
                    .unwrap()
                    .invoke_u32_void(py, recv, py_int(1).as_any())
                    .is_err()
            );
            assert!(
                iface
                    .method(slot(15).as_any())
                    .unwrap()
                    .invoke_i32_void(py, recv, py_bool(true).as_any())
                    .is_err()
            );
            assert!(
                iface
                    .method(slot(23).as_any())
                    .unwrap()
                    .invoke_scalar1(py, recv, py_int(1).as_any())
                    .is_err()
            );

            // Non-scalar / nullable / InOut / OwnedHandle / SemanticHResult+Out signatures MUST NOT get fast_contract.
            assert!(
                DynComMethodSig::new()
                    .add_nullable_in(&DynComType::data_pointer())
                    .unwrap()
                    .contract_meta()
                    .fast_contract
                    .is_none()
            );
            assert!(
                DynComMethodSig::new()
                    .add_in_out(&DynComType::i32())
                    .unwrap()
                    .contract_meta()
                    .fast_contract
                    .is_none()
            );
            assert!(
                DynComMethodSig::new()
                    .add_optional_out(&DynComType::i32())
                    .unwrap()
                    .contract_meta()
                    .fast_contract
                    .is_none()
            );
            assert!(
                DynComMethodSig::new()
                    .add_out(&DynComType::delete_object_handle())
                    .unwrap()
                    .contract_meta()
                    .fast_contract
                    .is_none()
            );
            assert!(
                DynComMethodSig::new()
                    .add_out(&DynComType::bstr(false))
                    .unwrap()
                    .contract_meta()
                    .fast_contract
                    .is_none()
            );
            assert!(
                DynComMethodSig::new()
                    .add_out(&DynComType::u32())
                    .unwrap()
                    .semantic_hresult()
                    .contract_meta()
                    .fast_contract
                    .is_none()
            );
            assert!(
                DynComMethodSig::new()
                    .add_out(&DynComType::u32())
                    .unwrap()
                    .direct(&DynComType::u32())
                    .unwrap()
                    .contract_meta()
                    .fast_contract
                    .is_none()
            );
            assert!(
                DynComMethodSig::new()
                    .add_in(&DynComType::format_etc())
                    .unwrap()
                    .add_out(&DynComType::format_etc())
                    .unwrap()
                    .canonical_format_etc_result(py_int(0).as_any(), py_int(1).as_any())
                    .unwrap()
                    .contract_meta()
                    .fast_contract
                    .is_none()
            );

            receiver.borrow(py).release_for_test(py).expect("release");
            apt.dispose().expect("dispose");
        });
    }

    #[test]
    fn late_owner_check_rejects_apartment_change_from_sequence_and_scalar_arg_callbacks() {
        use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
        use windows::Win32::System::Com::{
            COINIT_APARTMENTTHREADED as WIN_STA, CoInitializeEx, CoUninitialize,
        };

        let handle = thread::spawn(move || {
            Python::initialize();
            Python::attach(|py| {
                unsafe {
                    CoInitializeEx(None, WIN_STA)
                        .ok()
                        .expect("CoInitializeEx STA")
                };
                let dispatched = Arc::new(AtomicBool::new(false));
                let dispatched_sink = Arc::clone(&dispatched);

                let iid_str = "d904a520-61b2-4e7a-9b34-1847f6c1a2e0";
                let slot3 = pyo3::types::PyInt::new(py, 3usize);
                let slot4 = pyo3::types::PyInt::new(py, 4usize);
                let sig_set_i32 = DynComMethodSig::new().add_in(&DynComType::i32()).unwrap();
                let sig_scalar2 = DynComMethodSig::new()
                    .add_in(&DynComType::i64())
                    .unwrap()
                    .add_in(&DynComType::u32())
                    .unwrap()
                    .add_out(&DynComType::u64())
                    .unwrap();
                let iface = DynComInterface::register_iunknown(
                    "Test.ILateOwnerSink".to_owned(),
                    pyo3::types::PyString::new(py, iid_str).as_any(),
                )
                .unwrap()
                .add_method_at(slot3.as_any(), "SetI32".into(), &sig_set_i32)
                .unwrap()
                .add_method_at(slot4.as_any(), "Scalar2".into(), &sig_scalar2)
                .unwrap();

                let sink_unk = dynwinrt::com::create_sink(
                    &iface.inner,
                    Arc::new(move |_iid, slot, _args, _contract| {
                        dispatched_sink.store(true, AtomicOrdering::SeqCst);
                        if slot == 4 {
                            dynwinrt::com::SinkCallbackResult::with_output(
                                windows::core::HRESULT(0),
                                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U64(0)),
                            )
                        } else {
                            dynwinrt::com::SinkCallbackResult::hresult(windows::core::HRESULT(0))
                        }
                    }),
                )
                .expect("create_sink");

                // Also build a conforming IDispatch vtable at slot 6 so invoke_dispatch is tested.
                let disp_dispatched = Arc::new(AtomicBool::new(false));
                let disp_flag = Arc::clone(&disp_dispatched);
                let disp_slot6 = pyo3::types::PyInt::new(py, 6usize);
                let disp_sig = DynComMethodSig::new()
                    .add_in(&DynComType::i32())
                    .unwrap()
                    .add_in(&DynComType::refguid())
                    .unwrap()
                    .add_in(&DynComType::u32())
                    .unwrap()
                    .add_in(&DynComType::u16())
                    .unwrap()
                    .add_in(&DynComType::dispatch_params())
                    .unwrap()
                    .add_optional_out(&DynComType::variant())
                    .unwrap()
                    .add_optional_out(&DynComType::excep_info())
                    .unwrap()
                    .add_optional_out(&DynComType::u32())
                    .unwrap()
                    .capture_dispatch_invoke_hresult();
                let disp_iface = DynComInterface::register_iunknown(
                    "Test.ILateOwnerDispatch".to_owned(),
                    pyo3::types::PyString::new(py, "00020400-0000-0000-c000-000000000046").as_any(),
                )
                .unwrap()
                .add_method_at(disp_slot6.as_any(), "Invoke".into(), &disp_sig)
                .unwrap();

                #[repr(C)]
                struct ProbeDispatch {
                    vtable: *const windows::Win32::System::Com::IDispatch_Vtbl,
                    refs: std::sync::atomic::AtomicU32,
                    dispatched: Arc<AtomicBool>,
                }
                unsafe extern "system" fn pd_qi(
                    this: *mut c_void,
                    iid: *const windows::core::GUID,
                    out: *mut *mut c_void,
                ) -> windows::core::HRESULT {
                    if out.is_null() {
                        return E_POINTER;
                    }
                    let id = unsafe { *iid };
                    if id == IUnknown::IID || id == windows::Win32::System::Com::IDispatch::IID {
                        unsafe {
                            pd_addref(this);
                            *out = this;
                        }
                        return windows::core::HRESULT(0);
                    }
                    unsafe { *out = std::ptr::null_mut() };
                    E_NOINTERFACE
                }
                unsafe extern "system" fn pd_addref(this: *mut c_void) -> u32 {
                    unsafe { &*this.cast::<ProbeDispatch>() }
                        .refs
                        .fetch_add(1, AtomicOrdering::SeqCst)
                        + 1
                }
                unsafe extern "system" fn pd_release(this: *mut c_void) -> u32 {
                    let obj = unsafe { &*this.cast::<ProbeDispatch>() };
                    let rem = obj.refs.fetch_sub(1, AtomicOrdering::SeqCst) - 1;
                    if rem == 0 {
                        drop(unsafe { Box::from_raw(this.cast::<ProbeDispatch>()) });
                    }
                    rem
                }
                unsafe extern "system" fn pd_get_type_info_count(
                    _this: *mut c_void,
                    _pctinfo: *mut u32,
                ) -> windows::core::HRESULT {
                    windows::Win32::Foundation::E_NOTIMPL
                }
                unsafe extern "system" fn pd_get_type_info(
                    _this: *mut c_void,
                    _itinfo: u32,
                    _lcid: u32,
                    _pptinfo: *mut *mut c_void,
                ) -> windows::core::HRESULT {
                    windows::Win32::Foundation::E_NOTIMPL
                }
                unsafe extern "system" fn pd_get_ids(
                    _this: *mut c_void,
                    _riid: *const windows::core::GUID,
                    _rgsznames: *const windows::core::PCWSTR,
                    _cnames: u32,
                    _lcid: u32,
                    _rgdispid: *mut i32,
                ) -> windows::core::HRESULT {
                    windows::Win32::Foundation::E_NOTIMPL
                }
                unsafe extern "system" fn pd_invoke(
                    this: *mut c_void,
                    _dispid: i32,
                    _riid: *const windows::core::GUID,
                    _lcid: u32,
                    _wflags: windows::Win32::System::Com::DISPATCH_FLAGS,
                    _pdispparams: *const windows::Win32::System::Com::DISPPARAMS,
                    _pvarresult: *mut windows::Win32::System::Variant::VARIANT,
                    _pexcepinfo: *mut windows::Win32::System::Com::EXCEPINFO,
                    _puargerr: *mut u32,
                ) -> windows::core::HRESULT {
                    unsafe { &*this.cast::<ProbeDispatch>() }
                        .dispatched
                        .store(true, AtomicOrdering::SeqCst);
                    windows::core::HRESULT(0)
                }
                static PD_VTBL: windows::Win32::System::Com::IDispatch_Vtbl =
                    windows::Win32::System::Com::IDispatch_Vtbl {
                        base__: windows::core::IUnknown_Vtbl {
                            QueryInterface: pd_qi,
                            AddRef: pd_addref,
                            Release: pd_release,
                        },
                        GetTypeInfoCount: pd_get_type_info_count,
                        GetTypeInfo: pd_get_type_info,
                        GetIDsOfNames: pd_get_ids,
                        Invoke: pd_invoke,
                    };
                let disp_raw = Box::into_raw(Box::new(ProbeDispatch {
                    vtable: &PD_VTBL,
                    refs: std::sync::atomic::AtomicU32::new(1),
                    dispatched: disp_flag,
                }))
                .cast::<c_void>();
                let disp_unk = unsafe { IUnknown::from_raw(disp_raw) };

                let receiver =
                    Py::new(py, DynComValue::from_com_object(sink_unk).unwrap()).unwrap();
                let disp_receiver =
                    Py::new(py, DynComValue::from_com_object(disp_unk).unwrap()).unwrap();
                let arg_i32 = Py::new(
                    py,
                    DynComValue::new_scalar(
                        dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I32(7)),
                        crate::com_value::ComValueKind::I32,
                    ),
                )
                .unwrap();

                let helpers = pyo3::types::PyDict::new(py);
                py.run(
                    c"
import collections.abc, ctypes

ole32 = ctypes.WinDLL('ole32')
ole32.CoUninitialize.argtypes = []
ole32.CoUninitialize.restype = None

class UninitSeq(collections.abc.Sequence):
    def __init__(self, items):
        self._items = items
    def __len__(self):
        return len(self._items)
    def __getitem__(self, idx):
        if idx == 0:
            ole32.CoUninitialize()
        return self._items[idx]

class UninitIndex:
    def __init__(self, val):
        self._val = val
    def __index__(self):
        ole32.CoUninitialize()
        return self._val
",
                    Some(&helpers),
                    Some(&helpers),
                )
                .expect("define Python mutating callbacks");

                let uninit_seq_cls = helpers.get_item("UninitSeq").unwrap().unwrap();
                let uninit_idx_cls = helpers.get_item("UninitIndex").unwrap().unwrap();

                // 1. invoke(): Sequence.__getitem__ tears down STA after receiver pin
                let seq = uninit_seq_cls
                    .call1((pyo3::types::PyList::new(py, [arg_i32.clone_ref(py)]).unwrap(),))
                    .unwrap();
                let err = iface
                    .method(slot3.as_any())
                    .unwrap()
                    .invoke(py, receiver.bind(py), Some(&seq))
                    .err()
                    .expect("invoke() must fail closed after Sequence.__getitem__ CoUninitialize");
                assert!(
                    !dispatched.load(AtomicOrdering::SeqCst),
                    "invoke() must never enter vtable after apartment teardown: {err}"
                );
                unsafe { CoInitializeEx(None, WIN_STA).ok().expect("re-init STA") };

                // 2. invoke_all(): Sequence.__getitem__ tears down STA after receiver pin
                let seq2 = uninit_seq_cls
                    .call1((pyo3::types::PyList::new(py, [arg_i32.clone_ref(py)]).unwrap(),))
                    .unwrap();
                let err = iface
                    .method(slot3.as_any())
                    .unwrap()
                    .invoke_all(py, receiver.bind(py), Some(&seq2))
                    .err()
                    .expect(
                        "invoke_all() must fail closed after Sequence.__getitem__ CoUninitialize",
                    );
                assert!(
                    !dispatched.load(AtomicOrdering::SeqCst),
                    "invoke_all() must never enter vtable after apartment teardown: {err}"
                );
                unsafe { CoInitializeEx(None, WIN_STA).ok().expect("re-init STA") };

                // 3. invoke_dispatch(): Sequence.__getitem__ tears down STA after receiver pin
                let disp_params = Py::new(
                    py,
                    DynComValue::new_scalar(
                        dynwinrt::com::Value::DispatchParams(
                            dynwinrt::com::DispatchParamsValue::new(&[], &[]).unwrap(),
                        ),
                        crate::com_value::ComValueKind::DispatchParams,
                    ),
                )
                .unwrap();
                let disp_args = pyo3::types::PyList::new(
                    py,
                    [
                        Py::new(
                            py,
                            DynComValue::new_scalar(
                                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I32(1)),
                                crate::com_value::ComValueKind::I32,
                            ),
                        )
                        .unwrap(),
                        Py::new(
                            py,
                            DynComValue::new_scalar(
                                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(
                                    std::ptr::null_mut(),
                                )),
                                crate::com_value::ComValueKind::RefGuid,
                            ),
                        )
                        .unwrap(),
                        Py::new(
                            py,
                            DynComValue::new_scalar(
                                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U32(0)),
                                crate::com_value::ComValueKind::U32,
                            ),
                        )
                        .unwrap(),
                        Py::new(
                            py,
                            DynComValue::new_scalar(
                                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U16(1)),
                                crate::com_value::ComValueKind::U16,
                            ),
                        )
                        .unwrap(),
                        disp_params,
                        Py::new(
                            py,
                            DynComValue::new_scalar(
                                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Bool(false)),
                                crate::com_value::ComValueKind::Bool,
                            ),
                        )
                        .unwrap(),
                        Py::new(
                            py,
                            DynComValue::new_scalar(
                                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Bool(false)),
                                crate::com_value::ComValueKind::Bool,
                            ),
                        )
                        .unwrap(),
                        Py::new(
                            py,
                            DynComValue::new_scalar(
                                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Bool(false)),
                                crate::com_value::ComValueKind::Bool,
                            ),
                        )
                        .unwrap(),
                    ],
                )
                .unwrap();
                let seq_disp = uninit_seq_cls.call1((disp_args,)).unwrap();
                let err = disp_iface
                    .method(disp_slot6.as_any())
                    .unwrap()
                    .invoke_dispatch(py, disp_receiver.bind(py), Some(&seq_disp))
                    .err()
                    .expect(
                        "invoke_dispatch() must fail closed after Sequence.__getitem__ CoUninitialize",
                    );
                assert!(
                    !disp_dispatched.load(AtomicOrdering::SeqCst),
                    "invoke_dispatch() must never enter vtable after apartment teardown: {err}"
                );
                unsafe { CoInitializeEx(None, WIN_STA).ok().expect("re-init STA") };

                // 4. Scalar fast paths: __index__ tears down STA BEFORE pin_receiver_with_context
                let bad_idx = uninit_idx_cls.call1((12i32,)).unwrap();
                let err = iface
                    .method(slot3.as_any())
                    .unwrap()
                    .invoke_i32_void(py, receiver.bind(py), &bad_idx)
                    .err()
                    .expect("invoke_i32_void() must fail closed after __index__ CoUninitialize");
                assert!(
                    !dispatched.load(AtomicOrdering::SeqCst),
                    "invoke_i32_void() must never enter vtable after apartment teardown: {err}"
                );
                unsafe { CoInitializeEx(None, WIN_STA).ok().expect("re-init STA") };

                let bad_idx2 = uninit_idx_cls.call1((1u32,)).unwrap();
                let err = iface
                    .method(slot4.as_any())
                    .unwrap()
                    .invoke_scalar2(
                        py,
                        receiver.bind(py),
                        pyo3::types::PyInt::new(py, 10i64).as_any(),
                        &bad_idx2,
                    )
                    .err()
                    .expect("invoke_scalar2() must fail closed after __index__ CoUninitialize");
                assert!(
                    !dispatched.load(AtomicOrdering::SeqCst),
                    "invoke_scalar2() must never enter vtable after apartment teardown: {err}"
                );
                unsafe { CoInitializeEx(None, WIN_STA).ok().expect("re-init STA") };

                receiver.borrow(py).release_for_test(py).expect("release");
                disp_receiver
                    .borrow(py)
                    .release_for_test(py)
                    .expect("release dispatch");
                unsafe { CoUninitialize() };
            });
        });
        handle.join().expect("late owner verification worker");
    }

    #[test]
    fn error_info_is_captured_and_released_off_gil_before_cleanup_drops() {
        use std::sync::atomic::{AtomicI32, AtomicU32, AtomicUsize, Ordering as AtomicOrdering};
        use windows::Win32::System::Com::{IErrorInfo, IErrorInfo_Vtbl, SetErrorInfo};

        #[derive(Default)]
        struct ErrorInfoStats {
            seq: AtomicUsize,
            get_source_calls: AtomicU32,
            get_description_calls: AtomicU32,
            final_release_calls: AtomicU32,
            gil_on_get_source: AtomicI32,
            gil_on_get_description: AtomicI32,
            gil_on_final_release: AtomicI32,
            get_description_seq: AtomicUsize,
            final_release_seq: AtomicUsize,
            cleanup_release_seq: AtomicUsize,
        }

        #[repr(C)]
        struct GilCheckingErrorInfo {
            vtable: *const IErrorInfo_Vtbl,
            refs: AtomicU32,
            stats: Arc<ErrorInfoStats>,
        }

        unsafe extern "system" fn ei_qi(
            this: *mut c_void,
            iid: *const windows::core::GUID,
            out: *mut *mut c_void,
        ) -> windows::core::HRESULT {
            if out.is_null() {
                return E_POINTER;
            }
            let id = unsafe { *iid };
            if id == IUnknown::IID || id == IErrorInfo::IID {
                unsafe {
                    ei_addref(this);
                    *out = this;
                }
                return windows::core::HRESULT(0);
            }
            unsafe { *out = std::ptr::null_mut() };
            E_NOINTERFACE
        }
        unsafe extern "system" fn ei_addref(this: *mut c_void) -> u32 {
            unsafe { &*this.cast::<GilCheckingErrorInfo>() }
                .refs
                .fetch_add(1, AtomicOrdering::SeqCst)
                + 1
        }
        unsafe extern "system" fn ei_release(this: *mut c_void) -> u32 {
            let obj = unsafe { &*this.cast::<GilCheckingErrorInfo>() };
            let rem = obj.refs.fetch_sub(1, AtomicOrdering::SeqCst) - 1;
            if rem == 0 {
                #[cfg(not(Py_GIL_DISABLED))]
                let held = unsafe { ffi::PyGILState_Check() };
                #[cfg(Py_GIL_DISABLED)]
                let held = 0;
                obj.stats
                    .gil_on_final_release
                    .store(held, AtomicOrdering::SeqCst);
                let step = obj.stats.seq.fetch_add(1, AtomicOrdering::SeqCst) + 1;
                obj.stats
                    .final_release_seq
                    .store(step, AtomicOrdering::SeqCst);
                obj.stats
                    .final_release_calls
                    .fetch_add(1, AtomicOrdering::SeqCst);
                drop(unsafe { Box::from_raw(this.cast::<GilCheckingErrorInfo>()) });
            }
            rem
        }
        unsafe extern "system" fn ei_get_guid(
            _this: *mut c_void,
            pguid: *mut windows::core::GUID,
        ) -> windows::core::HRESULT {
            if !pguid.is_null() {
                unsafe { *pguid = windows::core::GUID::zeroed() };
            }
            windows::core::HRESULT(0)
        }
        unsafe extern "system" fn ei_get_source(
            this: *mut c_void,
            pbstr: *mut *mut c_void,
        ) -> windows::core::HRESULT {
            let obj = unsafe { &*this.cast::<GilCheckingErrorInfo>() };
            #[cfg(not(Py_GIL_DISABLED))]
            let held = unsafe { ffi::PyGILState_Check() };
            #[cfg(Py_GIL_DISABLED)]
            let held = 0;
            obj.stats
                .gil_on_get_source
                .store(held, AtomicOrdering::SeqCst);
            obj.stats
                .get_source_calls
                .fetch_add(1, AtomicOrdering::SeqCst);
            if !pbstr.is_null() {
                let b = windows::core::BSTR::from("DynWinRT.OffGilErrorInfo");
                unsafe { *pbstr = b.into_raw().cast_mut().cast() };
            }
            windows::core::HRESULT(0)
        }
        unsafe extern "system" fn ei_get_description(
            this: *mut c_void,
            pbstr: *mut *mut c_void,
        ) -> windows::core::HRESULT {
            let obj = unsafe { &*this.cast::<GilCheckingErrorInfo>() };
            #[cfg(not(Py_GIL_DISABLED))]
            let held = unsafe { ffi::PyGILState_Check() };
            #[cfg(Py_GIL_DISABLED)]
            let held = 0;
            obj.stats
                .gil_on_get_description
                .store(held, AtomicOrdering::SeqCst);
            let step = obj.stats.seq.fetch_add(1, AtomicOrdering::SeqCst) + 1;
            obj.stats
                .get_description_seq
                .store(step, AtomicOrdering::SeqCst);
            obj.stats
                .get_description_calls
                .fetch_add(1, AtomicOrdering::SeqCst);
            if !pbstr.is_null() {
                let b = windows::core::BSTR::from("IErrorInfo captured strictly off-GIL");
                unsafe { *pbstr = b.into_raw().cast_mut().cast() };
            }
            windows::core::HRESULT(0)
        }
        unsafe extern "system" fn ei_get_help_file(
            _this: *mut c_void,
            pbstr: *mut *mut c_void,
        ) -> windows::core::HRESULT {
            if !pbstr.is_null() {
                unsafe { *pbstr = std::ptr::null_mut() };
            }
            windows::core::HRESULT(0)
        }
        unsafe extern "system" fn ei_get_help_context(
            _this: *mut c_void,
            pdw: *mut u32,
        ) -> windows::core::HRESULT {
            if !pdw.is_null() {
                unsafe { *pdw = 0 };
            }
            windows::core::HRESULT(0)
        }

        static EI_VTBL: IErrorInfo_Vtbl = IErrorInfo_Vtbl {
            base__: windows::core::IUnknown_Vtbl {
                QueryInterface: ei_qi,
                AddRef: ei_addref,
                Release: ei_release,
            },
            GetGUID: ei_get_guid,
            GetSource: ei_get_source,
            GetDescription: ei_get_description,
            GetHelpFile: ei_get_help_file,
            GetHelpContext: ei_get_help_context,
        };

        // COM argument whose Release() actively clobbers TLS IErrorInfo and records its sequence.
        #[repr(C)]
        struct ClobberingArg {
            vtable: *const windows::core::IUnknown_Vtbl,
            refs: AtomicU32,
            stats: Arc<ErrorInfoStats>,
            arm_clobber: AtomicU32,
        }
        unsafe extern "system" fn ca_qi(
            this: *mut c_void,
            iid: *const windows::core::GUID,
            out: *mut *mut c_void,
        ) -> windows::core::HRESULT {
            if out.is_null() {
                return E_POINTER;
            }
            if !iid.is_null() && unsafe { *iid } == IUnknown::IID {
                unsafe {
                    ca_addref(this);
                    *out = this;
                }
                return windows::core::HRESULT(0);
            }
            unsafe { *out = std::ptr::null_mut() };
            E_NOINTERFACE
        }
        unsafe extern "system" fn ca_addref(this: *mut c_void) -> u32 {
            unsafe { &*this.cast::<ClobberingArg>() }
                .refs
                .fetch_add(1, AtomicOrdering::SeqCst)
                + 1
        }
        unsafe extern "system" fn ca_release(this: *mut c_void) -> u32 {
            let obj = unsafe { &*this.cast::<ClobberingArg>() };
            if obj.arm_clobber.swap(0, AtomicOrdering::SeqCst) != 0 {
                let _ = unsafe { SetErrorInfo(0, None) };
                let step = obj.stats.seq.fetch_add(1, AtomicOrdering::SeqCst) + 1;
                obj.stats
                    .cleanup_release_seq
                    .store(step, AtomicOrdering::SeqCst);
            }
            let rem = obj.refs.fetch_sub(1, AtomicOrdering::SeqCst) - 1;
            if rem == 0 {
                drop(unsafe { Box::from_raw(this.cast::<ClobberingArg>()) });
            }
            rem
        }
        static CA_VTBL: windows::core::IUnknown_Vtbl = windows::core::IUnknown_Vtbl {
            QueryInterface: ca_qi,
            AddRef: ca_addref,
            Release: ca_release,
        };

        let install_custom_ei = |stats: &Arc<ErrorInfoStats>| {
            let raw = Box::into_raw(Box::new(GilCheckingErrorInfo {
                vtable: &EI_VTBL,
                refs: AtomicU32::new(1),
                stats: Arc::clone(stats),
            }))
            .cast::<c_void>();
            let ei = unsafe { IErrorInfo::from_raw(raw) };
            unsafe { SetErrorInfo(0, &ei).expect("SetErrorInfo") };
            drop(ei);
        };

        let handle = thread::spawn(move || {
            Python::initialize();
            Python::attach(|py| {
                let mut apt = dynwinrt::com::enter_com_apartment(
                    dynwinrt::com::ApartmentType::SingleThreaded,
                )
                .expect("enter_com_apartment")
                .into_explicit();

                // Part A: Live failing C-ABI COM object via BOTH invoke_void_hr() (fast path)
                // and invoke() with a TLS-clobbering COM argument (general path). Using a direct
                // C-ABI vtable ensures `[in]` `arg` is borrowed without callee AddRef/Release so
                // `ClobberingArg::Release` runs strictly during caller `drop(native_args)`.
                let stats_a = Arc::new(ErrorInfoStats::default());
                let test_iid =
                    windows::core::GUID::from_u128(0x3f8d7a10_2b91_4d4a_8c3e_9a712b5c4d01);

                #[repr(C)]
                struct FailingComVtbl {
                    base: windows::core::IUnknown_Vtbl,
                    fail_fast: unsafe extern "system" fn(*mut c_void) -> windows::core::HRESULT,
                    fail_with_arg: unsafe extern "system" fn(
                        *mut c_void,
                        *mut c_void,
                    )
                        -> windows::core::HRESULT,
                }
                #[repr(C)]
                struct FailingComObj {
                    vtable: *const FailingComVtbl,
                    refs: AtomicU32,
                    iid: windows::core::GUID,
                    stats: Arc<ErrorInfoStats>,
                }
                unsafe extern "system" fn fc_qi(
                    this: *mut c_void,
                    iid: *const windows::core::GUID,
                    out: *mut *mut c_void,
                ) -> windows::core::HRESULT {
                    if out.is_null() {
                        return E_POINTER;
                    }
                    let obj = unsafe { &*this.cast::<FailingComObj>() };
                    let id = unsafe { *iid };
                    if id == IUnknown::IID || id == obj.iid {
                        unsafe {
                            fc_addref(this);
                            *out = this;
                        }
                        return windows::core::HRESULT(0);
                    }
                    unsafe { *out = std::ptr::null_mut() };
                    E_NOINTERFACE
                }
                unsafe extern "system" fn fc_addref(this: *mut c_void) -> u32 {
                    unsafe { &*this.cast::<FailingComObj>() }
                        .refs
                        .fetch_add(1, AtomicOrdering::SeqCst)
                        + 1
                }
                unsafe extern "system" fn fc_release(this: *mut c_void) -> u32 {
                    let obj = unsafe { &*this.cast::<FailingComObj>() };
                    let rem = obj.refs.fetch_sub(1, AtomicOrdering::SeqCst) - 1;
                    if rem == 0 {
                        drop(unsafe { Box::from_raw(this.cast::<FailingComObj>()) });
                    }
                    rem
                }
                unsafe extern "system" fn fc_fail_fast(
                    this: *mut c_void,
                ) -> windows::core::HRESULT {
                    let obj = unsafe { &*this.cast::<FailingComObj>() };
                    let raw = Box::into_raw(Box::new(GilCheckingErrorInfo {
                        vtable: &EI_VTBL,
                        refs: AtomicU32::new(1),
                        stats: Arc::clone(&obj.stats),
                    }))
                    .cast::<c_void>();
                    let ei = unsafe { IErrorInfo::from_raw(raw) };
                    unsafe { SetErrorInfo(0, &ei).expect("SetErrorInfo") };
                    drop(ei);
                    windows::Win32::Foundation::E_FAIL
                }
                unsafe extern "system" fn fc_fail_with_arg(
                    this: *mut c_void,
                    arg: *mut c_void,
                ) -> windows::core::HRESULT {
                    let hr = unsafe { fc_fail_fast(this) };
                    if !arg.is_null() {
                        unsafe { &*arg.cast::<ClobberingArg>() }
                            .arm_clobber
                            .store(1, AtomicOrdering::SeqCst);
                    }
                    hr
                }
                static FC_VTBL: FailingComVtbl = FailingComVtbl {
                    base: windows::core::IUnknown_Vtbl {
                        QueryInterface: fc_qi,
                        AddRef: fc_addref,
                        Release: fc_release,
                    },
                    fail_fast: fc_fail_fast,
                    fail_with_arg: fc_fail_with_arg,
                };

                let slot3 = pyo3::types::PyInt::new(py, 3usize);
                let slot4 = pyo3::types::PyInt::new(py, 4usize);
                let sig_void_hr = DynComMethodSig::new();
                let sig_obj_in = DynComMethodSig::new()
                    .add_in(&DynComType::com_object())
                    .unwrap();
                let iface = DynComInterface::register_iunknown(
                    "Test.IOffGilErrorInfoSink".to_owned(),
                    pyo3::types::PyString::new(py, "3f8d7a10-2b91-4d4a-8c3e-9a712b5c4d01").as_any(),
                )
                .unwrap()
                .add_method_at(slot3.as_any(), "FailFast".into(), &sig_void_hr)
                .unwrap()
                .add_method_at(slot4.as_any(), "FailWithArg".into(), &sig_obj_in)
                .unwrap();

                let failing_raw = Box::into_raw(Box::new(FailingComObj {
                    vtable: &FC_VTBL,
                    refs: AtomicU32::new(1),
                    iid: test_iid,
                    stats: Arc::clone(&stats_a),
                }))
                .cast::<c_void>();
                let failing_unk = unsafe { IUnknown::from_raw(failing_raw) };

                let receiver =
                    Py::new(py, DynComValue::from_com_object(failing_unk).unwrap()).unwrap();

                // A1: Fast path `invoke_void_hr`
                let err = iface
                    .method(slot3.as_any())
                    .unwrap()
                    .invoke_void_hr(py, receiver.bind(py))
                    .err()
                    .expect("invoke_void_hr must fail");
                assert!(err.is_instance_of::<PyOSError>(py));
                assert!(
                    err.to_string().contains("DynWinRT.OffGilErrorInfo"),
                    "{err}"
                );
                assert!(
                    err.to_string()
                        .contains("IErrorInfo captured strictly off-GIL"),
                    "{err}"
                );
                assert_eq!(stats_a.get_source_calls.load(AtomicOrdering::SeqCst), 1);
                assert_eq!(
                    stats_a.get_description_calls.load(AtomicOrdering::SeqCst),
                    1
                );
                assert_eq!(stats_a.final_release_calls.load(AtomicOrdering::SeqCst), 1);
                assert_eq!(stats_a.gil_on_get_source.load(AtomicOrdering::SeqCst), 0);
                assert_eq!(
                    stats_a.gil_on_get_description.load(AtomicOrdering::SeqCst),
                    0
                );
                assert_eq!(stats_a.gil_on_final_release.load(AtomicOrdering::SeqCst), 0);
                assert!(get_error_info(py).unwrap().is_none());

                // A2: General `invoke` with COM argument whose cleanup Release clobbers TLS
                let arg_raw = Box::into_raw(Box::new(ClobberingArg {
                    vtable: &CA_VTBL,
                    refs: AtomicU32::new(1),
                    stats: Arc::clone(&stats_a),
                    arm_clobber: AtomicU32::new(0),
                }));
                let arg_unk = unsafe { IUnknown::from_raw(arg_raw.cast::<c_void>()) };
                let py_arg = Py::new(py, DynComValue::from_com_object(arg_unk).unwrap()).unwrap();
                let args = pyo3::types::PyList::new(py, [py_arg.clone_ref(py)]).unwrap();
                let err = iface
                    .method(slot4.as_any())
                    .unwrap()
                    .invoke(py, receiver.bind(py), Some(args.as_any()))
                    .err()
                    .expect("invoke with arg must fail");
                assert!(
                    err.to_string().contains("DynWinRT.OffGilErrorInfo"),
                    "{err}"
                );
                assert!(
                    err.to_string()
                        .contains("IErrorInfo captured strictly off-GIL"),
                    "{err}"
                );
                assert_eq!(
                    stats_a.get_description_calls.load(AtomicOrdering::SeqCst),
                    2
                );
                assert_eq!(stats_a.final_release_calls.load(AtomicOrdering::SeqCst), 2);
                assert_eq!(
                    stats_a.gil_on_get_description.load(AtomicOrdering::SeqCst),
                    0
                );
                assert_eq!(stats_a.gil_on_final_release.load(AtomicOrdering::SeqCst), 0);
                let desc_seq = stats_a.get_description_seq.load(AtomicOrdering::SeqCst);
                let rel_seq = stats_a.final_release_seq.load(AtomicOrdering::SeqCst);
                let cleanup_seq = stats_a.cleanup_release_seq.load(AtomicOrdering::SeqCst);
                assert!(
                    desc_seq > 0 && rel_seq > 0 && cleanup_seq > rel_seq && cleanup_seq > desc_seq,
                    "IErrorInfo capture/release must complete BEFORE arg cleanup Release (desc={desc_seq}, ei_rel={rel_seq}, cleanup={cleanup_seq})"
                );

                // Part B: Direct `DetachedComError::capture_off_gil` on a raw
                // `windows::core::Error::from_hresult(E_FAIL)` with custom IErrorInfo still on TLS,
                // proving capture_off_gil itself runs GetSource/GetDescription/Release strictly
                // off-GIL BEFORE simulated receiver_pin cleanup clobbers TLS, and `into_py_err()`
                // on-GIL invokes zero COM calls.
                let stats_b = Arc::new(ErrorInfoStats::default());
                let stats_b_in = Arc::clone(&stats_b);
                let detached_err = detach_native(py, (), move |_| {
                    install_custom_ei(&stats_b_in);
                    let err = DetachedComError::capture_off_gil(dynwinrt::Error::WindowsError(
                        windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL),
                    ));
                    // Simulate receiver_pin / cleanup clobbering TLS after capture_off_gil.
                    let _ = unsafe { SetErrorInfo(0, None) };
                    let step = stats_b_in.seq.fetch_add(1, AtomicOrdering::SeqCst) + 1;
                    stats_b_in
                        .cleanup_release_seq
                        .store(step, AtomicOrdering::SeqCst);
                    err
                });
                assert_eq!(stats_b.get_source_calls.load(AtomicOrdering::SeqCst), 1);
                assert_eq!(
                    stats_b.get_description_calls.load(AtomicOrdering::SeqCst),
                    1
                );
                assert_eq!(stats_b.final_release_calls.load(AtomicOrdering::SeqCst), 1);
                assert_eq!(stats_b.gil_on_get_source.load(AtomicOrdering::SeqCst), 0);
                assert_eq!(
                    stats_b.gil_on_get_description.load(AtomicOrdering::SeqCst),
                    0
                );
                assert_eq!(stats_b.gil_on_final_release.load(AtomicOrdering::SeqCst), 0);
                assert!(
                    stats_b.final_release_seq.load(AtomicOrdering::SeqCst)
                        < stats_b.cleanup_release_seq.load(AtomicOrdering::SeqCst)
                );

                // Converting DetachedComError -> PyErr on-GIL must NOT touch COM or IErrorInfo.
                let py_err = detached_err.into_py_err();
                assert!(py_err.is_instance_of::<PyOSError>(py));
                assert!(
                    py_err.to_string().contains("DynWinRT.OffGilErrorInfo"),
                    "{py_err}"
                );
                assert!(
                    py_err
                        .to_string()
                        .contains("IErrorInfo captured strictly off-GIL"),
                    "{py_err}"
                );
                assert_eq!(
                    stats_b.get_description_calls.load(AtomicOrdering::SeqCst),
                    1
                );
                assert_eq!(stats_b.final_release_calls.load(AtomicOrdering::SeqCst), 1);

                py_arg.borrow(py).release_for_test(py).expect("release arg");
                receiver.borrow(py).release_for_test(py).expect("release");
                apt.dispose().expect("dispose");
            });
        });
        handle.join().expect("off-GIL IErrorInfo capture worker");
    }

    #[test]
    fn guarded_admission_rejects_apartment_teardown_during_com_arg_addref() {
        use std::sync::atomic::{AtomicBool, AtomicU32, Ordering as AtomicOrdering};
        use windows::Win32::System::Com::{
            COINIT_APARTMENTTHREADED as WIN_STA, CoInitializeEx, CoUninitialize, DISPATCH_FLAGS,
            DISPPARAMS, EXCEPINFO, IDispatch, IDispatch_Vtbl,
        };

        // COM argument whose `IUnknown::AddRef` (or `QueryInterface` for a specific
        // target IID) calls `CoUninitialize()` when armed, simulating a reentrant
        // COM argument clone or QI mutating an externally managed apartment.
        let target_arg_iid = windows::core::GUID::from_u128(0x9a2e4d10_7f33_41b8_8c11_6b5a2f3e8c07);

        #[repr(C)]
        struct AddRefTeardownArg {
            vtable: *const windows::core::IUnknown_Vtbl,
            refs: AtomicU32,
            target_iid: windows::core::GUID,
            arm_addref_uninit: Arc<AtomicBool>,
            arm_qi_uninit: Arc<AtomicBool>,
            uninit_fired: Arc<AtomicU32>,
        }
        unsafe extern "system" fn ar_qi(
            this: *mut c_void,
            iid: *const windows::core::GUID,
            out: *mut *mut c_void,
        ) -> windows::core::HRESULT {
            if out.is_null() {
                return E_POINTER;
            }
            let obj = unsafe { &*this.cast::<AddRefTeardownArg>() };
            if !iid.is_null() {
                let requested = unsafe { *iid };
                if requested == obj.target_iid
                    && obj.arm_qi_uninit.swap(false, AtomicOrdering::SeqCst)
                {
                    unsafe { CoUninitialize() };
                    obj.uninit_fired.fetch_add(1, AtomicOrdering::SeqCst);
                }
                if requested == IUnknown::IID || requested == obj.target_iid {
                    unsafe {
                        ar_addref(this);
                        *out = this;
                    }
                    return windows::core::HRESULT(0);
                }
            }
            unsafe { *out = std::ptr::null_mut() };
            E_NOINTERFACE
        }
        unsafe extern "system" fn ar_addref(this: *mut c_void) -> u32 {
            let obj = unsafe { &*this.cast::<AddRefTeardownArg>() };
            if obj.arm_addref_uninit.swap(false, AtomicOrdering::SeqCst) {
                unsafe { CoUninitialize() };
                obj.uninit_fired.fetch_add(1, AtomicOrdering::SeqCst);
            }
            obj.refs.fetch_add(1, AtomicOrdering::SeqCst) + 1
        }
        unsafe extern "system" fn ar_release(this: *mut c_void) -> u32 {
            let obj = unsafe { &*this.cast::<AddRefTeardownArg>() };
            let rem = obj.refs.fetch_sub(1, AtomicOrdering::SeqCst) - 1;
            if rem == 0 {
                drop(unsafe { Box::from_raw(this.cast::<AddRefTeardownArg>()) });
            }
            rem
        }
        static AR_VTBL: windows::core::IUnknown_Vtbl = windows::core::IUnknown_Vtbl {
            QueryInterface: ar_qi,
            AddRef: ar_addref,
            Release: ar_release,
        };

        // Direct C-ABI receiver counting vtable slot 3/4 calls (`AcceptObj` / `AcceptTyped`).
        #[repr(C)]
        struct CountingRecvVtbl {
            base: windows::core::IUnknown_Vtbl,
            accept_obj:
                unsafe extern "system" fn(*mut c_void, *mut c_void) -> windows::core::HRESULT,
            accept_typed:
                unsafe extern "system" fn(*mut c_void, *mut c_void) -> windows::core::HRESULT,
        }
        #[repr(C)]
        struct CountingRecv {
            vtable: *const CountingRecvVtbl,
            refs: AtomicU32,
            iid: windows::core::GUID,
            vtable_calls: Arc<AtomicU32>,
        }
        unsafe extern "system" fn cr_qi(
            this: *mut c_void,
            iid: *const windows::core::GUID,
            out: *mut *mut c_void,
        ) -> windows::core::HRESULT {
            if out.is_null() {
                return E_POINTER;
            }
            let obj = unsafe { &*this.cast::<CountingRecv>() };
            let id = unsafe { *iid };
            if id == IUnknown::IID || id == obj.iid {
                unsafe {
                    cr_addref(this);
                    *out = this;
                }
                return windows::core::HRESULT(0);
            }
            unsafe { *out = std::ptr::null_mut() };
            E_NOINTERFACE
        }
        unsafe extern "system" fn cr_addref(this: *mut c_void) -> u32 {
            unsafe { &*this.cast::<CountingRecv>() }
                .refs
                .fetch_add(1, AtomicOrdering::SeqCst)
                + 1
        }
        unsafe extern "system" fn cr_release(this: *mut c_void) -> u32 {
            let obj = unsafe { &*this.cast::<CountingRecv>() };
            let rem = obj.refs.fetch_sub(1, AtomicOrdering::SeqCst) - 1;
            if rem == 0 {
                drop(unsafe { Box::from_raw(this.cast::<CountingRecv>()) });
            }
            rem
        }
        unsafe extern "system" fn cr_accept_obj(
            this: *mut c_void,
            _arg: *mut c_void,
        ) -> windows::core::HRESULT {
            unsafe { &*this.cast::<CountingRecv>() }
                .vtable_calls
                .fetch_add(1, AtomicOrdering::SeqCst);
            windows::core::HRESULT(0)
        }
        static CR_VTBL: CountingRecvVtbl = CountingRecvVtbl {
            base: windows::core::IUnknown_Vtbl {
                QueryInterface: cr_qi,
                AddRef: cr_addref,
                Release: cr_release,
            },
            accept_obj: cr_accept_obj,
            accept_typed: cr_accept_obj,
        };

        // Direct conforming `IDispatch` receiver counting slot 6 `Invoke` calls.
        #[repr(C)]
        struct CountingDispatch {
            vtable: *const IDispatch_Vtbl,
            refs: AtomicU32,
            vtable_calls: Arc<AtomicU32>,
        }
        unsafe extern "system" fn cd_qi(
            this: *mut c_void,
            iid: *const windows::core::GUID,
            out: *mut *mut c_void,
        ) -> windows::core::HRESULT {
            if out.is_null() {
                return E_POINTER;
            }
            let id = unsafe { *iid };
            if id == IUnknown::IID || id == IDispatch::IID {
                unsafe {
                    cd_addref(this);
                    *out = this;
                }
                return windows::core::HRESULT(0);
            }
            unsafe { *out = std::ptr::null_mut() };
            E_NOINTERFACE
        }
        unsafe extern "system" fn cd_addref(this: *mut c_void) -> u32 {
            unsafe { &*this.cast::<CountingDispatch>() }
                .refs
                .fetch_add(1, AtomicOrdering::SeqCst)
                + 1
        }
        unsafe extern "system" fn cd_release(this: *mut c_void) -> u32 {
            let obj = unsafe { &*this.cast::<CountingDispatch>() };
            let rem = obj.refs.fetch_sub(1, AtomicOrdering::SeqCst) - 1;
            if rem == 0 {
                drop(unsafe { Box::from_raw(this.cast::<CountingDispatch>()) });
            }
            rem
        }
        unsafe extern "system" fn cd_get_type_info_count(
            _this: *mut c_void,
            _pctinfo: *mut u32,
        ) -> windows::core::HRESULT {
            windows::Win32::Foundation::E_NOTIMPL
        }
        unsafe extern "system" fn cd_get_type_info(
            _this: *mut c_void,
            _itinfo: u32,
            _lcid: u32,
            _pptinfo: *mut *mut c_void,
        ) -> windows::core::HRESULT {
            windows::Win32::Foundation::E_NOTIMPL
        }
        unsafe extern "system" fn cd_get_ids(
            _this: *mut c_void,
            _riid: *const windows::core::GUID,
            _rgsznames: *const windows::core::PCWSTR,
            _cnames: u32,
            _lcid: u32,
            _rgdispid: *mut i32,
        ) -> windows::core::HRESULT {
            windows::Win32::Foundation::E_NOTIMPL
        }
        unsafe extern "system" fn cd_invoke(
            this: *mut c_void,
            _dispid: i32,
            _riid: *const windows::core::GUID,
            _lcid: u32,
            _wflags: DISPATCH_FLAGS,
            _pdispparams: *const DISPPARAMS,
            _pvarresult: *mut windows::Win32::System::Variant::VARIANT,
            _pexcepinfo: *mut EXCEPINFO,
            _puargerr: *mut u32,
        ) -> windows::core::HRESULT {
            unsafe { &*this.cast::<CountingDispatch>() }
                .vtable_calls
                .fetch_add(1, AtomicOrdering::SeqCst);
            windows::core::HRESULT(0)
        }
        static CD_VTBL: IDispatch_Vtbl = IDispatch_Vtbl {
            base__: windows::core::IUnknown_Vtbl {
                QueryInterface: cd_qi,
                AddRef: cd_addref,
                Release: cd_release,
            },
            GetTypeInfoCount: cd_get_type_info_count,
            GetTypeInfo: cd_get_type_info,
            GetIDsOfNames: cd_get_ids,
            Invoke: cd_invoke,
        };

        let handle = thread::spawn(move || {
            Python::initialize();
            Python::attach(|py| {
                unsafe {
                    CoInitializeEx(None, WIN_STA)
                        .ok()
                        .expect("CoInitializeEx STA")
                };

                let arm_addref_uninit = Arc::new(AtomicBool::new(false));
                let arm_qi_uninit = Arc::new(AtomicBool::new(false));
                let uninit_fired = Arc::new(AtomicU32::new(0));
                let vtable_calls = Arc::new(AtomicU32::new(0));
                let disp_vtable_calls = Arc::new(AtomicU32::new(0));

                let arg_raw = Box::into_raw(Box::new(AddRefTeardownArg {
                    vtable: &AR_VTBL,
                    refs: AtomicU32::new(1),
                    target_iid: target_arg_iid,
                    arm_addref_uninit: Arc::clone(&arm_addref_uninit),
                    arm_qi_uninit: Arc::clone(&arm_qi_uninit),
                    uninit_fired: Arc::clone(&uninit_fired),
                }))
                .cast::<c_void>();
                let arg_unk = unsafe { IUnknown::from_raw(arg_raw) };

                let recv_iid =
                    windows::core::GUID::from_u128(0x7c1f9b20_4e11_48b3_9e22_1a3f5c8d9e04);
                let recv_raw = Box::into_raw(Box::new(CountingRecv {
                    vtable: &CR_VTBL,
                    refs: AtomicU32::new(1),
                    iid: recv_iid,
                    vtable_calls: Arc::clone(&vtable_calls),
                }))
                .cast::<c_void>();
                let recv_unk = unsafe { IUnknown::from_raw(recv_raw) };

                let disp_raw = Box::into_raw(Box::new(CountingDispatch {
                    vtable: &CD_VTBL,
                    refs: AtomicU32::new(1),
                    vtable_calls: Arc::clone(&disp_vtable_calls),
                }))
                .cast::<c_void>();
                let disp_unk = unsafe { IUnknown::from_raw(disp_raw) };

                let py_arg = Py::new(py, DynComValue::from_com_object(arg_unk).unwrap()).unwrap();
                let py_recv = Py::new(py, DynComValue::from_com_object(recv_unk).unwrap()).unwrap();
                let py_disp = Py::new(py, DynComValue::from_com_object(disp_unk).unwrap()).unwrap();

                let slot3 = pyo3::types::PyInt::new(py, 3usize);
                let slot4 = pyo3::types::PyInt::new(py, 4usize);
                let obj_sig = DynComMethodSig::new()
                    .add_in(&DynComType::com_object())
                    .unwrap();
                let typed_iface_type = DynComType::interface_type(
                    pyo3::types::PyString::new(py, "9a2e4d10-7f33-41b8-8c11-6b5a2f3e8c07").as_any(),
                )
                .unwrap();
                let typed_obj_sig = DynComMethodSig::new().add_in(&typed_iface_type).unwrap();
                let obj_iface = DynComInterface::register_iunknown(
                    "Test.IGuardedAddRef".to_owned(),
                    pyo3::types::PyString::new(py, "7c1f9b20-4e11-48b3-9e22-1a3f5c8d9e04").as_any(),
                )
                .unwrap()
                .add_method_at(slot3.as_any(), "AcceptObj".into(), &obj_sig)
                .unwrap()
                .add_method_at(slot4.as_any(), "AcceptTyped".into(), &typed_obj_sig)
                .unwrap();

                // 1a. invoke(): AddRef tears down STA during `pinned_args` cloning;
                //     guarded admission must reject with `vtable_calls == 0`.
                let args = pyo3::types::PyList::new(py, [py_arg.clone_ref(py)]).unwrap();
                arm_addref_uninit.store(true, AtomicOrdering::SeqCst);
                let err = obj_iface
                    .method(slot3.as_any())
                    .unwrap()
                    .invoke(py, py_recv.bind(py), Some(args.as_any()))
                    .err()
                    .expect("invoke() must fail closed when COM arg AddRef calls CoUninitialize");
                assert_eq!(
                    uninit_fired.load(AtomicOrdering::SeqCst),
                    1,
                    "expected COM arg AddRef to tear down apartment: {err}"
                );
                assert_eq!(
                    vtable_calls.load(AtomicOrdering::SeqCst),
                    0,
                    "invoke() must NOT enter receiver vtable after arg AddRef apartment teardown"
                );
                unsafe { CoInitializeEx(None, WIN_STA).ok().expect("re-init STA") };

                // 1b. invoke_all(): AddRef tears down STA during `pinned_args` cloning.
                arm_addref_uninit.store(true, AtomicOrdering::SeqCst);
                let err = obj_iface
                    .method(slot3.as_any())
                    .unwrap()
                    .invoke_all(py, py_recv.bind(py), Some(args.as_any()))
                    .err()
                    .expect(
                        "invoke_all() must fail closed when COM arg AddRef calls CoUninitialize",
                    );
                assert_eq!(
                    uninit_fired.load(AtomicOrdering::SeqCst),
                    2,
                    "expected COM arg AddRef to tear down apartment on invoke_all: {err}"
                );
                assert_eq!(
                    vtable_calls.load(AtomicOrdering::SeqCst),
                    0,
                    "invoke_all() must NOT enter receiver vtable after arg AddRef apartment teardown"
                );
                unsafe { CoInitializeEx(None, WIN_STA).ok().expect("re-init STA") };

                // 1c. invoke(): QueryInterface(target_iid) inside core argument coercion tears
                //     down STA AFTER `pinned_args` cloning; guarded admission must still reject
                //     before entering the vtable!
                arm_qi_uninit.store(true, AtomicOrdering::SeqCst);
                let err = obj_iface
                    .method(slot4.as_any())
                    .unwrap()
                    .invoke(py, py_recv.bind(py), Some(args.as_any()))
                    .err()
                    .expect("invoke() must fail closed when COM arg QI calls CoUninitialize");
                assert_eq!(
                    uninit_fired.load(AtomicOrdering::SeqCst),
                    3,
                    "expected COM arg QI to tear down apartment: {err}"
                );
                assert_eq!(
                    vtable_calls.load(AtomicOrdering::SeqCst),
                    0,
                    "invoke() must NOT enter receiver vtable after arg QI apartment teardown"
                );
                unsafe { CoInitializeEx(None, WIN_STA).ok().expect("re-init STA") };

                // 2. invoke_dispatch(): COM argument AddRef during `pinned_args` cloning
                //    tears down STA; revalidation + `invoke_dispatch_guarded` must fail closed
                //    with `disp_vtable_calls == 0`.
                let disp_slot6 = pyo3::types::PyInt::new(py, 6usize);
                let disp_sig = DynComMethodSig::new()
                    .add_in(&DynComType::i32())
                    .unwrap()
                    .add_in(&DynComType::refguid())
                    .unwrap()
                    .add_in(&DynComType::u32())
                    .unwrap()
                    .add_in(&DynComType::u16())
                    .unwrap()
                    .add_in(&DynComType::dispatch_params())
                    .unwrap()
                    .add_optional_out(&DynComType::variant())
                    .unwrap()
                    .add_optional_out(&DynComType::excep_info())
                    .unwrap()
                    .add_optional_out(&DynComType::u32())
                    .unwrap()
                    .capture_dispatch_invoke_hresult();
                let disp_iface = DynComInterface::register_iunknown(
                    "Test.IGuardedDispatch".to_owned(),
                    pyo3::types::PyString::new(py, "00020400-0000-0000-c000-000000000046").as_any(),
                )
                .unwrap()
                .add_method_at(disp_slot6.as_any(), "Invoke".into(), &disp_sig)
                .unwrap();

                let dp_val = dynwinrt::com::DispatchParamsValue::new(&[], &[]).unwrap();
                let py_dp = Py::new(
                    py,
                    DynComValue::new_scalar(
                        dynwinrt::com::Value::DispatchParams(dp_val),
                        crate::com_value::ComValueKind::DispatchParams,
                    ),
                )
                .unwrap();
                let disp_args = pyo3::types::PyList::new(
                    py,
                    [
                        py_arg.clone_ref(py),
                        Py::new(
                            py,
                            DynComValue::new_scalar(
                                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(
                                    std::ptr::null_mut(),
                                )),
                                crate::com_value::ComValueKind::RefGuid,
                            ),
                        )
                        .unwrap(),
                        Py::new(
                            py,
                            DynComValue::new_scalar(
                                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U32(0)),
                                crate::com_value::ComValueKind::U32,
                            ),
                        )
                        .unwrap(),
                        Py::new(
                            py,
                            DynComValue::new_scalar(
                                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U16(1)),
                                crate::com_value::ComValueKind::U16,
                            ),
                        )
                        .unwrap(),
                        py_dp.clone_ref(py),
                        Py::new(
                            py,
                            DynComValue::new_scalar(
                                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Bool(false)),
                                crate::com_value::ComValueKind::Bool,
                            ),
                        )
                        .unwrap(),
                        Py::new(
                            py,
                            DynComValue::new_scalar(
                                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Bool(false)),
                                crate::com_value::ComValueKind::Bool,
                            ),
                        )
                        .unwrap(),
                        Py::new(
                            py,
                            DynComValue::new_scalar(
                                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Bool(false)),
                                crate::com_value::ComValueKind::Bool,
                            ),
                        )
                        .unwrap(),
                    ],
                )
                .unwrap();

                arm_addref_uninit.store(true, AtomicOrdering::SeqCst);
                let err = disp_iface
                    .method(disp_slot6.as_any())
                    .unwrap()
                    .invoke_dispatch(py, py_disp.bind(py), Some(disp_args.as_any()))
                    .err()
                    .expect(
                        "invoke_dispatch() must fail closed when COM arg AddRef calls CoUninitialize",
                    );
                assert!(
                    err.to_string().contains("different COM apartment"),
                    "expected apartment-owner mismatch error from revalidation: {err}"
                );
                assert_eq!(
                    uninit_fired.load(AtomicOrdering::SeqCst),
                    4,
                    "expected COM arg AddRef to tear down apartment in invoke_dispatch: {err}"
                );
                assert_eq!(
                    disp_vtable_calls.load(AtomicOrdering::SeqCst),
                    0,
                    "invoke_dispatch() must NOT enter IDispatch::Invoke after arg AddRef apartment teardown"
                );
                unsafe { CoInitializeEx(None, WIN_STA).ok().expect("re-init STA") };

                py_dp.borrow(py).release_for_test(py).expect("release dp");
                py_arg.borrow(py).release_for_test(py).expect("release arg");
                py_recv
                    .borrow(py)
                    .release_for_test(py)
                    .expect("release recv");
                py_disp
                    .borrow(py)
                    .release_for_test(py)
                    .expect("release disp");
                unsafe { CoUninitialize() };
            });
        });
        handle.join().expect("guarded AddRef admission worker");
    }

    #[test]
    fn identity_lookup_qi_apartment_teardown_fails_closed_before_dispatch() {
        use std::sync::atomic::{AtomicBool, AtomicU32, Ordering as AtomicOrdering};
        use windows::Win32::System::Com::{
            COINIT_APARTMENTTHREADED as WIN_STA, CoInitializeEx, CoUninitialize, DISPATCH_FLAGS,
            DISPPARAMS, EXCEPINFO, IDispatch, IDispatch_Vtbl,
        };

        // Benign COM anchor object keeping `has_live_contexts() == true` elsewhere.
        #[repr(C)]
        struct AnchorObj {
            vtable: *const windows::core::IUnknown_Vtbl,
            refs: AtomicU32,
        }
        unsafe extern "system" fn an_qi(
            this: *mut c_void,
            iid: *const windows::core::GUID,
            out: *mut *mut c_void,
        ) -> windows::core::HRESULT {
            if out.is_null() {
                return E_POINTER;
            }
            if !iid.is_null() && unsafe { *iid } == IUnknown::IID {
                unsafe {
                    an_addref(this);
                    *out = this;
                }
                return windows::core::HRESULT(0);
            }
            unsafe { *out = std::ptr::null_mut() };
            E_NOINTERFACE
        }
        unsafe extern "system" fn an_addref(this: *mut c_void) -> u32 {
            unsafe { &*this.cast::<AnchorObj>() }
                .refs
                .fetch_add(1, AtomicOrdering::SeqCst)
                + 1
        }
        unsafe extern "system" fn an_release(this: *mut c_void) -> u32 {
            let obj = unsafe { &*this.cast::<AnchorObj>() };
            let rem = obj.refs.fetch_sub(1, AtomicOrdering::SeqCst) - 1;
            if rem == 0 {
                drop(unsafe { Box::from_raw(this.cast::<AnchorObj>()) });
            }
            rem
        }
        static AN_VTBL: windows::core::IUnknown_Vtbl = windows::core::IUnknown_Vtbl {
            QueryInterface: an_qi,
            AddRef: an_addref,
            Release: an_release,
        };

        // Receiver whose canonical `QI(IUnknown)` or temporary `Release` during
        // `Identity::lookup` calls `CoUninitialize()` when armed.
        #[repr(C)]
        struct LookupRecvVtbl {
            base: windows::core::IUnknown_Vtbl,
            ping: unsafe extern "system" fn(*mut c_void) -> windows::core::HRESULT,
        }
        #[repr(C)]
        struct LookupRecv {
            vtable: *const LookupRecvVtbl,
            refs: AtomicU32,
            iid: windows::core::GUID,
            arm_qi_uninit: Arc<AtomicBool>,
            arm_release_uninit: Arc<AtomicBool>,
            uninit_fired: Arc<AtomicU32>,
            vtable_calls: Arc<AtomicU32>,
        }
        unsafe extern "system" fn lr_qi(
            this: *mut c_void,
            iid: *const windows::core::GUID,
            out: *mut *mut c_void,
        ) -> windows::core::HRESULT {
            if out.is_null() {
                return E_POINTER;
            }
            let obj = unsafe { &*this.cast::<LookupRecv>() };
            if !iid.is_null() {
                let id = unsafe { *iid };
                if id == IUnknown::IID && obj.arm_qi_uninit.swap(false, AtomicOrdering::SeqCst) {
                    unsafe { CoUninitialize() };
                    obj.uninit_fired.fetch_add(1, AtomicOrdering::SeqCst);
                }
                if id == IUnknown::IID || id == obj.iid {
                    unsafe {
                        lr_addref(this);
                        *out = this;
                    }
                    return windows::core::HRESULT(0);
                }
            }
            unsafe { *out = std::ptr::null_mut() };
            E_NOINTERFACE
        }
        unsafe extern "system" fn lr_addref(this: *mut c_void) -> u32 {
            unsafe { &*this.cast::<LookupRecv>() }
                .refs
                .fetch_add(1, AtomicOrdering::SeqCst)
                + 1
        }
        unsafe extern "system" fn lr_release(this: *mut c_void) -> u32 {
            let obj = unsafe { &*this.cast::<LookupRecv>() };
            if obj.arm_release_uninit.swap(false, AtomicOrdering::SeqCst) {
                unsafe { CoUninitialize() };
                obj.uninit_fired.fetch_add(1, AtomicOrdering::SeqCst);
            }
            let rem = obj.refs.fetch_sub(1, AtomicOrdering::SeqCst) - 1;
            if rem == 0 {
                drop(unsafe { Box::from_raw(this.cast::<LookupRecv>()) });
            }
            rem
        }
        unsafe extern "system" fn lr_ping(this: *mut c_void) -> windows::core::HRESULT {
            unsafe { &*this.cast::<LookupRecv>() }
                .vtable_calls
                .fetch_add(1, AtomicOrdering::SeqCst);
            windows::core::HRESULT(0)
        }
        static LR_VTBL: LookupRecvVtbl = LookupRecvVtbl {
            base: windows::core::IUnknown_Vtbl {
                QueryInterface: lr_qi,
                AddRef: lr_addref,
                Release: lr_release,
            },
            ping: lr_ping,
        };

        // Conforming `IDispatch` receiver whose `QI(IUnknown)` calls `CoUninitialize()` when armed.
        #[repr(C)]
        struct LookupDispatch {
            vtable: *const IDispatch_Vtbl,
            refs: AtomicU32,
            arm_qi_uninit: Arc<AtomicBool>,
            uninit_fired: Arc<AtomicU32>,
            vtable_calls: Arc<AtomicU32>,
        }
        unsafe extern "system" fn ld_qi(
            this: *mut c_void,
            iid: *const windows::core::GUID,
            out: *mut *mut c_void,
        ) -> windows::core::HRESULT {
            if out.is_null() {
                return E_POINTER;
            }
            let obj = unsafe { &*this.cast::<LookupDispatch>() };
            if !iid.is_null() {
                let id = unsafe { *iid };
                if id == IUnknown::IID && obj.arm_qi_uninit.swap(false, AtomicOrdering::SeqCst) {
                    unsafe { CoUninitialize() };
                    obj.uninit_fired.fetch_add(1, AtomicOrdering::SeqCst);
                }
                if id == IUnknown::IID || id == IDispatch::IID {
                    unsafe {
                        ld_addref(this);
                        *out = this;
                    }
                    return windows::core::HRESULT(0);
                }
            }
            unsafe { *out = std::ptr::null_mut() };
            E_NOINTERFACE
        }
        unsafe extern "system" fn ld_addref(this: *mut c_void) -> u32 {
            unsafe { &*this.cast::<LookupDispatch>() }
                .refs
                .fetch_add(1, AtomicOrdering::SeqCst)
                + 1
        }
        unsafe extern "system" fn ld_release(this: *mut c_void) -> u32 {
            let obj = unsafe { &*this.cast::<LookupDispatch>() };
            let rem = obj.refs.fetch_sub(1, AtomicOrdering::SeqCst) - 1;
            if rem == 0 {
                drop(unsafe { Box::from_raw(this.cast::<LookupDispatch>()) });
            }
            rem
        }
        unsafe extern "system" fn ld_get_type_info_count(
            _this: *mut c_void,
            _pctinfo: *mut u32,
        ) -> windows::core::HRESULT {
            windows::Win32::Foundation::E_NOTIMPL
        }
        unsafe extern "system" fn ld_get_type_info(
            _this: *mut c_void,
            _itinfo: u32,
            _lcid: u32,
            _pptinfo: *mut *mut c_void,
        ) -> windows::core::HRESULT {
            windows::Win32::Foundation::E_NOTIMPL
        }
        unsafe extern "system" fn ld_get_ids(
            _this: *mut c_void,
            _riid: *const windows::core::GUID,
            _rgsznames: *const windows::core::PCWSTR,
            _cnames: u32,
            _lcid: u32,
            _rgdispid: *mut i32,
        ) -> windows::core::HRESULT {
            windows::Win32::Foundation::E_NOTIMPL
        }
        unsafe extern "system" fn ld_invoke(
            this: *mut c_void,
            _dispid: i32,
            _riid: *const windows::core::GUID,
            _lcid: u32,
            _wflags: DISPATCH_FLAGS,
            _pdispparams: *const DISPPARAMS,
            _pvarresult: *mut windows::Win32::System::Variant::VARIANT,
            _pexcepinfo: *mut EXCEPINFO,
            _puargerr: *mut u32,
        ) -> windows::core::HRESULT {
            unsafe { &*this.cast::<LookupDispatch>() }
                .vtable_calls
                .fetch_add(1, AtomicOrdering::SeqCst);
            windows::core::HRESULT(0)
        }
        static LD_VTBL: IDispatch_Vtbl = IDispatch_Vtbl {
            base__: windows::core::IUnknown_Vtbl {
                QueryInterface: ld_qi,
                AddRef: ld_addref,
                Release: ld_release,
            },
            GetTypeInfoCount: ld_get_type_info_count,
            GetTypeInfo: ld_get_type_info,
            GetIDsOfNames: ld_get_ids,
            Invoke: ld_invoke,
        };

        let handle = thread::spawn(move || {
            Python::initialize();
            Python::attach(|py| {
                unsafe {
                    CoInitializeEx(None, WIN_STA)
                        .ok()
                        .expect("CoInitializeEx STA")
                };

                // Keep a live borrowed-copy context alive elsewhere so `has_live_contexts() == true`.
                let anchor_raw = Box::into_raw(Box::new(AnchorObj {
                    vtable: &AN_VTBL,
                    refs: AtomicU32::new(1),
                }))
                .cast::<c_void>();
                let anchor_unk = unsafe { IUnknown::from_raw(anchor_raw) };
                let live_context = dynwinrt::com::borrowed::Identity::for_object(&anchor_unk)
                    .expect("establish live borrowed-copy anchor context");
                assert!(dynwinrt::com::borrowed::has_live_contexts().unwrap());

                let arm_qi_uninit = Arc::new(AtomicBool::new(false));
                let arm_release_uninit = Arc::new(AtomicBool::new(false));
                let arm_disp_qi_uninit = Arc::new(AtomicBool::new(false));
                let uninit_fired = Arc::new(AtomicU32::new(0));
                let vtable_calls = Arc::new(AtomicU32::new(0));
                let disp_vtable_calls = Arc::new(AtomicU32::new(0));

                let recv_iid =
                    windows::core::GUID::from_u128(0x5a4c8d11_912f_4a62_83b4_0e7d6c5b4a12);
                let recv_raw = Box::into_raw(Box::new(LookupRecv {
                    vtable: &LR_VTBL,
                    refs: AtomicU32::new(1),
                    iid: recv_iid,
                    arm_qi_uninit: Arc::clone(&arm_qi_uninit),
                    arm_release_uninit: Arc::clone(&arm_release_uninit),
                    uninit_fired: Arc::clone(&uninit_fired),
                    vtable_calls: Arc::clone(&vtable_calls),
                }))
                .cast::<c_void>();
                let recv_unk = unsafe { IUnknown::from_raw(recv_raw) };

                let disp_raw = Box::into_raw(Box::new(LookupDispatch {
                    vtable: &LD_VTBL,
                    refs: AtomicU32::new(1),
                    arm_qi_uninit: Arc::clone(&arm_disp_qi_uninit),
                    uninit_fired: Arc::clone(&uninit_fired),
                    vtable_calls: Arc::clone(&disp_vtable_calls),
                }))
                .cast::<c_void>();
                let disp_unk = unsafe { IUnknown::from_raw(disp_raw) };

                let py_recv = Py::new(py, DynComValue::from_com_object(recv_unk).unwrap()).unwrap();
                let py_disp = Py::new(py, DynComValue::from_com_object(disp_unk).unwrap()).unwrap();

                let slot3 = pyo3::types::PyInt::new(py, 3usize);
                let ping_sig = DynComMethodSig::new();
                let ping_iface = DynComInterface::register_iunknown(
                    "Test.ILookupTeardown".to_owned(),
                    pyo3::types::PyString::new(py, "5a4c8d11-912f-4a62-83b4-0e7d6c5b4a12").as_any(),
                )
                .unwrap()
                .add_method_at(slot3.as_any(), "Ping".into(), &ping_sig)
                .unwrap();

                // 1. Scalar fast path (`invoke_void_hr`): QI(IUnknown) inside Identity::lookup
                //    tears down STA -> must fail closed before entering slot 3.
                arm_qi_uninit.store(true, AtomicOrdering::SeqCst);
                let err = ping_iface
                    .method(slot3.as_any())
                    .unwrap()
                    .invoke_void_hr(py, py_recv.bind(py))
                    .err()
                    .expect(
                        "invoke_void_hr() must fail closed when Identity::lookup QI tears down STA",
                    );
                assert!(
                    err.to_string().contains("different COM apartment"),
                    "expected apartment-owner mismatch error: {err}"
                );
                assert_eq!(uninit_fired.load(AtomicOrdering::SeqCst), 1);
                assert_eq!(vtable_calls.load(AtomicOrdering::SeqCst), 0);
                unsafe { CoInitializeEx(None, WIN_STA).ok().expect("re-init STA") };

                // 2. Scalar fast path (`invoke_void_hr`): temporary Release inside Identity::lookup
                //    tears down STA -> must fail closed before entering slot 3.
                arm_release_uninit.store(true, AtomicOrdering::SeqCst);
                let err = ping_iface
                    .method(slot3.as_any())
                    .unwrap()
                    .invoke_void_hr(py, py_recv.bind(py))
                    .err()
                    .expect(
                        "invoke_void_hr() must fail closed when Identity::lookup Release tears down STA",
                    );
                assert!(
                    err.to_string().contains("different COM apartment"),
                    "expected apartment-owner mismatch error: {err}"
                );
                assert_eq!(uninit_fired.load(AtomicOrdering::SeqCst), 2);
                assert_eq!(vtable_calls.load(AtomicOrdering::SeqCst), 0);
                unsafe { CoInitializeEx(None, WIN_STA).ok().expect("re-init STA") };

                // 3. General `invoke_common` (`invoke`): QI(IUnknown) inside Identity::lookup
                //    tears down STA -> must fail closed before entering slot 3.
                arm_qi_uninit.store(true, AtomicOrdering::SeqCst);
                let err = ping_iface
                    .method(slot3.as_any())
                    .unwrap()
                    .invoke(py, py_recv.bind(py), None)
                    .err()
                    .expect("invoke() must fail closed when Identity::lookup QI tears down STA");
                assert!(
                    err.to_string().contains("different COM apartment"),
                    "expected apartment-owner mismatch error: {err}"
                );
                assert_eq!(uninit_fired.load(AtomicOrdering::SeqCst), 3);
                assert_eq!(vtable_calls.load(AtomicOrdering::SeqCst), 0);
                unsafe { CoInitializeEx(None, WIN_STA).ok().expect("re-init STA") };

                // 4. `invoke_dispatch`: QI(IUnknown) inside Identity::lookup tears down STA
                //    -> must fail closed before entering IDispatch::Invoke slot 6.
                let disp_slot6 = pyo3::types::PyInt::new(py, 6usize);
                let disp_sig = DynComMethodSig::new()
                    .add_in(&DynComType::i32())
                    .unwrap()
                    .add_in(&DynComType::refguid())
                    .unwrap()
                    .add_in(&DynComType::u32())
                    .unwrap()
                    .add_in(&DynComType::u16())
                    .unwrap()
                    .add_in(&DynComType::dispatch_params())
                    .unwrap()
                    .add_optional_out(&DynComType::variant())
                    .unwrap()
                    .add_optional_out(&DynComType::excep_info())
                    .unwrap()
                    .add_optional_out(&DynComType::u32())
                    .unwrap()
                    .capture_dispatch_invoke_hresult();
                let disp_iface = DynComInterface::register_iunknown(
                    "Test.ILookupDispatch".to_owned(),
                    pyo3::types::PyString::new(py, "00020400-0000-0000-c000-000000000046").as_any(),
                )
                .unwrap()
                .add_method_at(disp_slot6.as_any(), "Invoke".into(), &disp_sig)
                .unwrap();

                let dp_val = dynwinrt::com::DispatchParamsValue::new(&[], &[]).unwrap();
                let py_dp = Py::new(
                    py,
                    DynComValue::new_scalar(
                        dynwinrt::com::Value::DispatchParams(dp_val),
                        crate::com_value::ComValueKind::DispatchParams,
                    ),
                )
                .unwrap();
                let disp_args = pyo3::types::PyList::new(
                    py,
                    [
                        Py::new(
                            py,
                            DynComValue::new_scalar(
                                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I32(1)),
                                crate::com_value::ComValueKind::I32,
                            ),
                        )
                        .unwrap(),
                        Py::new(
                            py,
                            DynComValue::new_scalar(
                                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(
                                    std::ptr::null_mut(),
                                )),
                                crate::com_value::ComValueKind::RefGuid,
                            ),
                        )
                        .unwrap(),
                        Py::new(
                            py,
                            DynComValue::new_scalar(
                                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U32(0)),
                                crate::com_value::ComValueKind::U32,
                            ),
                        )
                        .unwrap(),
                        Py::new(
                            py,
                            DynComValue::new_scalar(
                                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U16(1)),
                                crate::com_value::ComValueKind::U16,
                            ),
                        )
                        .unwrap(),
                        py_dp.clone_ref(py),
                        Py::new(
                            py,
                            DynComValue::new_scalar(
                                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Bool(false)),
                                crate::com_value::ComValueKind::Bool,
                            ),
                        )
                        .unwrap(),
                        Py::new(
                            py,
                            DynComValue::new_scalar(
                                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Bool(false)),
                                crate::com_value::ComValueKind::Bool,
                            ),
                        )
                        .unwrap(),
                        Py::new(
                            py,
                            DynComValue::new_scalar(
                                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Bool(false)),
                                crate::com_value::ComValueKind::Bool,
                            ),
                        )
                        .unwrap(),
                    ],
                )
                .unwrap();

                arm_disp_qi_uninit.store(true, AtomicOrdering::SeqCst);
                let err = disp_iface
                    .method(disp_slot6.as_any())
                    .unwrap()
                    .invoke_dispatch(py, py_disp.bind(py), Some(disp_args.as_any()))
                    .err()
                    .expect(
                        "invoke_dispatch() must fail closed when Identity::lookup QI tears down STA",
                    );
                assert!(
                    err.to_string().contains("different COM apartment"),
                    "expected apartment-owner mismatch error: {err}"
                );
                assert_eq!(uninit_fired.load(AtomicOrdering::SeqCst), 4);
                assert_eq!(disp_vtable_calls.load(AtomicOrdering::SeqCst), 0);
                unsafe { CoInitializeEx(None, WIN_STA).ok().expect("re-init STA") };

                py_dp.borrow(py).release_for_test(py).expect("release dp");
                py_recv
                    .borrow(py)
                    .release_for_test(py)
                    .expect("release recv");
                py_disp
                    .borrow(py)
                    .release_for_test(py)
                    .expect("release disp");
                drop(live_context);
                drop(anchor_unk);
                unsafe { CoUninitialize() };
            });
        });
        handle
            .join()
            .expect("Identity::lookup QI teardown admission worker");
    }

    #[test]
    fn context_effect_identity_creation_quarantines_on_post_qi_apartment_teardown() {
        use std::sync::atomic::{AtomicBool, AtomicU32, Ordering as AtomicOrdering};
        use windows::Win32::Media::Audio::{IAudioClient, IAudioClient_Vtbl};
        use windows::Win32::System::Com::{
            COINIT_APARTMENTTHREADED as WIN_STA, CoInitializeEx, CoUninitialize,
        };

        // Full SDK `IAudioClient_Vtbl` receiver whose canonical `QI(IUnknown)` calls
        // `CoUninitialize()` when armed, and whose `Release` tracks any COM release
        // attempted while the apartment is torn down.
        #[repr(C)]
        struct CtxEffectRecv {
            vtable: *const IAudioClient_Vtbl,
            refs: Arc<AtomicU32>,
            arm_qi_uninit: Arc<AtomicBool>,
            uninit_active: Arc<AtomicBool>,
            qi_uninit_fired: Arc<AtomicU32>,
            release_while_uninit: Arc<AtomicU32>,
            vtable_calls: Arc<AtomicU32>,
        }
        unsafe extern "system" fn ce_qi(
            this: *mut c_void,
            iid: *const windows::core::GUID,
            out: *mut *mut c_void,
        ) -> windows::core::HRESULT {
            if out.is_null() {
                return E_POINTER;
            }
            let obj = unsafe { &*this.cast::<CtxEffectRecv>() };
            if !iid.is_null() {
                let id = unsafe { *iid };
                if id == IUnknown::IID && obj.arm_qi_uninit.swap(false, AtomicOrdering::SeqCst) {
                    unsafe { CoUninitialize() };
                    obj.uninit_active.store(true, AtomicOrdering::SeqCst);
                    obj.qi_uninit_fired.fetch_add(1, AtomicOrdering::SeqCst);
                }
                if id == IUnknown::IID || id == IAudioClient::IID {
                    unsafe {
                        ce_addref(this);
                        *out = this;
                    }
                    return windows::core::HRESULT(0);
                }
            }
            unsafe { *out = std::ptr::null_mut() };
            E_NOINTERFACE
        }
        unsafe extern "system" fn ce_addref(this: *mut c_void) -> u32 {
            unsafe { &*this.cast::<CtxEffectRecv>() }
                .refs
                .fetch_add(1, AtomicOrdering::SeqCst)
                + 1
        }
        unsafe extern "system" fn ce_release(this: *mut c_void) -> u32 {
            let obj = unsafe { &*this.cast::<CtxEffectRecv>() };
            if obj.uninit_active.load(AtomicOrdering::SeqCst) {
                obj.release_while_uninit
                    .fetch_add(1, AtomicOrdering::SeqCst);
            }
            let rem = obj.refs.fetch_sub(1, AtomicOrdering::SeqCst) - 1;
            if rem == 0 {
                drop(unsafe { Box::from_raw(this.cast::<CtxEffectRecv>()) });
            }
            rem
        }
        unsafe extern "system" fn ce_initialize(
            _this: *mut c_void,
            _sharemode: windows::Win32::Media::Audio::AUDCLNT_SHAREMODE,
            _streamflags: u32,
            _hnsbufferduration: i64,
            _hnsperiodicity: i64,
            _pformat: *const windows::Win32::Media::Audio::WAVEFORMATEX,
            _audiosessionguid: *const windows::core::GUID,
        ) -> windows::core::HRESULT {
            windows::Win32::Foundation::E_NOTIMPL
        }
        unsafe extern "system" fn ce_u32_stub(
            _this: *mut c_void,
            _out: *mut u32,
        ) -> windows::core::HRESULT {
            windows::Win32::Foundation::E_NOTIMPL
        }
        unsafe extern "system" fn ce_i64_stub(
            _this: *mut c_void,
            _out: *mut i64,
        ) -> windows::core::HRESULT {
            windows::Win32::Foundation::E_NOTIMPL
        }
        unsafe extern "system" fn ce_is_format_supported(
            _this: *mut c_void,
            _sharemode: windows::Win32::Media::Audio::AUDCLNT_SHAREMODE,
            _pformat: *const windows::Win32::Media::Audio::WAVEFORMATEX,
            _ppclosestmatch: *mut *mut windows::Win32::Media::Audio::WAVEFORMATEX,
        ) -> windows::core::HRESULT {
            windows::Win32::Foundation::E_NOTIMPL
        }
        unsafe extern "system" fn ce_get_mix_format(
            _this: *mut c_void,
            _ppdeviceformat: *mut *mut windows::Win32::Media::Audio::WAVEFORMATEX,
        ) -> windows::core::HRESULT {
            windows::Win32::Foundation::E_NOTIMPL
        }
        unsafe extern "system" fn ce_get_device_period(
            _this: *mut c_void,
            _phnsdefaultdeviceperiod: *mut i64,
            _phnsminimumdeviceperiod: *mut i64,
        ) -> windows::core::HRESULT {
            windows::Win32::Foundation::E_NOTIMPL
        }
        unsafe extern "system" fn ce_zero_stub(_this: *mut c_void) -> windows::core::HRESULT {
            windows::Win32::Foundation::E_NOTIMPL
        }
        unsafe extern "system" fn ce_set_event_handle(
            _this: *mut c_void,
            _eventhandle: windows::Win32::Foundation::HANDLE,
        ) -> windows::core::HRESULT {
            windows::Win32::Foundation::E_NOTIMPL
        }
        unsafe extern "system" fn ce_get_service(
            this: *mut c_void,
            _riid: *const windows::core::GUID,
            ppv: *mut *mut c_void,
        ) -> windows::core::HRESULT {
            unsafe { &*this.cast::<CtxEffectRecv>() }
                .vtable_calls
                .fetch_add(1, AtomicOrdering::SeqCst);
            if !ppv.is_null() {
                unsafe { *ppv = std::ptr::null_mut() };
            }
            windows::core::HRESULT(0)
        }
        static CE_VTBL: IAudioClient_Vtbl = IAudioClient_Vtbl {
            base__: windows::core::IUnknown_Vtbl {
                QueryInterface: ce_qi,
                AddRef: ce_addref,
                Release: ce_release,
            },
            Initialize: ce_initialize,
            GetBufferSize: ce_u32_stub,
            GetStreamLatency: ce_i64_stub,
            GetCurrentPadding: ce_u32_stub,
            IsFormatSupported: ce_is_format_supported,
            GetMixFormat: ce_get_mix_format,
            GetDevicePeriod: ce_get_device_period,
            Start: ce_zero_stub,
            Stop: ce_zero_stub,
            Reset: ce_zero_stub,
            SetEventHandle: ce_set_event_handle,
            GetService: ce_get_service,
        };

        let effect_desc = {
            let evidence = dynwinrt::com::borrowed::contracts::registry()
                .evidence
                .iter()
                .find(|entry| entry.effect.as_deref() == Some("audio-get-service"))
                .expect("audio-get-service evidence");
            serde_json::json!({
                "version": 1,
                "effect": "audio-get-service",
                "metadata_sha256": dynwinrt::com::borrowed::contracts::METADATA_SHA256,
                "fingerprint": evidence.fingerprint,
            })
            .to_string()
        };

        let handle = thread::spawn(move || {
            Python::initialize();
            Python::attach(|py| {
                unsafe {
                    CoInitializeEx(None, WIN_STA)
                        .ok()
                        .expect("CoInitializeEx STA")
                };

                let refs = Arc::new(AtomicU32::new(1));
                let arm_qi_uninit = Arc::new(AtomicBool::new(false));
                let uninit_active = Arc::new(AtomicBool::new(false));
                let qi_uninit_fired = Arc::new(AtomicU32::new(0));
                let release_while_uninit = Arc::new(AtomicU32::new(0));
                let vtable_calls = Arc::new(AtomicU32::new(0));

                let recv_raw = Box::into_raw(Box::new(CtxEffectRecv {
                    vtable: &CE_VTBL,
                    refs: Arc::clone(&refs),
                    arm_qi_uninit: Arc::clone(&arm_qi_uninit),
                    uninit_active: Arc::clone(&uninit_active),
                    qi_uninit_fired: Arc::clone(&qi_uninit_fired),
                    release_while_uninit: Arc::clone(&release_while_uninit),
                    vtable_calls: Arc::clone(&vtable_calls),
                }))
                .cast::<c_void>();
                let recv_unk = unsafe { IUnknown::from_raw(recv_raw) };

                // Unarmed construction leaves `slot_raw` empty (no cached `Identity`).
                let py_recv = Py::new(py, DynComValue::from_com_object(recv_unk).unwrap()).unwrap();
                assert_eq!(refs.load(AtomicOrdering::SeqCst), 1);

                let slot14 = pyo3::types::PyInt::new(py, 14usize);
                let sig = DynComMethodSig::new()
                    .add_in(&DynComType::refguid())
                    .unwrap()
                    .add_out(&DynComType::owned_com_pointer())
                    .unwrap()
                    .with_context_effect(&effect_desc)
                    .unwrap();
                let iface = DynComInterface::register_iunknown(
                    "Windows.Win32.Media.Audio.IAudioClient".to_owned(),
                    pyo3::types::PyString::new(py, "1cb9ad4c-dbfa-4c32-b178-c2f568a703b2").as_any(),
                )
                .unwrap()
                .add_method_at(slot14.as_any(), "GetService".into(), &sig)
                .unwrap();

                let riid_arg = Py::new(
                    py,
                    DynComValue::new_scalar(
                        dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(
                            std::ptr::null_mut(),
                        )),
                        crate::com_value::ComValueKind::RefGuid,
                    ),
                )
                .unwrap();
                let args = pyo3::types::PyList::new(py, [riid_arg]).unwrap();

                // Arm canonical QI(IUnknown) inside `Identity::for_object` to call `CoUninitialize()`.
                arm_qi_uninit.store(true, AtomicOrdering::SeqCst);
                let err = iface
                    .method(slot14.as_any())
                    .unwrap()
                    .invoke(py, py_recv.bind(py), Some(args.as_any()))
                    .err()
                    .expect(
                        "context-effect invoke() must fail closed when Identity::for_object QI tears down STA",
                    );
                assert!(
                    err.to_string().contains("different COM apartment"),
                    "expected apartment-owner mismatch error: {err}"
                );
                assert_eq!(qi_uninit_fired.load(AtomicOrdering::SeqCst), 1);
                assert_eq!(
                    vtable_calls.load(AtomicOrdering::SeqCst),
                    0,
                    "context-effect invoke() must NOT enter receiver vtable after QI teardown"
                );
                assert_eq!(
                    release_while_uninit.load(AtomicOrdering::SeqCst),
                    0,
                    "newly acquired canonical IUnknown must be quarantined, NOT released in torn-down apartment"
                );
                assert_eq!(
                    refs.load(AtomicOrdering::SeqCst),
                    2,
                    "receiver (+1) and quarantined Identity (+1) must both remain retained"
                );

                // Restoring the owning STA allows deterministic cleanup of both refs without leak.
                unsafe { CoInitializeEx(None, WIN_STA).ok().expect("re-init STA") };
                uninit_active.store(false, AtomicOrdering::SeqCst);
                py_recv
                    .borrow(py)
                    .release_for_test(py)
                    .expect("release recv");
                assert_eq!(
                    refs.load(AtomicOrdering::SeqCst),
                    0,
                    "receiver and quarantined Identity must both release cleanly once owning STA is restored"
                );
                unsafe { CoUninitialize() };
            });
        });
        handle
            .join()
            .expect("context-effect post-QI quarantine worker");
    }
}
