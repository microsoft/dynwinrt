// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Python Classic COM core runtime (`dynwinrt.dynwinrt._com` private submodule).
//!
//! Exposes `ComApartment`, activation & `IErrorInfo` helpers, `DynComType`,
//! `DynComMethodSig`, `DynComInterface`, `DynComMethodHandle`, `DynComValue`,
//! WinRT↔COM `IUnknown` bridge, and `PyCapsule` interop (`to_capsule` / `from_capsule`).

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::thread::{self, ThreadId};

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
    ComOwner, DynComValue, ForeignComDropQueue, current_thread_foreign_drops,
    drain_com_apartment_values, drain_foreign_com_drops, enqueue_foreign_com_drop,
};
use crate::errors::{map_dynwinrt_error, map_windows_error};
use crate::runtime::{
    ApartmentCategory, DynWinRTValue, SameThreadNative, TABLE, WinGUID, current_apartment_category,
    detach_native, drain_winrt_apartment_owners, is_in_native_callback,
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

static CAPSULE_MUTATION_LOCK: Mutex<()> = Mutex::new(());
static FOREIGN_ADOPTING: LazyLock<Mutex<HashSet<usize>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

thread_local! {
    static MANUAL_COM_APARTMENT_DEPTH: Cell<usize> = const { Cell::new(0) };
    static COM_APARTMENT_CAPSULES: RefCell<Vec<Weak<ComCapsuleContext>>> =
        const { RefCell::new(Vec::new()) };
}

pub(crate) fn drain_all_com_apartment_state(py: Python<'_>) -> PyResult<()> {
    drain_com_apartment_capsules(py)?;
    drain_com_apartment_values(py)?;
    Ok(())
}

// ======================================================================
// ComApartment context manager & initialize_com / uninitialize_com
// ======================================================================

struct ComApartmentState {
    lease: Option<dynwinrt::com::ExplicitComApartment>,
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
        let is_active = {
            let state = self
                .state
                .lock()
                .map_err(|_| PyRuntimeError::new_err("ComApartment state is poisoned"))?;
            state.lease.is_some()
        };
        if !is_active {
            return Ok(());
        }
        if is_in_native_callback() && total_managed_apartment_depth() <= 1 {
            return Err(PyRuntimeError::new_err(format!(
                "{operation} cannot uninitialize the final COM apartment during a synchronous native callback"
            )));
        }
        if total_managed_apartment_depth() == 1 {
            drain_all_com_apartment_state(py)?;
            drain_winrt_apartment_owners(py)?;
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
        let lease = self
            .state
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .lease
            .take();
        let Some(mut lease) = lease else {
            return;
        };
        if thread::current().id() != self.owner_thread {
            dynwinrt::diagnostics::stderr_ln!(
                "ComApartment was dropped on a different OS thread; CoUninitialize() was not called."
            );
            // ExplicitComApartment::drop intentionally never calls CoUninitialize().
            drop(lease);
            return;
        }
        if is_in_native_callback() && total_managed_apartment_depth() <= 1 {
            dynwinrt::diagnostics::stderr_ln!(
                "ComApartment was dropped during a synchronous native callback; CoUninitialize() was skipped."
            );
            drop(lease);
            return;
        }
        if total_managed_apartment_depth() == 1 {
            if !python_gil_usable() {
                dynwinrt::diagnostics::stderr_ln!(
                    "ComApartment was dropped without a usable Python GIL; CoUninitialize() was skipped."
                );
                drop(lease);
                return;
            }
            let drained = Python::try_attach(|py| {
                drain_all_com_apartment_state(py).is_ok()
                    && drain_winrt_apartment_owners(py).is_ok()
            });
            if drained != Some(true) {
                drop(lease);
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
            state: Mutex::new(ComApartmentState { lease: None }),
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

    fn __repr__(&self) -> PyResult<String> {
        self.check_owner_thread("ComApartment.__repr__()")?;
        Ok(format!(
            "ComApartment(apartment_type={:#x}, active={})",
            self.apartment_type_code,
            self.is_active()
        ))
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
    if total_managed_apartment_depth() == 1 {
        drain_all_com_apartment_state(py)?;
        drain_winrt_apartment_owners(py)?;
    }
    MANUAL_COM_APARTMENT_DEPTH.with(|depth| depth.set(manual_depth - 1));
    if let Err(err) = dynwinrt::com::co_uninitialize() {
        MANUAL_COM_APARTMENT_DEPTH.with(|depth| depth.set(depth.get() + 1));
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
    let result =
        detach_native(py, (), |_| dynwinrt::com::co_get_malloc()).map_err(map_dynwinrt_error)?;
    DynComValue::from_com_winrt_value(result)
}

#[pyfunction]
fn create_error_info(py: Python<'_>) -> PyResult<DynComValue> {
    let result = detach_native(py, (), |_| dynwinrt::com::create_error_info())
        .map_err(map_dynwinrt_error)?;
    DynComValue::from_com_winrt_value(result)
}

#[pyfunction]
fn get_error_info(py: Python<'_>) -> PyResult<Option<DynComValue>> {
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
}

impl DynComType {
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
        Self {
            inner: Some(dynwinrt::com::Type::winrt(TABLE.i8_type())),
            kind_name: "i8",
            supports_direct_return: true,
        }
    }

    #[staticmethod]
    fn u8() -> Self {
        Self {
            inner: Some(dynwinrt::com::Type::winrt(TABLE.u8_type())),
            kind_name: "u8",
            supports_direct_return: true,
        }
    }

    #[staticmethod]
    fn i16() -> Self {
        Self {
            inner: Some(dynwinrt::com::Type::winrt(TABLE.i16_type())),
            kind_name: "i16",
            supports_direct_return: true,
        }
    }

    #[staticmethod]
    fn u16() -> Self {
        Self {
            inner: Some(dynwinrt::com::Type::winrt(TABLE.u16_type())),
            kind_name: "u16",
            supports_direct_return: true,
        }
    }

    #[staticmethod]
    fn i32() -> Self {
        Self {
            inner: Some(dynwinrt::com::Type::winrt(TABLE.i32_type())),
            kind_name: "i32",
            supports_direct_return: true,
        }
    }

    #[staticmethod]
    fn u32() -> Self {
        Self {
            inner: Some(dynwinrt::com::Type::winrt(TABLE.u32_type())),
            kind_name: "u32",
            supports_direct_return: true,
        }
    }

    #[staticmethod]
    fn i64() -> Self {
        Self {
            inner: Some(dynwinrt::com::Type::winrt(TABLE.i64_type())),
            kind_name: "i64",
            supports_direct_return: true,
        }
    }

    #[staticmethod]
    fn u64() -> Self {
        Self {
            inner: Some(dynwinrt::com::Type::winrt(TABLE.u64_type())),
            kind_name: "u64",
            supports_direct_return: true,
        }
    }

    #[staticmethod]
    fn isize_type() -> Self {
        #[cfg(target_pointer_width = "64")]
        let handle = TABLE.i64_type();
        #[cfg(target_pointer_width = "32")]
        let handle = TABLE.i32_type();
        Self {
            inner: Some(dynwinrt::com::Type::winrt(handle)),
            kind_name: "isize",
            supports_direct_return: true,
        }
    }

    #[staticmethod]
    fn usize_type() -> Self {
        #[cfg(target_pointer_width = "64")]
        let handle = TABLE.u64_type();
        #[cfg(target_pointer_width = "32")]
        let handle = TABLE.u32_type();
        Self {
            inner: Some(dynwinrt::com::Type::winrt(handle)),
            kind_name: "usize",
            supports_direct_return: true,
        }
    }

    #[staticmethod]
    fn f32() -> Self {
        Self {
            inner: Some(dynwinrt::com::Type::winrt(TABLE.f32_type())),
            kind_name: "f32",
            supports_direct_return: true,
        }
    }

    #[staticmethod]
    fn f64() -> Self {
        Self {
            inner: Some(dynwinrt::com::Type::winrt(TABLE.f64_type())),
            kind_name: "f64",
            supports_direct_return: true,
        }
    }

    #[staticmethod]
    fn bool_type() -> Self {
        Self {
            inner: Some(dynwinrt::com::Type::winrt(TABLE.bool_type())),
            kind_name: "bool",
            supports_direct_return: true,
        }
    }

    #[staticmethod]
    fn win32_bool() -> Self {
        Self {
            inner: Some(dynwinrt::com::Type::winrt(TABLE.i32_type())),
            kind_name: "win32_bool",
            supports_direct_return: true,
        }
    }

    #[staticmethod]
    fn char16() -> Self {
        Self {
            inner: Some(dynwinrt::com::Type::winrt(TABLE.char16_type())),
            kind_name: "char16",
            supports_direct_return: true,
        }
    }

    #[staticmethod]
    fn hresult() -> Self {
        Self {
            inner: Some(dynwinrt::com::Type::winrt(TABLE.hresult())),
            kind_name: "hresult",
            supports_direct_return: true,
        }
    }

    #[staticmethod]
    fn guid() -> Self {
        Self {
            inner: Some(dynwinrt::com::Type::winrt(TABLE.guid_type())),
            kind_name: "guid",
            supports_direct_return: false,
        }
    }

    #[staticmethod]
    fn refguid() -> Self {
        Self {
            inner: Some(dynwinrt::com::Type::pointer()),
            kind_name: "refguid",
            supports_direct_return: true,
        }
    }

    #[staticmethod]
    fn refiid() -> Self {
        Self {
            inner: Some(dynwinrt::com::Type::pointer()),
            kind_name: "refiid",
            supports_direct_return: true,
        }
    }

    #[staticmethod]
    fn handle_value() -> Self {
        Self {
            inner: Some(dynwinrt::com::Type::borrowed_handle_output()),
            kind_name: "handle_value",
            supports_direct_return: true,
        }
    }

    #[staticmethod]
    #[pyo3(signature = (*, nullable=false))]
    fn bstr(nullable: bool) -> Self {
        Self {
            inner: Some(if nullable {
                dynwinrt::com::Type::nullable_bstr()
            } else {
                dynwinrt::com::Type::bstr()
            }),
            kind_name: if nullable { "nullable_bstr" } else { "bstr" },
            supports_direct_return: false,
        }
    }

    #[staticmethod]
    fn hstring() -> Self {
        Self {
            inner: Some(dynwinrt::com::Type::winrt(TABLE.hstring())),
            kind_name: "hstring",
            supports_direct_return: false,
        }
    }

    #[staticmethod]
    fn pwstr() -> Self {
        Self {
            inner: Some(dynwinrt::com::Type::pointer()),
            kind_name: "pwstr",
            supports_direct_return: true,
        }
    }

    #[staticmethod]
    fn pstr() -> Self {
        Self {
            inner: Some(dynwinrt::com::Type::pointer()),
            kind_name: "pstr",
            supports_direct_return: true,
        }
    }

    #[staticmethod]
    fn interface_type(iid: &Bound<'_, PyAny>) -> PyResult<Self> {
        let guid = parse_guid(iid, "iid")?;
        Ok(Self {
            inner: Some(dynwinrt::com::Type::winrt(TABLE.interface(guid))),
            kind_name: "interface",
            supports_direct_return: false,
        })
    }

    #[staticmethod]
    fn com_object() -> Self {
        Self {
            inner: Some(dynwinrt::com::Type::winrt(TABLE.interface(IUnknown::IID))),
            kind_name: "com_object",
            supports_direct_return: false,
        }
    }

    #[staticmethod]
    fn owned_com_pointer() -> Self {
        Self {
            inner: Some(dynwinrt::com::Type::owned_com_pointer()),
            kind_name: "owned_com_pointer",
            supports_direct_return: true,
        }
    }

    #[staticmethod]
    fn co_task_mem_pointer() -> Self {
        Self {
            inner: Some(dynwinrt::com::Type::co_task_mem_pointer()),
            kind_name: "co_task_mem_pointer",
            supports_direct_return: true,
        }
    }

    #[staticmethod]
    fn co_task_mem_wide_string() -> Self {
        Self {
            inner: Some(dynwinrt::com::Type::co_task_mem_wide_string()),
            kind_name: "co_task_mem_wide_string",
            supports_direct_return: false,
        }
    }

    #[staticmethod]
    fn data_pointer() -> Self {
        Self {
            inner: Some(dynwinrt::com::Type::pointer()),
            kind_name: "data_pointer",
            supports_direct_return: true,
        }
    }

    #[staticmethod]
    fn void_type() -> Self {
        Self {
            inner: None,
            kind_name: "void",
            supports_direct_return: false,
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

#[derive(Clone)]
enum SigReturnConv {
    HResult,
    SemanticHResult,
    Void,
    Direct(dynwinrt::com::Type),
}

#[pyclass(frozen, from_py_object, module = "dynwinrt.com.unsafe")]
#[derive(Clone)]
pub struct DynComMethodSig {
    params: Vec<(SigParamDir, dynwinrt::com::Type)>,
    return_conv: SigReturnConv,
}

impl DynComMethodSig {
    fn to_native_signature(&self) -> dynwinrt::com::MethodSignature {
        let mut sig = dynwinrt::com::MethodSignature::new(&TABLE);
        for (dir, typ) in &self.params {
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
            SigReturnConv::Direct(typ) => sig.returns(typ.clone()),
        }
    }

    fn push_param(&self, dir: SigParamDir, typ: &DynComType, context: &str) -> PyResult<Self> {
        let native_typ = typ.require_param_type(context)?;
        let mut next = self.clone();
        next.params.push((dir, native_typ));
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
                next.return_conv = SigReturnConv::Direct(typ.clone());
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
pub struct DynComInterface(dynwinrt::com::Interface);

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
        Ok(Self(dynwinrt::com::register_interface(
            &TABLE, &name, guid, base,
        )))
    }

    #[staticmethod]
    fn register_iunknown(name: String, iid: &Bound<'_, PyAny>) -> PyResult<Self> {
        let guid = parse_guid(iid, "iid")?;
        Ok(Self(dynwinrt::com::register_interface(
            &TABLE,
            &name,
            guid,
            dynwinrt::com::InterfaceBase::IUnknown,
        )))
    }

    #[staticmethod]
    fn register_iinspectable(name: String, iid: &Bound<'_, PyAny>) -> PyResult<Self> {
        let guid = parse_guid(iid, "iid")?;
        Ok(Self(dynwinrt::com::register_interface(
            &TABLE,
            &name,
            guid,
            dynwinrt::com::InterfaceBase::IInspectable,
        )))
    }

    #[getter]
    fn name(&self) -> String {
        self.0.name().to_owned()
    }

    #[getter]
    fn iid(&self) -> WinGUID {
        WinGUID(self.0.iid())
    }

    fn add_base_interface(&self, iid: &Bound<'_, PyAny>) -> PyResult<Self> {
        let guid = parse_guid(iid, "iid")?;
        self.0
            .clone()
            .add_base_interface(guid)
            .map(Self)
            .map_err(map_dynwinrt_error)
    }

    fn add_method_at(
        &self,
        vtable_index: &Bound<'_, PyAny>,
        name: String,
        sig: &DynComMethodSig,
    ) -> PyResult<Self> {
        let slot = parse_usize(vtable_index, "vtable_index")?;
        self.0
            .clone()
            .add_method_at(slot, &name, sig.to_native_signature())
            .map(Self)
            .map_err(map_dynwinrt_error)
    }

    fn method(&self, vtable_index: &Bound<'_, PyAny>) -> PyResult<DynComMethodHandle> {
        let slot = parse_usize(vtable_index, "vtable_index")?;
        self.0
            .method(slot)
            .map(DynComMethodHandle)
            .ok_or_else(|| PyRuntimeError::new_err(format!("No COM method at vtable index {slot}")))
    }

    fn __repr__(&self) -> String {
        format!(
            "DynComInterface(name={:?}, iid={:?})",
            self.0.name(),
            self.0.iid()
        )
    }
}

#[pyclass(frozen, module = "dynwinrt.com.unsafe")]
pub struct DynComMethodHandle(dynwinrt::com::MethodHandle);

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
        let method = &self.0;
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
        DynComValue::from_invoke_outputs(raw_results)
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
        if self.0.result_count() > 1 {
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
}

struct ComCapsuleContext {
    owner: ComOwner,
    foreign_drops: Option<Arc<Mutex<ForeignComDropQueue>>>,
    inner: Mutex<CapsuleInner>,
    /// Owns the backing C-string when the caller supplied a non-default capsule name.
    _owned_name: Option<CString>,
}

// Safety: all access to raw_unk checks owner thread/apartment, and cross-thread
// drops route back to the owning thread via foreign_drops.
unsafe impl Send for ComCapsuleContext {}
unsafe impl Sync for ComCapsuleContext {}

struct RawComPtr(*mut c_void);

// Safety: only passed synchronously on the same OS thread through detach_native.
unsafe impl SameThreadNative for RawComPtr {}

fn track_capsule_if_in_apartment(ctx: &Arc<ComCapsuleContext>) {
    if total_managed_apartment_depth() == 0 {
        return;
    }
    let _ = COM_APARTMENT_CAPSULES.try_with(|list| {
        if let Ok(mut list) = list.try_borrow_mut() {
            if list.len() >= 256 {
                list.retain(|weak| weak.strong_count() > 0);
            }
            list.push(Arc::downgrade(ctx));
        }
    });
}

fn drain_com_apartment_capsules(py: Python<'_>) -> PyResult<()> {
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
        return Ok(());
    }
    // Preflight: fail closed if any tracked capsule is mid-adoption or actively borrowed.
    for weak in &batch {
        if let Some(ctx) = weak.upgrade() {
            let guard = ctx
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.state == CapsuleState::Adopting || guard.borrows > 0 {
                drop(guard);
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
    for weak in batch.into_iter().rev() {
        let Some(ctx) = weak.upgrade() else {
            continue;
        };
        let raw_unk = {
            let mut guard = ctx
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.state != CapsuleState::Live {
                continue;
            }
            guard.state = CapsuleState::Consumed;
            std::mem::replace(&mut guard.raw_unk, 0)
        };
        if raw_unk != 0 {
            if ctx.owner == current {
                detach_native(py, RawComPtr(raw_unk as *mut c_void), |ptr| {
                    drop(unsafe { IUnknown::from_raw(ptr.0) });
                });
            } else {
                log_unsafe_native_owner_drop();
            }
        }
    }
    Ok(())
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
        let ctx_ptr = {
            let _lock = CAPSULE_MUTATION_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let ptr = ffi::PyCapsule_GetContext(capsule);
            if !ffi::PyErr_Occurred().is_null() {
                ffi::PyErr_Clear();
            }
            let _ = ffi::PyCapsule_SetContext(capsule, std::ptr::null_mut());
            if !ffi::PyErr_Occurred().is_null() {
                ffi::PyErr_Clear();
            }
            ptr
        };
        if ctx_ptr.is_null() {
            return;
        }
        let ctx = Arc::from_raw(ctx_ptr.cast::<ComCapsuleContext>());
        let raw_unk = {
            let mut guard = ctx
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.state == CapsuleState::Consumed {
                0
            } else {
                guard.state = CapsuleState::Consumed;
                std::mem::replace(&mut guard.raw_unk, 0)
            }
        };
        if raw_unk != 0 {
            let raw_ptr = raw_unk as *mut c_void;
            if ctx.owner == ComOwner::current() {
                drop(IUnknown::from_raw(raw_ptr));
            } else if thread::current().id() != ctx.owner.thread {
                enqueue_foreign_com_drop(&ctx.foreign_drops, ctx.owner, raw_ptr);
            } else {
                log_unsafe_native_owner_drop();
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

fn mark_capsule_consumed_unlocked(
    py: Python<'_>,
    capsule_ptr: *mut ffi::PyObject,
    reclaim_our_ctx: bool,
) -> PyResult<Option<Arc<ComCapsuleContext>>> {
    let reclaimed = if reclaim_our_ctx {
        let ctx_ptr = unsafe { ffi::PyCapsule_GetContext(capsule_ptr) };
        if !ctx_ptr.is_null() {
            if unsafe { ffi::PyCapsule_SetContext(capsule_ptr, std::ptr::null_mut()) } != 0 {
                return Err(PyErr::fetch(py));
            }
            Some(unsafe { Arc::from_raw(ctx_ptr.cast::<ComCapsuleContext>()) })
        } else {
            None
        }
    } else {
        None
    };
    if unsafe { ffi::PyCapsule_SetPointer(capsule_ptr, consumed_sentinel_ptr()) } != 0 {
        return Err(PyErr::fetch(py));
    }
    if unsafe { ffi::PyCapsule_SetName(capsule_ptr, ADOPTED_CAPSULE_NAME_CSTR.as_ptr()) } != 0 {
        return Err(PyErr::fetch(py));
    }
    if unsafe { ffi::PyCapsule_SetDestructor(capsule_ptr, None) } != 0 {
        return Err(PyErr::fetch(py));
    }
    Ok(reclaimed)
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
    track_capsule_if_in_apartment(&ctx);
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

struct ForeignAdoptGuard {
    key: usize,
}

impl Drop for ForeignAdoptGuard {
    fn drop(&mut self) {
        let mut set = FOREIGN_ADOPTING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        set.remove(&self.key);
    }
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

    // Snapshot capsule metadata atomically under CAPSULE_MUTATION_LOCK so
    // concurrent free-threaded callers cannot race on header/context teardown.
    let (raw_ptr, our_ctx) = {
        let _lock = CAPSULE_MUTATION_LOCK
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
        (ptr, our_ctx)
    };

    // Path A: Capsule created by dynwinrt.com.to_capsule()
    if let Some(ctx) = our_ctx {
        let verified_raw = {
            let mut guard = ctx
                .inner
                .lock()
                .map_err(|_| PyRuntimeError::new_err("COM PyCapsule state is poisoned"))?;
            match guard.state {
                CapsuleState::Consumed => {
                    drop(guard);
                    // Opportunistically mark the Python capsule header consumed too.
                    let _lock = CAPSULE_MUTATION_LOCK
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let _ = mark_capsule_consumed_unlocked(py, capsule.as_ptr(), true);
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
                    if guard.raw_unk == 0 {
                        return Err(PyValueError::new_err("PyCapsule contains a null pointer"));
                    }
                    if adopt {
                        if guard.borrows > 0 {
                            return Err(PyRuntimeError::new_err(
                                "Cannot adopt PyCapsule while another import is in flight",
                            ));
                        }
                        guard.state = CapsuleState::Adopting;
                    } else {
                        guard.borrows = guard.borrows.checked_add(1).ok_or_else(|| {
                            PyRuntimeError::new_err("PyCapsule borrow counter overflow")
                        })?;
                    }
                    guard.raw_unk as *mut c_void
                }
            }
        };
        let mut state_guard = OurCapsuleGuard {
            ctx: Arc::clone(&ctx),
            adopt,
            active: true,
        };

        let mut finalize_our_adoption = || -> PyResult<Option<Arc<ComCapsuleContext>>> {
            let reclaimed = {
                let _lock = CAPSULE_MUTATION_LOCK
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let mut inner = ctx
                    .inner
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                inner.state = CapsuleState::Consumed;
                inner.raw_unk = 0;
                mark_capsule_consumed_unlocked(py, capsule.as_ptr(), true)?
            };
            state_guard.disarm();
            Ok(reclaimed)
        };

        if let Some(target_iid) = target_iid {
            let queried = detach_native(py, RawComPtr(verified_raw), move |ptr| {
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
                let _reclaimed = finalize_our_adoption()?;
                detach_native(py, RawComPtr(verified_raw), |ptr| {
                    drop(unsafe { IUnknown::from_raw(ptr.0) });
                });
            }
            return DynComValue::from_com_object(queried);
        } else if adopt {
            let _reclaimed = finalize_our_adoption()?;
            let adopted = unsafe { IUnknown::from_raw(verified_raw) };
            return DynComValue::from_com_object(adopted);
        } else {
            let cloned = detach_native(py, RawComPtr(verified_raw), |ptr| {
                let borrowed = unsafe { IUnknown::from_raw_borrowed(&ptr.0) }
                    .ok_or_else(|| windows::core::Error::from_hresult(E_POINTER))?;
                Ok::<IUnknown, windows::core::Error>(borrowed.clone())
            })
            .map_err(map_windows_error)?;
            return DynComValue::from_com_object(cloned);
        }
    }

    // Path B: Foreign PyCapsule (e.g. ctypes / C extension)
    let foreign_guard = if adopt {
        let key = capsule.as_ptr() as usize;
        let mut set = FOREIGN_ADOPTING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !set.insert(key) {
            return Err(PyRuntimeError::new_err(
                "PyCapsule is currently being adopted by another call",
            ));
        }
        Some(ForeignAdoptGuard { key })
    } else {
        None
    };

    let consume_foreign = || -> PyResult<()> {
        let _lock = CAPSULE_MUTATION_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let current_ptr = unsafe { ffi::PyCapsule_GetPointer(capsule.as_ptr(), c_name.as_ptr()) };
        if current_ptr.is_null() || current_ptr == consumed_sentinel_ptr() || current_ptr != raw_ptr
        {
            if unsafe { !ffi::PyErr_Occurred().is_null() } {
                unsafe { ffi::PyErr_Clear() };
            }
            return Err(PyValueError::new_err(
                "PyCapsule has already been consumed or modified",
            ));
        }
        let _ = mark_capsule_consumed_unlocked(py, capsule.as_ptr(), false)?;
        Ok(())
    };

    let result = if let Some(target_iid) = target_iid {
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
    };
    drop(foreign_guard);
    result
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
