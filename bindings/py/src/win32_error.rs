// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Python exception hierarchy and deterministic cleanup-failure recovery for
//! flat Win32 invocations (`DynWin32CallError(OSError)` & `DynWin32CleanupFailure`).
//!
//! All PyO3 classes here are `frozen` and safe under free-threaded CPython
//! (`gil_used = false`). Native `retry_cleanup()` runs under `py.detach(...)`.

use std::mem::ManuallyDrop;
use std::sync::Arc;

use dynwinrt::error_catalog::{
    ErrorLanguage, ErrorSurface, classify_call_error, classify_dynwinrt_error,
};
use dynwinrt::win32::{CallError, OwnedResource, ResultTarget};
use pyo3::exceptions::{
    PyMemoryError, PyNotImplementedError, PyOSError, PyRuntimeError, PyValueError,
};
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyTuple, PyType};
use windows::core::HRESULT;

use crate::com_automation::{NativeSend, drop_detached_if_attached};
use crate::errors::{annotate, os_error};
use crate::win32::DynWin32Resource;

const E_INVALIDARG: HRESULT = HRESULT(0x8007_0057_u32 as i32);
const E_OUTOFMEMORY: HRESULT = HRESULT(0x8007_000E_u32 as i32);
const E_NOTIMPL: HRESULT = HRESULT(0x8000_4001_u32 as i32);

static CALL_ERROR_TYPE: PyOnceLock<Py<PyType>> = PyOnceLock::new();

pub(crate) fn is_call_error(exc: &Bound<'_, pyo3::exceptions::PyBaseException>) -> bool {
    CALL_ERROR_TYPE
        .get(exc.py())
        .is_some_and(|ty| exc.is_instance(ty.bind(exc.py())).unwrap_or(false))
}

/// Maps a `windows_core::Error` from a Win32 runtime/cleanup operation to a
/// Python `OSError` preserving its Windows error / HRESULT code in `winerror`.
pub(crate) fn map_win32_windows_error(error: windows::core::Error) -> PyErr {
    os_error(ErrorSurface::Win32, error.message(), error.code().0)
}

/// Maps a `dynwinrt::Error` from Win32 descriptor, spec, or subsystem validation
/// to the most idiomatic Python exception type while preserving `winerror` on
/// native OS failures.
pub(crate) fn map_win32_error(error: dynwinrt::Error) -> PyErr {
    map_error(error, true)
}

/// Maps a `dynwinrt::Error` from a native subsystem lifecycle call (where
/// non-invalid-arg errors should preserve OS `winerror`).
pub(crate) fn map_win32_os_error(error: dynwinrt::Error) -> PyErr {
    map_error(error, false)
}

fn map_error(error: dynwinrt::Error, descriptor: bool) -> PyErr {
    let class = classify_dynwinrt_error(&error, ErrorLanguage::Python);
    let (err, hr) = match error {
        dynwinrt::Error::WindowsError(err) => {
            let hr = err.code();
            let exc = match hr {
                E_INVALIDARG => PyValueError::new_err(err.message()),
                E_OUTOFMEMORY => PyMemoryError::new_err(err.message()),
                E_NOTIMPL if descriptor => PyNotImplementedError::new_err(err.message()),
                _ => return map_win32_windows_error(err),
            };
            (exc, Some(hr.0))
        }
        other => (PyRuntimeError::new_err(other.message()), None),
    };
    annotate(err, ErrorSurface::Win32, class, hr)
}

/// Describes one owned native result whose cleanup failed during a flat Win32
/// invocation, exposing its shared `DynWin32Resource` owner for retry/recovery.
#[pyclass(frozen, module = "dynwinrt.win32")]
pub(crate) struct DynWin32CleanupFailure {
    target: ResultTarget,
    resource: ManuallyDrop<Arc<OwnedResource>>,
    error_code: i32,
    message: String,
}

impl Drop for DynWin32CleanupFailure {
    fn drop(&mut self) {
        let resource = unsafe { ManuallyDrop::take(&mut self.resource) };
        drop_detached_if_attached(NativeSend(resource));
    }
}

impl DynWin32CleanupFailure {
    fn from_core(failure: &dynwinrt::win32::CleanupFailure) -> Self {
        Self {
            target: failure.target(),
            resource: ManuallyDrop::new(Arc::clone(failure.resource())),
            error_code: failure.error().code().0,
            message: failure.error().to_string(),
        }
    }
}

#[pymethods]
impl DynWin32CleanupFailure {
    #[getter]
    fn target_kind(&self) -> &'static str {
        match self.target {
            ResultTarget::Return {} => "return",
            ResultTarget::Parameter { .. } => "parameter",
            ResultTarget::AggregateField { .. } => "aggregate-field",
        }
    }

    #[getter]
    fn parameter_index(&self) -> Option<usize> {
        match self.target {
            ResultTarget::Return {} => None,
            ResultTarget::Parameter { index } => Some(index),
            ResultTarget::AggregateField { parameter, .. } => Some(parameter),
        }
    }

    #[getter]
    fn field_index(&self) -> Option<usize> {
        match self.target {
            ResultTarget::AggregateField { field, .. } => Some(field),
            ResultTarget::Return {} | ResultTarget::Parameter { .. } => None,
        }
    }

    #[getter]
    fn error_code(&self) -> i32 {
        self.error_code
    }

    #[getter]
    fn message(&self) -> &str {
        &self.message
    }

    #[getter]
    fn resource(&self) -> DynWin32Resource {
        DynWin32Resource::from_arc(Arc::clone(&*self.resource))
    }

    fn __repr__(&self) -> String {
        format!(
            "DynWin32CleanupFailure(target_kind={:?}, error_code={:#x}, closed={})",
            self.target_kind(),
            self.error_code as u32,
            self.resource.is_closed(),
        )
    }
}

/// Private frozen native owner attached to `DynWin32CallError` instances raised
/// by `CallPlan::invoke()`. Never directly constructible from Python.
#[pyclass(frozen, module = "dynwinrt.dynwinrt._win32")]
pub(crate) struct _DynWin32CallErrorState {
    error: ManuallyDrop<Arc<CallError>>,
}

impl Drop for _DynWin32CallErrorState {
    fn drop(&mut self) {
        let error = unsafe { ManuallyDrop::take(&mut self.error) };
        drop_detached_if_attached(NativeSend(error));
    }
}

#[pymethods]
impl _DynWin32CallErrorState {
    fn cleanup_failures<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        let mut items = Vec::with_capacity(self.error.cleanup_failures().len());
        for failure in self.error.cleanup_failures() {
            items.push(Py::new(py, DynWin32CleanupFailure::from_core(failure))?);
        }
        PyTuple::new(py, items)
    }

    fn retry_cleanup(&self, py: Python<'_>) -> PyResult<()> {
        let error = Arc::clone(&*self.error);
        let result = py.detach(move || error.retry_cleanup());
        result.map_err(map_win32_windows_error)
    }
}

/// Registers `DynWin32CleanupFailure`, `_DynWin32CallErrorState`, and the
/// `DynWin32CallError(OSError)` exception subclass on `_win32`.
pub(crate) fn register_error_types(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    m.add_class::<DynWin32CleanupFailure>()?;
    m.add_class::<_DynWin32CallErrorState>()?;

    py.run(
        c"
class DynWin32CallError(OSError):
    \"\"\"OSError raised by a flat Win32 invocation, retaining any failed result cleanups for retry.\"\"\"

    __module__ = 'dynwinrt.win32'

    def __new__(cls, message='', *, winerror=None):
        if winerror is not None:
            return super().__new__(cls, 0, message, None, winerror)
        return super().__new__(cls, message)

    def __init__(self, message='', *, winerror=None):
        if winerror is not None:
            super().__init__(0, message, None, winerror)
        else:
            super().__init__(message)
        self._native_state = None
        self._cached_failures = ()

    @classmethod
    def _from_native(cls, message, winerror, state):
        inst = cls(message, winerror=winerror)
        inst._native_state = state
        inst._cached_failures = None
        return inst

    @property
    def cleanup_failures(self):
        if self._cached_failures is None:
            if self._native_state is None:
                self._cached_failures = ()
            else:
                self._cached_failures = self._native_state.cleanup_failures()
        return self._cached_failures

    def retry_cleanup(self):
        if self._native_state is None:
            return None
        return self._native_state.retry_cleanup()
",
        Some(&m.dict()),
        None,
    )?;

    let err_type = m.getattr("DynWin32CallError")?.cast_into::<PyType>()?;
    let _ = CALL_ERROR_TYPE.set(py, err_type.unbind());
    Ok(())
}

/// Converts a core `dynwinrt::win32::CallError` into a Python
/// `DynWin32CallError(OSError)` preserving `winerror`, `.cleanup_failures`,
/// and `.retry_cleanup()`.
pub(crate) fn raise_call_error(py: Python<'_>, context: &str, error: CallError) -> PyErr {
    let class = classify_call_error(&error, ErrorLanguage::Python);
    let winerror: Option<i32> = match error.source_error() {
        dynwinrt::Error::WindowsError(err) => Some(err.code().0),
        _ => None,
    };
    let message = format!("{context}{}", error.message());
    let Some(err_type) = CALL_ERROR_TYPE.get(py) else {
        let err = match winerror {
            Some(code) => PyOSError::new_err((0, message, Option::<String>::None, code)),
            None => PyOSError::new_err(message),
        };
        return annotate(err, ErrorSurface::Win32, class, winerror);
    };
    let state = match Py::new(
        py,
        _DynWin32CallErrorState {
            error: ManuallyDrop::new(Arc::new(error)),
        },
    ) {
        Ok(state) => state,
        Err(err) => return err,
    };
    match err_type
        .bind(py)
        .call_method1("_from_native", (message, winerror, state))
    {
        Ok(instance) => annotate(
            PyErr::from_value(instance),
            ErrorSurface::Win32,
            class,
            winerror,
        ),
        Err(err) => err,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win32::{DynWin32Function, register_win32_submodule};

    fn ensure_win32_registered(py: Python<'_>) {
        if CALL_ERROR_TYPE.get(py).is_none() {
            let parent = PyModule::new(py, "dynwinrt_test_parent").unwrap();
            register_win32_submodule(&parent).unwrap();
        }
    }

    #[test]
    fn call_error_inherits_oserror_and_retries_cleanup_after_unprotecting() {
        use windows::Win32::Foundation::{
            HANDLE, HANDLE_FLAG_PROTECT_FROM_CLOSE, SetHandleInformation,
        };
        use windows::Win32::System::Threading::CreateEventW;

        Python::initialize();
        Python::attach(|py| {
            ensure_win32_registered(py);

            // Create a real protected event and invoke ntdll!memmove(h, NULL, 0)
            // with a v3 discard contract to produce a genuine CallError with cleanup_failures.
            let handle = unsafe { CreateEventW(None, true, false, None) }.unwrap();
            unsafe {
                SetHandleInformation(
                    handle,
                    HANDLE_FLAG_PROTECT_FROM_CLOSE.0,
                    HANDLE_FLAG_PROTECT_FROM_CLOSE,
                )
            }
            .unwrap();
            let raw_handle = handle.0 as usize;

            let contract = serde_json::json!({
                "version": 3,
                "results": [{
                    "target": { "kind": "return" },
                    "onSuccess": {
                        "kind": "defined",
                        "ownership": { "kind": "owned", "cleanup": "close-handle" },
                        "delivery": "discard"
                    },
                    "onFailure": { "kind": "undefined" }
                }]
            })
            .to_string();

            let parsed = dynwinrt::win32::descriptor::parse_function_spec(
                dynwinrt::win32::descriptor::FunctionSpec {
                    dll: "ntdll.dll".into(),
                    entry_point: "memmove".into(),
                    parameters: vec![
                        dynwinrt::win32::descriptor::ParameterSpec {
                            typ: "handle".into(),
                            direction: "in".into(),
                            nullable: None,
                            cleanup: None,
                            consumes_resource: None,
                            resource_cleanup: None,
                            aggregate_descriptor: None,
                            pointee_descriptor: None,
                        },
                        dynwinrt::win32::descriptor::ParameterSpec {
                            typ: "pointer".into(),
                            direction: "in".into(),
                            nullable: Some(true),
                            cleanup: None,
                            consumes_resource: None,
                            resource_cleanup: None,
                            aggregate_descriptor: None,
                            pointee_descriptor: None,
                        },
                        dynwinrt::win32::descriptor::ParameterSpec {
                            typ: "u64".into(),
                            direction: "in".into(),
                            nullable: None,
                            cleanup: None,
                            consumes_resource: None,
                            resource_cleanup: None,
                            aggregate_descriptor: None,
                            pointee_descriptor: None,
                        },
                    ],
                    return_type: Some("handle".into()),
                    return_cleanup: Some("closeHandle".into()),
                    success_rule: Some("returnNonNull".into()),
                    capture_last_error: Some(false),
                    calling_convention: Some("cdecl".into()),
                    return_aggregate_descriptor: None,
                    call_contract_descriptor: Some(contract),
                },
            )
            .unwrap();

            let plan = unsafe { parsed.bind() }.unwrap();
            let call_err = unsafe {
                plan.invoke(&[
                    dynwinrt::win32::Value::Handle(raw_handle),
                    dynwinrt::win32::Value::Null,
                    dynwinrt::win32::Value::U64(0),
                ])
            }
            .unwrap_err();
            assert_eq!(call_err.cleanup_failures().len(), 1);

            let py_err = raise_call_error(py, "DynWin32Function ntdll.dll!memmove: ", call_err);
            let exc = py_err.value(py);
            assert!(exc.is_instance_of::<PyOSError>());
            assert!(exc.getattr("winerror").unwrap().extract::<i32>().is_ok());

            let failures = exc.getattr("cleanup_failures").unwrap();
            assert_eq!(failures.len().unwrap(), 1);
            let first = failures.get_item(0).unwrap();
            assert_eq!(
                first
                    .getattr("target_kind")
                    .unwrap()
                    .extract::<String>()
                    .unwrap(),
                "return"
            );
            assert!(first.getattr("parameter_index").unwrap().is_none());
            assert!(first.getattr("field_index").unwrap().is_none());
            let resource = first.getattr("resource").unwrap();
            assert_eq!(
                resource
                    .getattr("value")
                    .unwrap()
                    .extract::<usize>()
                    .unwrap(),
                raw_handle
            );
            assert!(
                !resource
                    .getattr("closed")
                    .unwrap()
                    .extract::<bool>()
                    .unwrap()
            );

            // Retry while still protected fails with OSError and retains handle.
            let retry_err = exc.call_method0("retry_cleanup").unwrap_err();
            assert!(retry_err.is_instance_of::<PyOSError>(py));
            assert!(
                !resource
                    .getattr("closed")
                    .unwrap()
                    .extract::<bool>()
                    .unwrap()
            );

            // Remove protection and retry -> succeeds deterministically!
            unsafe {
                SetHandleInformation(
                    HANDLE(raw_handle as *mut std::ffi::c_void),
                    HANDLE_FLAG_PROTECT_FROM_CLOSE.0,
                    windows::Win32::Foundation::HANDLE_FLAGS(0),
                )
            }
            .unwrap();
            exc.call_method0("retry_cleanup").unwrap();
            assert!(
                resource
                    .getattr("closed")
                    .unwrap()
                    .extract::<bool>()
                    .unwrap()
            );
            // Idempotent second retry succeeds.
            exc.call_method0("retry_cleanup").unwrap();
            let _ = std::marker::PhantomData::<DynWin32Function>;
        });
    }
}
