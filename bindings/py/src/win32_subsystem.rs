// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Thin PyO3 adapter over `dynwinrt::win32::subsystem`.
//!
//! All blocking subsystem startup, lease-drain, and shutdown OS calls run
//! under `py.detach(...)` so Python threads and `asyncio` loops are never
//! stalled. Optional subsystem DLLs (`ws2_32.dll`, `gdiplus.dll`, `mfplat.dll`,
//! `mapi32.dll`) are loaded lazily by core `SystemModule` only on explicit
//! initialization—never via static PE imports.

use std::mem::ManuallyDrop;
use std::sync::Arc;

use dynwinrt::win32::subsystem::{SubsystemContext, SubsystemKind};
use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;

use crate::com_automation::{NativeSend, drop_detached_if_attached};
use crate::win32_error::{map_win32_error, map_win32_os_error};

/// RAII context owning one reference-counted activation of a Win32 subsystem
/// (Winsock, GDI+, Media Foundation, or MAPI utilities).
///
/// Supports deterministic cleanup via `with` context management or explicit
/// `close()`. If final OS shutdown fails, the context stays open for retry.
#[pyclass(frozen, module = "dynwinrt.win32")]
pub(crate) struct DynWin32SubsystemContext {
    inner: ManuallyDrop<Arc<SubsystemContext>>,
}

impl Drop for DynWin32SubsystemContext {
    fn drop(&mut self) {
        let inner = unsafe { ManuallyDrop::take(&mut self.inner) };
        drop_detached_if_attached(NativeSend(inner));
    }
}

impl DynWin32SubsystemContext {
    pub(crate) fn clone_inner(&self) -> Arc<SubsystemContext> {
        Arc::clone(&*self.inner)
    }

    pub(crate) fn initialize_kind(py: Python<'_>, kind: SubsystemKind) -> PyResult<Self> {
        let context = py
            .detach(move || SubsystemContext::initialize(kind))
            .map_err(map_win32_os_error)?;
        Ok(Self {
            inner: ManuallyDrop::new(Arc::new(context)),
        })
    }

    pub(crate) fn require_kind(&self, subsystem: &str) -> PyResult<()> {
        self.inner
            .require_by_name(subsystem)
            .map_err(map_win32_error)
    }

    fn close_detached(&self, py: Python<'_>) -> PyResult<()> {
        let inner = self.clone_inner();
        py.detach(move || inner.close()).map_err(map_win32_os_error)
    }
}

#[pymethods]
impl DynWin32SubsystemContext {
    #[getter]
    fn subsystem(&self) -> &'static str {
        self.inner.subsystem()
    }

    #[getter]
    fn closed(&self) -> bool {
        self.inner.closed()
    }

    fn close(&self, py: Python<'_>) -> PyResult<()> {
        self.close_detached(py)
    }

    fn __enter__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<Self>> {
        if slf.borrow(py).inner.closed() {
            return Err(PyRuntimeError::new_err(format!(
                "{} subsystem context is closed",
                slf.borrow(py).inner.subsystem()
            )));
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
        match self.close_detached(py) {
            Ok(()) => Ok(false),
            Err(cleanup_error) if !exc_value.is_none() => {
                if let Ok(module) = py.import("dynwinrt.dynwinrt")
                    && let Ok(append) = module.getattr("_dynwinrt_append_exception_cause")
                {
                    let _ = append.call1((exc_value, cleanup_error.value(py)));
                }
                Ok(false)
            }
            Err(cleanup_error) => Err(cleanup_error),
        }
    }

    fn __repr__(&self) -> String {
        format!(
            "DynWin32SubsystemContext(subsystem={:?}, closed={})",
            self.inner.subsystem(),
            self.inner.closed(),
        )
    }
}

#[pyfunction]
pub(crate) fn init_winsock(py: Python<'_>) -> PyResult<DynWin32SubsystemContext> {
    DynWin32SubsystemContext::initialize_kind(py, SubsystemKind::Winsock)
}

#[pyfunction]
pub(crate) fn init_gdi_plus(py: Python<'_>) -> PyResult<DynWin32SubsystemContext> {
    DynWin32SubsystemContext::initialize_kind(py, SubsystemKind::GdiPlus)
}

#[pyfunction]
pub(crate) fn init_media_foundation(py: Python<'_>) -> PyResult<DynWin32SubsystemContext> {
    DynWin32SubsystemContext::initialize_kind(py, SubsystemKind::MediaFoundation)
}

#[pyfunction]
pub(crate) fn require_subsystem(
    context: &DynWin32SubsystemContext,
    subsystem: &str,
) -> PyResult<()> {
    context.require_kind(subsystem)
}
