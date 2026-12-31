// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use dynwinrt::error_catalog::{
    ErrorClassification, ErrorLanguage, ErrorSurface, classify_code, classify_dynwinrt_error,
    classify_hresult, classify_win32_error, desktop_hint, extract_win32_error, format_hresult_hex,
    hresult_from_win32,
};
use pyo3::exceptions::asyncio::CancelledError as PyCancelledError;
use pyo3::exceptions::{PyBaseException, PyBufferError, PyIndexError, PyOSError, PyRuntimeError};
use pyo3::prelude::*;
use windows::core::HRESULT;

#[cfg(test)]
pub(crate) static UNRAISABLE_HOOK_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

const LANG: ErrorLanguage = ErrorLanguage::Python;

fn hresult_hint(code: HRESULT) -> Option<&'static str> {
    desktop_hint(code.0, LANG)
}

fn set_diagnostics(
    exc: &Bound<'_, PyBaseException>,
    surface: ErrorSurface,
    class: ErrorClassification,
) {
    // Diagnostic enrichment must never replace the original exception.
    let _ = exc.setattr("dynwinrt_code", class.code);
    let _ = exc.setattr("dynwinrt_surface", surface.as_str());
    let _ = exc.setattr("dynwinrt_remediation", class.remediation);
    let _ = exc.setattr("dynwinrt_retryable", class.retryable);
}

pub(crate) fn annotate(
    err: PyErr,
    surface: ErrorSurface,
    class: ErrorClassification,
    hresult: Option<i32>,
) -> PyErr {
    // Keep PyErr construction lazy on detached native threads and during teardown.
    if crate::runtime::python_gil_usable() {
        Python::attach(|py| {
            let value = err.value(py);
            set_diagnostics(value, surface, class);
            if let Some(hr) = hresult {
                let _ = value.setattr("dynwinrt_hresult", hr);
            }
        });
    }
    err
}

pub(crate) fn os_error(surface: ErrorSurface, message: impl Into<String>, hr: i32) -> PyErr {
    let err = PyOSError::new_err((0, message.into(), Option::<String>::None, hr));
    annotate(
        err,
        surface,
        classify_hresult(hr, LANG).for_surface(surface),
        Some(hr),
    )
}

#[pyfunction]
pub(crate) fn _dynwinrt_mark_cancelled(exc: &Bound<'_, PyBaseException>) {
    set_diagnostics(
        exc,
        ErrorSurface::WinRt,
        classify_code("ERR_WINRT_CANCELED", LANG),
    );
}

pub(crate) fn buffer_in_use(message: String) -> PyErr {
    annotate(
        PyBufferError::new_err(message),
        ErrorSurface::WinRt,
        classify_code("ERR_WINRT_MEMORY_BUFFER_IN_USE", LANG),
        None,
    )
}

type ErrorFields = (
    &'static str,
    &'static str,
    Option<i32>,
    Option<String>,
    Option<u32>,
    Option<String>,
    Option<&'static str>,
    bool,
);

#[pyfunction]
pub(crate) fn _inspect_error(exc: &Bound<'_, PyBaseException>) -> ErrorFields {
    let text = |key| exc.getattr(key).ok()?.extract::<String>().ok();
    let surface = match text("dynwinrt_surface").as_deref() {
        Some("winrt") => ErrorSurface::WinRt,
        Some("com") => ErrorSurface::Com,
        Some("win32") => ErrorSurface::Win32,
        _ if crate::win32_error::is_call_error(exc) => ErrorSurface::Win32,
        _ => ErrorSurface::Unknown,
    };
    let marked = !matches!(surface, ErrorSurface::Unknown);
    let native_hr = marked
        .then(|| exc.getattr("dynwinrt_hresult").ok()?.extract::<i32>().ok())
        .flatten();
    let winerror = if exc.is_instance_of::<PyOSError>() {
        exc.getattr("winerror")
            .ok()
            .and_then(|value| {
                value
                    .cast::<pyo3::types::PyInt>()
                    .ok()?
                    .extract::<i64>()
                    .ok()
            })
            .filter(|n| (i32::MIN as i64..=u32::MAX as i64).contains(n))
    } else {
        None
    };
    let (hr, win32, class) =
        if let Some(hr) = native_hr.or_else(|| winerror.filter(|&n| n < 0).map(|n| n as i32)) {
            (
                Some(hr),
                extract_win32_error(hr),
                classify_hresult(hr, LANG),
            )
        } else if let Some(code) = winerror {
            let code = code as u32;
            (
                Some(hresult_from_win32(code)),
                Some(code),
                classify_win32_error(code, LANG),
            )
        } else if crate::async_runtime::is_asyncio_cancelled_error(exc.py(), exc).unwrap_or(false) {
            (None, None, classify_code("ERR_WINRT_CANCELED", LANG))
        } else {
            (None, None, classify_code("ERR_UNKNOWN", LANG))
        };
    // The primary Windows error remains available even when cleanup takes priority.
    let class = match text("dynwinrt_code") {
        Some(code) if marked && (hr.is_none() || code == "ERR_WIN32_CLEANUP_FAILED") => {
            classify_code(&code, LANG)
        }
        _ => class,
    };
    let stage = if marked { text("stage") } else { None };
    (
        class.code,
        surface.as_str(),
        hr,
        hr.map(format_hresult_hex),
        win32,
        stage,
        class.for_surface(surface).remediation,
        class.retryable,
    )
}

const RELEASED_REASON: &str = "has been released (its projected_lifetime_scope() or managed COM \
     apartment exited, or release_projected() / DynWinRTValue.release() was called) and can no longer be used.";

/// A call on a value after `release()`, including release by its lifetime scope.
pub(crate) fn released_receiver_error() -> PyErr {
    PyRuntimeError::new_err(format!("This WinRT object {RELEASED_REASON}"))
}

pub(crate) fn released_native_container_error(name: &str) -> PyErr {
    PyRuntimeError::new_err(format!(
        "This {name} has been released (its projected_lifetime_scope() or managed COM apartment exited, or {name}.release() was called) and can no longer be used."
    ))
}

/// Where a value was handed to native code, with a 0-based index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InputSlot {
    Argument(usize),
    Element(usize),
    Key(usize),
    Value(usize),
    Field(usize),
    /// A value a Python callback returned to its native caller.
    Output(usize),
}

impl std::fmt::Display for InputSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (slot, index) = match *self {
            Self::Argument(index) => ("argument", index),
            Self::Element(index) => ("element", index),
            Self::Key(index) => ("key", index),
            Self::Value(index) => ("value", index),
            Self::Field(index) => ("field", index),
            Self::Output(index) => ("output", index),
        };
        write!(f, "{slot} {index}")
    }
}

/// A released value passed in `slot` of `operation`.
pub(crate) fn released_input_error(operation: &str, slot: InputSlot) -> PyErr {
    PyRuntimeError::new_err(format!(
        "This WinRT object ({slot} of {operation}) {RELEASED_REASON}"
    ))
}

/// A live value of `kind` used where `operation` needs a WinRT object.
pub(crate) fn non_object_receiver_error(operation: &str, kind: &str) -> PyErr {
    PyRuntimeError::new_err(format!("{operation} requires an Object value, got {kind}"))
}

pub(crate) fn map_windows_error(error: windows::core::Error) -> PyErr {
    windows_error(error, None, ErrorSurface::WinRt)
}

pub(crate) fn map_com_hresult(error: windows::core::Error) -> PyErr {
    windows_error(error, None, ErrorSurface::Com)
}

pub(crate) fn map_windows_error_with_context(error: windows::core::Error, context: &str) -> PyErr {
    windows_error(error, Some(context), ErrorSurface::WinRt)
}

fn windows_error(
    error: windows::core::Error,
    context: Option<&str>,
    surface: ErrorSurface,
) -> PyErr {
    let description = match context {
        Some(context) => format!("{context}: {}", error.message()),
        None => error.message(),
    };
    let hr = error.code().0;
    let hint = classify_hresult(hr, LANG)
        .for_surface(surface)
        .desktop_hint(hr);
    let message = append_hint(description, hint);
    // Match PyWinRT's OSError shape and preserve the signed HRESULT in winerror.
    os_error(surface, message, error.code().0)
}

pub(crate) fn with_hint(code: HRESULT, description: String) -> String {
    append_hint(description, hresult_hint(code))
}

fn append_hint(description: String, hint: Option<&str>) -> String {
    match hint {
        Some(hint) if !description.contains(hint) => match description.trim_end() {
            "" => hint.to_owned(),
            text => format!("{text} {hint}"),
        },
        _ => description,
    }
}

pub(crate) fn map_dynwinrt_error(error: dynwinrt::Error) -> PyErr {
    map_error(error, None, ErrorSurface::WinRt)
}

pub(crate) fn map_com_dynwinrt_error(error: dynwinrt::Error) -> PyErr {
    map_error(error, None, ErrorSurface::Com)
}

pub(crate) fn map_dynwinrt_error_with_context(error: dynwinrt::Error, context: &str) -> PyErr {
    map_error(error, Some(context), ErrorSurface::WinRt)
}

fn map_error(error: dynwinrt::Error, context: Option<&str>, surface: ErrorSurface) -> PyErr {
    let class = classify_dynwinrt_error(&error, LANG);
    let message = || match context {
        Some(context) => format!("{context}: {}", error.message()),
        None => error.message(),
    };
    let err = match error {
        dynwinrt::Error::WindowsError(error) => return windows_error(error, context, surface),
        dynwinrt::Error::Canceled => {
            PyCancelledError::new_err("WinRT async operation was canceled")
        }
        dynwinrt::Error::IndexOutOfBounds { index, len } if context.is_none() => {
            PyIndexError::new_err(format!("Index {index} out of bounds (len {len})"))
        }
        dynwinrt::Error::MemoryBufferInUse { .. } => PyBufferError::new_err(message()),
        _ => PyRuntimeError::new_err(message()),
    };
    annotate(err, surface, class, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{CO_E_NOTINITIALIZED, E_POINTER};

    fn os_error_fields(py: Python<'_>, error: PyErr) -> (i32, i32, String) {
        let value = error.value(py);
        assert!(value.is_instance_of::<PyOSError>());
        (
            value.getattr("winerror").unwrap().extract().unwrap(),
            value.getattr("errno").unwrap().extract().unwrap(),
            value.getattr("strerror").unwrap().extract().unwrap(),
        )
    }

    #[test]
    fn desktop_errors_preserve_signed_code_and_description_once() {
        Python::initialize();
        Python::attach(|py| {
            for (code, action) in [
                (0x800401F0u32, "RoApartment"),
                (0x80010106, "dedicated worker"),
                (0x8001010E, "owning UI/STA"),
                (0x80073D54, "sparse package"),
                (0x80040154, "add_component_dll_directory"),
            ] {
                let hr = HRESULT(code as i32);
                let error = windows::core::Error::from_hresult(hr);
                let (winerror, _, message) = os_error_fields(py, map_windows_error(error.clone()));
                assert_eq!(winerror, hr.0);
                assert!(message.starts_with(&error.message()));
                assert!(message.contains(action));
                let (_, _, repeated) =
                    os_error_fields(py, map_windows_error_with_context(error, &message));
                assert_eq!(repeated.matches(action).count(), 1);
            }
        });
    }

    #[test]
    fn hinted_hresults_keep_their_os_error_and_append_guidance() {
        Python::initialize();
        Python::attach(|py| {
            let hint = hresult_hint(CO_E_NOTINITIALIZED).expect("CO_E_NOTINITIALIZED hint");
            assert_eq!(with_hint(CO_E_NOTINITIALIZED, " \r\n".into()), hint);
            assert_eq!(
                with_hint(CO_E_NOTINITIALIZED, "original \r\n".into()),
                format!("original {hint}")
            );
            let not_initialized = windows::core::Error::from_hresult(CO_E_NOTINITIALIZED);
            let (winerror, errno, message) =
                os_error_fields(py, map_windows_error(not_initialized.clone()));
            assert_eq!(winerror, CO_E_NOTINITIALIZED.0);
            assert_eq!(errno, 22);
            assert!(message.ends_with(hint), "{message}");
            assert_ne!(message, hint, "the Windows description must remain");

            let (_, _, message) = os_error_fields(
                py,
                map_dynwinrt_error_with_context(
                    dynwinrt::Error::WindowsError(not_initialized),
                    "activation failed",
                ),
            );
            assert!(message.starts_with("activation failed: "), "{message}");
            assert!(message.ends_with(hint), "{message}");

            assert_eq!(hresult_hint(E_POINTER), None);
            let (winerror, _, message) = os_error_fields(
                py,
                map_dynwinrt_error(dynwinrt::Error::WindowsError(E_POINTER.into())),
            );
            assert_eq!(winerror, E_POINTER.0);
            assert!(!message.contains("RoApartment"), "{message}");
        });
    }

    #[test]
    fn co_e_notinitialized_reports_implicit_mta_and_sta_guidance() {
        Python::initialize();
        Python::attach(|py| {
            let error = map_windows_error(windows::core::Error::from_hresult(CO_E_NOTINITIALIZED));
            let (winerror, errno, message) = os_error_fields(py, error);
            assert_eq!(winerror, CO_E_NOTINITIALIZED.0);
            assert_eq!(errno, 22);
            assert!(message.contains("implicit MTA"), "{message}");
            assert!(
                message.contains("with dynwinrt.RoApartment():"),
                "{message}"
            );
            assert!(message.contains("RO_INIT_SINGLETHREADED"), "{message}");
        });
    }
}
