// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Python Classic COM core runtime (`dynwinrt.dynwinrt._com` private submodule).
//!
//! Exposes `ComApartment`, activation & `IErrorInfo` helpers, `DynComType`,
//! `DynComMethodSig`, `DynComInterface`, `DynComMethodHandle`, `DynComValue`,
//! WinRT↔COM `IUnknown` bridge, and `PyCapsule` interop (`to_capsule` / `from_capsule`).

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::{Arc, LazyLock, Mutex, RwLock, Weak};
use std::thread::{self, ThreadId};
use std::time::Instant;

use pyo3::exceptions::{PyRuntimeError, PyTypeError, PyValueError};
use pyo3::ffi;
use pyo3::prelude::*;
use pyo3::types::PySequence;
use windows::Win32::Foundation::{E_NOINTERFACE, E_POINTER};
use windows::core::{IUnknown, Interface as _};

use crate::com_input::{
    ApartmentArg, CLSCTX_ALL, CLSCTX_INPROC_HANDLER, CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER,
    CLSCTX_REMOTE_SERVER, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED, ClsCtxArg, parse_guid,
    parse_usize,
};
use crate::com_value::{
    ComOwner, DynComValue, FOREIGN_DROP_DRAIN_TIMEOUT, ForeignComDropQueue, PyOutputContract,
    current_thread_foreign_drops, current_tracked_live_handles, decrement_tracked_handle,
    drain_com_apartment_values, drain_foreign_com_drops, enqueue_foreign_com_drop,
    has_pending_apartment_values, increment_tracked_handle, wait_for_foreign_com_drops,
};
use crate::errors::{map_dynwinrt_error, map_windows_error};
use crate::runtime::{
    ApartmentCategory, DynWinRTValue, SameThreadNative, TABLE, WinGUID, current_apartment_category,
    detach_native, drain_all_shared_apartment_owners, is_in_native_callback,
    log_unsafe_native_owner_drop, python_gil_usable, record_shared_apartment_enter,
    record_shared_apartment_leave, total_managed_apartment_depth,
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
        if drain_com_apartment_capsules(py)? {
            drained_any = true;
        }
        if drain_com_apartment_values(py)? {
            drained_any = true;
        }
        if drain_foreign_com_drops(Some(py)) > 0 {
            drained_any = true;
        }
        if has_pending_apartment_capsules() || has_pending_apartment_values() {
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
    .map_err(map_dynwinrt_error)?;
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
    .map_err(map_dynwinrt_error)?;
    DynComValue::from_com_winrt_value(result)
}

#[pyfunction]
fn co_get_malloc(py: Python<'_>) -> PyResult<DynComValue> {
    drain_foreign_com_drops(Some(py));
    ComOwner::require_initialized()?;
    let result =
        detach_native(py, (), |_| dynwinrt::com::co_get_malloc()).map_err(map_dynwinrt_error)?;
    DynComValue::from_com_winrt_value(result)
}

#[pyfunction]
fn create_error_info(py: Python<'_>) -> PyResult<DynComValue> {
    ComOwner::require_initialized()?;
    let result = detach_native(py, (), |_| dynwinrt::com::create_error_info())
        .map_err(map_dynwinrt_error)?;
    DynComValue::from_com_winrt_value(result)
}

#[pyfunction]
fn get_error_info(py: Python<'_>) -> PyResult<Option<DynComValue>> {
    ComOwner::require_initialized()?;
    let result =
        detach_native(py, (), |_| dynwinrt::com::get_error_info()).map_err(map_dynwinrt_error)?;
    result.map(DynComValue::from_com_winrt_value).transpose()
}

#[pyfunction]
#[pyo3(signature = (error_info=None))]
fn set_error_info(py: Python<'_>, error_info: Option<&Bound<'_, DynComValue>>) -> PyResult<()> {
    let pinned = error_info
        .map(|value| value.get().pin_receiver("set_error_info()"))
        .transpose()?;
    let native_arg = pinned
        .as_ref()
        .map(|(unk, _)| dynwinrt::WinRTValue::Object(unk.clone()));
    detach_native(py, native_arg, |arg| {
        dynwinrt::com::set_error_info(arg.as_ref())
    })
    .map_err(map_dynwinrt_error)
}

// ======================================================================
// DynComType, DynComMethodSig, DynComInterface, DynComMethodHandle
// ======================================================================

#[pyclass(frozen, from_py_object, module = "dynwinrt.com.unsafe")]
#[derive(Clone)]
pub struct DynComType {
    inner: Option<dynwinrt::com::Type>,
    kind_name: &'static str,
    supports_direct_return: bool,
    output_contract: PyOutputContract,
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
        }
    }

    fn require_param_type(&self, context: &str) -> PyResult<dynwinrt::com::Type> {
        self.inner.clone().ok_or_else(|| {
            PyValueError::new_err(format!(
                "{context}: void_type() cannot be used as a parameter type"
            ))
        })
    }
}

#[pymethods]
impl DynComType {
    #[staticmethod]
    fn i8() -> Self {
        Self::new(dynwinrt::com::Type::winrt(TABLE.i8_type()), "i8", true)
    }

    #[staticmethod]
    fn u8() -> Self {
        Self::new(dynwinrt::com::Type::winrt(TABLE.u8_type()), "u8", true)
    }

    #[staticmethod]
    fn i16() -> Self {
        Self::new(dynwinrt::com::Type::winrt(TABLE.i16_type()), "i16", true)
    }

    #[staticmethod]
    fn u16() -> Self {
        Self::new(dynwinrt::com::Type::winrt(TABLE.u16_type()), "u16", true)
    }

    #[staticmethod]
    fn i32() -> Self {
        Self::new(dynwinrt::com::Type::winrt(TABLE.i32_type()), "i32", true)
    }

    #[staticmethod]
    fn u32() -> Self {
        Self::new(dynwinrt::com::Type::winrt(TABLE.u32_type()), "u32", true)
    }

    #[staticmethod]
    fn i64() -> Self {
        Self::new(dynwinrt::com::Type::winrt(TABLE.i64_type()), "i64", true)
    }

    #[staticmethod]
    fn u64() -> Self {
        Self::new(dynwinrt::com::Type::winrt(TABLE.u64_type()), "u64", true)
    }

    #[staticmethod]
    fn isize_type() -> Self {
        #[cfg(target_pointer_width = "64")]
        let handle = TABLE.i64_type();
        #[cfg(target_pointer_width = "32")]
        let handle = TABLE.i32_type();
        Self::new(dynwinrt::com::Type::winrt(handle), "isize", true)
    }

    #[staticmethod]
    fn usize_type() -> Self {
        #[cfg(target_pointer_width = "64")]
        let handle = TABLE.u64_type();
        #[cfg(target_pointer_width = "32")]
        let handle = TABLE.u32_type();
        Self::new(dynwinrt::com::Type::winrt(handle), "usize", true)
    }

    #[staticmethod]
    fn f32() -> Self {
        Self::new(dynwinrt::com::Type::winrt(TABLE.f32_type()), "f32", true)
    }

    #[staticmethod]
    fn f64() -> Self {
        Self::new(dynwinrt::com::Type::winrt(TABLE.f64_type()), "f64", true)
    }

    #[staticmethod]
    fn bool_type() -> Self {
        Self::new(dynwinrt::com::Type::winrt(TABLE.bool_type()), "bool", true)
    }

    #[staticmethod]
    fn win32_bool() -> Self {
        Self::new(
            dynwinrt::com::Type::winrt(TABLE.i32_type()),
            "win32_bool",
            true,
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
        Self::new(dynwinrt::com::Type::winrt(TABLE.hresult()), "hresult", true)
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
        Self::new(
            dynwinrt::com::Type::borrowed_handle_output(),
            "handle_value",
            true,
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
        }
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
        }
    }

    fn __repr__(&self) -> String {
        format!("DynComType({})", self.kind_name)
    }
}

#[derive(Clone, Copy)]
enum SigParamDir {
    In,
    NullableIn,
    Out,
    OptionalOut,
    InOut,
    NullableInOut,
}

impl SigParamDir {
    const fn is_output(self) -> bool {
        matches!(
            self,
            Self::Out | Self::OptionalOut | Self::InOut | Self::NullableInOut
        )
    }
}

#[derive(Clone)]
enum SigReturnConv {
    HResult,
    SemanticHResult,
    Void,
    Direct(dynwinrt::com::Type, PyOutputContract),
}

#[pyclass(frozen, from_py_object, module = "dynwinrt.com.unsafe")]
#[derive(Clone)]
pub struct DynComMethodSig {
    params: Vec<(SigParamDir, dynwinrt::com::Type, PyOutputContract)>,
    return_conv: SigReturnConv,
}

impl DynComMethodSig {
    fn to_native_signature(&self) -> dynwinrt::com::MethodSignature {
        let mut sig = dynwinrt::com::MethodSignature::new(&TABLE);
        for (dir, typ, _) in &self.params {
            sig = match dir {
                SigParamDir::In => sig.add_in(typ.clone()),
                SigParamDir::NullableIn => sig.add_nullable_in(typ.clone()),
                SigParamDir::Out => sig.add_out(typ.clone()),
                SigParamDir::OptionalOut => sig.add_optional_out(typ.clone()),
                SigParamDir::InOut => sig.add_in_out(typ.clone()),
                SigParamDir::NullableInOut => sig.add_nullable_in_out(typ.clone()),
            };
        }
        match &self.return_conv {
            SigReturnConv::HResult => sig,
            SigReturnConv::SemanticHResult => sig.preserve_hresult(),
            SigReturnConv::Void => sig.returns_void(),
            SigReturnConv::Direct(typ, _) => sig.returns(typ.clone()),
        }
    }

    fn output_contracts(&self) -> Arc<[PyOutputContract]> {
        let mut contracts = Vec::new();
        match &self.return_conv {
            SigReturnConv::HResult | SigReturnConv::Void => {}
            SigReturnConv::SemanticHResult => contracts.push(PyOutputContract::Default),
            SigReturnConv::Direct(_, contract) => contracts.push(*contract),
        }
        for (dir, _, contract) in &self.params {
            if dir.is_output() {
                contracts.push(*contract);
            }
        }
        contracts.into()
    }

    fn push_param(&self, dir: SigParamDir, typ: &DynComType, context: &str) -> PyResult<Self> {
        let native_typ = typ.require_param_type(context)?;
        let mut next = self.clone();
        next.params.push((dir, native_typ, typ.output_contract));
        Ok(next)
    }
}

#[pymethods]
impl DynComMethodSig {
    #[new]
    fn new() -> Self {
        Self {
            params: Vec::new(),
            return_conv: SigReturnConv::HResult,
        }
    }

    fn add_in(&self, typ: &DynComType) -> PyResult<Self> {
        self.push_param(SigParamDir::In, typ, "add_in()")
    }

    fn add_nullable_in(&self, typ: &DynComType) -> PyResult<Self> {
        self.push_param(SigParamDir::NullableIn, typ, "add_nullable_in()")
    }

    fn add_out(&self, typ: &DynComType) -> PyResult<Self> {
        self.push_param(SigParamDir::Out, typ, "add_out()")
    }

    fn add_optional_out(&self, typ: &DynComType) -> PyResult<Self> {
        self.push_param(SigParamDir::OptionalOut, typ, "add_optional_out()")
    }

    fn add_in_out(&self, typ: &DynComType) -> PyResult<Self> {
        self.push_param(SigParamDir::InOut, typ, "add_in_out()")
    }

    fn add_nullable_in_out(&self, typ: &DynComType) -> PyResult<Self> {
        self.push_param(SigParamDir::NullableInOut, typ, "add_nullable_in_out()")
    }

    fn hresult(&self) -> Self {
        let mut next = self.clone();
        next.return_conv = SigReturnConv::HResult;
        next
    }

    fn semantic_hresult(&self) -> Self {
        let mut next = self.clone();
        next.return_conv = SigReturnConv::SemanticHResult;
        next
    }

    fn void_return(&self) -> Self {
        let mut next = self.clone();
        next.return_conv = SigReturnConv::Void;
        next
    }

    fn direct(&self, ret_type: &DynComType) -> PyResult<Self> {
        let mut next = self.clone();
        match &ret_type.inner {
            None => {
                next.return_conv = SigReturnConv::Void;
                Ok(next)
            }
            Some(typ) if ret_type.supports_direct_return => {
                next.return_conv = SigReturnConv::Direct(typ.clone(), ret_type.output_contract);
                Ok(next)
            }
            Some(_) => Err(PyValueError::new_err(format!(
                "DynComType.{}() is not supported as a direct native return type",
                ret_type.kind_name
            ))),
        }
    }
}

#[pyclass(frozen, module = "dynwinrt.com.unsafe")]
pub struct DynComInterface {
    inner: dynwinrt::com::Interface,
    output_contracts: Arc<RwLock<BTreeMap<usize, Arc<[PyOutputContract]>>>>,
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
            output_contracts: Arc::new(RwLock::new(BTreeMap::new())),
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
            output_contracts: Arc::new(RwLock::new(BTreeMap::new())),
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
            output_contracts: Arc::new(RwLock::new(BTreeMap::new())),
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
            .map_err(map_dynwinrt_error)?;
        Ok(Self {
            inner,
            output_contracts: Arc::clone(&self.output_contracts),
        })
    }

    fn add_method_at(
        &self,
        vtable_index: &Bound<'_, PyAny>,
        name: String,
        sig: &DynComMethodSig,
    ) -> PyResult<Self> {
        let slot = parse_usize(vtable_index, "vtable_index")?;
        let contracts = sig.output_contracts();
        let mut contracts_map = self
            .output_contracts
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let inner = self
            .inner
            .clone()
            .add_method_at(slot, &name, sig.to_native_signature())
            .map_err(map_dynwinrt_error)?;
        contracts_map.insert(slot, contracts);
        drop(contracts_map);
        Ok(Self {
            inner,
            output_contracts: Arc::clone(&self.output_contracts),
        })
    }

    fn method(&self, vtable_index: &Bound<'_, PyAny>) -> PyResult<DynComMethodHandle> {
        let slot = parse_usize(vtable_index, "vtable_index")?;
        let contracts_map = self
            .output_contracts
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let handle = self.inner.method(slot).ok_or_else(|| {
            PyRuntimeError::new_err(format!("No COM method at vtable index {slot}"))
        })?;
        let contracts = contracts_map
            .get(&slot)
            .cloned()
            .unwrap_or_else(|| Arc::from([]));
        drop(contracts_map);
        Ok(DynComMethodHandle {
            inner: handle,
            output_contracts: contracts,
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

#[pyclass(frozen, module = "dynwinrt.com.unsafe")]
pub struct DynComMethodHandle {
    inner: dynwinrt::com::MethodHandle,
    output_contracts: Arc<[PyOutputContract]>,
}

impl DynComMethodHandle {
    fn invoke_common(
        &self,
        py: Python<'_>,
        receiver: &Bound<'_, DynComValue>,
        args: Option<&Bound<'_, PyAny>>,
        operation: &str,
    ) -> PyResult<Vec<DynComValue>> {
        drain_foreign_com_drops(Some(py));
        let (object, _receiver_pin) = receiver.get().pin_receiver(operation)?;
        let mut native_args = Vec::new();
        let mut arg_pins = Vec::new();
        if let Some(args) = args {
            let seq = args.cast::<PySequence>().map_err(|_| {
                PyTypeError::new_err(format!(
                    "{operation} args must be a sequence of DynComValue"
                ))
            })?;
            let len = seq.len()?;
            native_args.reserve(len);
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
                let (native_val, pin) = com_arg.get().pin_argument(operation)?;
                native_args.push(native_val);
                arg_pins.push(pin);
            }
        }
        let method = &self.inner;
        let args_slice = native_args.as_slice();
        let raw_results = detach_native(
            py,
            (method, &object, args_slice),
            move |(method, object, args_slice)| unsafe {
                method.invoke_values_with_output_kinds(object.as_raw(), args_slice)
            },
        )
        .map_err(map_dynwinrt_error)?;
        drop(arg_pins);
        drop(_receiver_pin);
        DynComValue::from_invoke_outputs(raw_results, &self.output_contracts)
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
}

// ======================================================================
// WinRT <-> Classic COM bridge helpers
// ======================================================================

fn extract_iunknown_from_any(
    value: &Bound<'_, PyAny>,
    operation: &str,
) -> PyResult<(IUnknown, Option<crate::com_value::ComInvocationPin>)> {
    if let Ok(com_val) = value.cast::<DynComValue>() {
        let (unk, pin) = com_val.get().pin_receiver(operation)?;
        return Ok((unk, Some(pin)));
    }
    if let Ok(winrt_val) = value.cast::<DynWinRTValue>() {
        let unk = winrt_val.get().extract_com_iunknown(operation)?;
        return Ok((unk, None));
    }
    if let Some(inner) = value.getattr_opt("_obj")? {
        if let Ok(com_val) = inner.cast::<DynComValue>() {
            let (unk, pin) = com_val.get().pin_receiver(operation)?;
            return Ok((unk, Some(pin)));
        }
        if let Ok(winrt_val) = inner.cast::<DynWinRTValue>() {
            let unk = winrt_val.get().extract_com_iunknown(operation)?;
            return Ok((unk, None));
        }
    }
    Err(PyTypeError::new_err(format!(
        "{operation} requires a managed DynComValue, DynWinRTValue, or generated wrapper, not {}",
        value.get_type().name()?
    )))
}

#[pyfunction]
fn from_winrt(value: &Bound<'_, PyAny>) -> PyResult<DynComValue> {
    if let Ok(winrt_val) = value.cast::<DynWinRTValue>() {
        let unk = winrt_val.get().extract_com_iunknown("from_winrt()")?;
        return DynComValue::from_com_object(unk);
    }
    if let Some(inner) = value.getattr_opt("_obj")?
        && let Ok(winrt_val) = inner.cast::<DynWinRTValue>()
    {
        let unk = winrt_val.get().extract_com_iunknown("from_winrt()")?;
        return DynComValue::from_com_object(unk);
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

struct RawComPtr(*mut c_void);

// Safety: only passed synchronously on the same OS thread through detach_native.
unsafe impl SameThreadNative for RawComPtr {}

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
        let (raw_unk, was_tracked) = {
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
            (raw_unk, was_tracked)
        };
        drained_any = true;
        if raw_unk != 0 {
            if ctx.owner == current {
                detach_native(py, RawComPtr(raw_unk as *mut c_void), |ptr| {
                    drop(unsafe { IUnknown::from_raw(ptr.0) });
                });
            } else {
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
        let (ctx, raw_unk, was_tracked) = {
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
            let (raw_unk, was_tracked) = if guard.state == CapsuleState::Consumed {
                (0, std::mem::replace(&mut guard.tracked, false))
            } else {
                guard.state = CapsuleState::Consumed;
                (
                    std::mem::replace(&mut guard.raw_unk, 0),
                    std::mem::replace(&mut guard.tracked, false),
                )
            };
            drop(guard);
            (ctx, raw_unk, was_tracked)
        };
        if raw_unk != 0 {
            let raw_ptr = raw_unk as *mut c_void;
            if ctx.owner == ComOwner::current() {
                drop(IUnknown::from_raw(raw_ptr));
                if was_tracked {
                    decrement_tracked_handle(&ctx.foreign_drops);
                }
            } else if thread::current().id() != ctx.owner.thread {
                enqueue_foreign_com_drop(&ctx.foreign_drops, ctx.owner, raw_ptr, was_tracked);
            } else {
                log_unsafe_native_owner_drop();
                if was_tracked {
                    decrement_tracked_handle(&ctx.foreign_drops);
                }
            }
        } else if was_tracked {
            decrement_tracked_handle(&ctx.foreign_drops);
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
    let (unk, _pin) = extract_iunknown_from_any(value, "to_capsule()")?;
    let owned_name = if name_str == DEFAULT_CAPSULE_NAME {
        None
    } else {
        Some(
            CString::new(name_str)
                .map_err(|_| PyValueError::new_err("capsule name contains embedded NUL"))?,
        )
    };
    // Transfer +1 AddRef'd ownership into the PyCapsule + ComCapsuleContext.
    let raw_unk = unk.into_raw();
    let ctx = Arc::new(ComCapsuleContext {
        owner,
        foreign_drops: current_thread_foreign_drops(),
        inner: Mutex::new(CapsuleInner {
            state: CapsuleState::Live,
            borrows: 0,
            raw_unk: raw_unk as usize,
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
        unsafe { drop(IUnknown::from_raw(raw_unk)) };
        return Err(PyErr::fetch(py));
    }
    ctx.inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .capsule_obj = capsule_ptr as usize;
    let ctx_raw = Arc::into_raw(Arc::clone(&ctx));
    if unsafe { ffi::PyCapsule_SetContext(capsule_ptr, ctx_raw.cast_mut().cast::<c_void>()) } != 0 {
        unsafe {
            let _ = ffi::PyCapsule_SetDestructor(capsule_ptr, None);
            ffi::Py_DECREF(capsule_ptr);
            drop(Arc::from_raw(ctx_raw));
            drop(IUnknown::from_raw(raw_unk));
        }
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
                    inner.raw_unk as *mut c_void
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
                raw_ptr: verified_raw,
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
            mut guard,
        } => {
            let mut finalize_our_adoption = || -> PyResult<()> {
                let was_tracked = {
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
                    let was_tracked = std::mem::replace(&mut inner.tracked, false);
                    mark_our_capsule_consumed_unlocked(py, capsule.as_ptr())?;
                    was_tracked
                };
                guard.disarm();
                if was_tracked {
                    decrement_tracked_handle(&ctx.foreign_drops);
                }
                Ok(())
            };

            if let Some(target_iid) = target_iid {
                let queried = detach_native(py, RawComPtr(raw_ptr), move |ptr| {
                    let borrowed = unsafe { IUnknown::from_raw_borrowed(&ptr.0) }
                        .ok_or_else(|| windows::core::Error::from_hresult(E_POINTER))?;
                    let mut out = std::ptr::null_mut();
                    unsafe { borrowed.query(&target_iid, &mut out) }.ok()?;
                    if out.is_null() {
                        return Err(windows::core::Error::from_hresult(E_NOINTERFACE));
                    }
                    Ok(unsafe { IUnknown::from_raw(out) })
                })
                .map_err(map_windows_error)?;
                if adopt {
                    finalize_our_adoption()?;
                    detach_native(py, RawComPtr(raw_ptr), |ptr| {
                        drop(unsafe { IUnknown::from_raw(ptr.0) });
                    });
                }
                DynComValue::from_com_object(queried)
            } else if adopt {
                finalize_our_adoption()?;
                let adopted = unsafe { IUnknown::from_raw(raw_ptr) };
                DynComValue::from_com_object(adopted)
            } else {
                let cloned = detach_native(py, RawComPtr(raw_ptr), |ptr| {
                    let borrowed = unsafe { IUnknown::from_raw_borrowed(&ptr.0) }
                        .ok_or_else(|| windows::core::Error::from_hresult(E_POINTER))?;
                    Ok::<IUnknown, windows::core::Error>(borrowed.clone())
                })
                .map_err(map_windows_error)?;
                DynComValue::from_com_object(cloned)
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
                    let borrowed = unsafe { IUnknown::from_raw_borrowed(&ptr.0) }
                        .ok_or_else(|| windows::core::Error::from_hresult(E_POINTER))?;
                    let mut out = std::ptr::null_mut();
                    unsafe { borrowed.query(&target_iid, &mut out) }.ok()?;
                    if out.is_null() {
                        return Err(windows::core::Error::from_hresult(E_NOINTERFACE));
                    }
                    Ok(unsafe { IUnknown::from_raw(out) })
                })
                .map_err(map_windows_error)?;
                if adopt {
                    consume_foreign()?;
                    detach_native(py, RawComPtr(raw_ptr), |ptr| {
                        drop(unsafe { IUnknown::from_raw(ptr.0) });
                    });
                }
                DynComValue::from_com_object(queried)
            } else if adopt {
                consume_foreign()?;
                let adopted = unsafe { IUnknown::from_raw(raw_ptr) };
                DynComValue::from_com_object(adopted)
            } else {
                let cloned = detach_native(py, RawComPtr(raw_ptr), |ptr| {
                    let borrowed = unsafe { IUnknown::from_raw_borrowed(&ptr.0) }
                        .ok_or_else(|| windows::core::Error::from_hresult(E_POINTER))?;
                    Ok::<IUnknown, windows::core::Error>(borrowed.clone())
                })
                .map_err(map_windows_error)?;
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
    m.add_class::<DynComType>()?;
    m.add_class::<DynComMethodSig>()?;
    m.add_class::<DynComInterface>()?;
    m.add_class::<DynComMethodHandle>()?;
    m.add_class::<DynComValue>()?;

    // Functions
    m.add_function(wrap_pyfunction!(initialize_com, &m)?)?;
    m.add_function(wrap_pyfunction!(uninitialize_com, &m)?)?;
    m.add_function(wrap_pyfunction!(co_create_instance, &m)?)?;
    m.add_function(wrap_pyfunction!(co_get_class_object, &m)?)?;
    m.add_function(wrap_pyfunction!(co_get_malloc, &m)?)?;
    m.add_function(wrap_pyfunction!(create_error_info, &m)?)?;
    m.add_function(wrap_pyfunction!(get_error_info, &m)?)?;
    m.add_function(wrap_pyfunction!(set_error_info, &m)?)?;
    m.add_function(wrap_pyfunction!(from_winrt, &m)?)?;
    m.add_function(wrap_pyfunction!(to_winrt, &m)?)?;
    m.add_function(wrap_pyfunction!(to_capsule, &m)?)?;
    m.add_function(wrap_pyfunction!(from_capsule, &m)?)?;
    m.add_function(wrap_pyfunction!(parse_guid_value, &m)?)?;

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
                dynwinrt::com::enter_com_apartment(dynwinrt::com::ApartmentType::MultiThreaded)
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
            output_contracts: Arc::new(RwLock::new(BTreeMap::new())),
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
                        let contracts_map = iface
                            .output_contracts
                            .read()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        if iface.inner.method(slot).is_some() {
                            let contracts = contracts_map
                                .get(&slot)
                                .expect("method handle must never be visible before its contracts");
                            assert_eq!(&**contracts, &[PyOutputContract::CoTaskMemWideString]);
                            break;
                        }
                        drop(contracts_map);
                        thread::yield_now();
                    }
                }
            }));
        }

        barrier.wait();
        for slot in 3usize..67 {
            let contracts = sig.output_contracts();
            let mut contracts_map = iface
                .output_contracts
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let _ = iface
                .inner
                .clone()
                .add_method_at(slot, &format!("M{slot}"), sig.to_native_signature())
                .expect("add_method_at");
            contracts_map.insert(slot, contracts);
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
                dynwinrt::com::enter_com_apartment(dynwinrt::com::ApartmentType::MultiThreaded)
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
}
