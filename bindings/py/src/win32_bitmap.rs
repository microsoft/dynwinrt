// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::{DynWin32Resource, finish_cleanup, parse_win32_handle_int};
use crate::com_automation::{NativeSend, drop_detached_if_attached};
use crate::win32_error::map_win32_error;
use dynwinrt::win32::{self, BitmapDc, SelectedBitmap};
use pyo3::{exceptions::PyRuntimeError, prelude::*, types::PyBytes};
use std::sync::Mutex;

#[pyclass(frozen, module = "dynwinrt.win32")]
pub(super) struct DynWin32SelectedBitmap {
    selection: Option<Mutex<SelectedBitmap>>,
}

impl Drop for DynWin32SelectedBitmap {
    fn drop(&mut self) {
        drop_detached_if_attached(NativeSend(self.selection.take()));
    }
}

impl DynWin32SelectedBitmap {
    fn inner(&self) -> &Mutex<SelectedBitmap> {
        self.selection
            .as_ref()
            .expect("selection retained until drop")
    }
}

#[pymethods]
impl DynWin32SelectedBitmap {
    #[getter]
    fn restored(&self) -> PyResult<bool> {
        self.inner()
            .try_lock()
            .map(|guard| guard.restored())
            .map_err(|_| PyRuntimeError::new_err("Bitmap restoration in progress"))
    }

    fn restore(&self, py: Python<'_>) -> PyResult<()> {
        py.detach(|| {
            self.inner()
                .try_lock()
                .ok()
                .map(|mut guard| guard.restore())
        })
        .ok_or_else(|| PyRuntimeError::new_err("Bitmap restoration in progress"))?
        .map_err(map_win32_error)
    }

    fn close(&self, py: Python<'_>) -> PyResult<()> {
        self.restore(py)
    }

    fn __enter__(slf: Py<Self>) -> PyResult<Py<Self>> {
        if slf.get().restored()? {
            return Err(PyRuntimeError::new_err("Bitmap selection already restored"));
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
        finish_cleanup(py, exc_value, self.restore(py))
    }
}

pub(super) fn select_bitmap(
    py: Python<'_>,
    dc: &DynWin32Resource,
    bitmap: &DynWin32Resource,
) -> PyResult<DynWin32SelectedBitmap> {
    let selection = py
        .detach(|| win32::select_bitmap(dc.inner(), bitmap.inner()))
        .map_err(map_win32_error)?;
    Ok(DynWin32SelectedBitmap {
        selection: Some(Mutex::new(selection)),
    })
}

#[pyclass(frozen, get_all, module = "dynwinrt.win32")]
pub(super) struct DynWin32BitmapBgra {
    width: u32,
    height: u32,
    stride: u32,
    pixels: Py<PyBytes>,
}

pub(super) fn read_bitmap_bgra(
    py: Python<'_>,
    dc: &Bound<'_, PyAny>,
    bitmap: &DynWin32Resource,
) -> PyResult<DynWin32BitmapBgra> {
    let dc = match dc.cast::<DynWin32Resource>() {
        Ok(resource) => BitmapDc::Managed(resource.get().inner()),
        Err(_) => BitmapDc::Borrowed(parse_win32_handle_int(dc, "dc")?),
    };
    let image = py
        .detach(move || win32::read_bitmap_bgra(dc, bitmap.inner()))
        .map_err(map_win32_error)?;
    Ok(DynWin32BitmapBgra {
        width: image.width,
        height: image.height,
        stride: image.stride,
        pixels: PyBytes::new(py, &image.pixels).unbind(),
    })
}
