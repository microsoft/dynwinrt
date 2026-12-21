// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Python bindings for desktop & WinUI interop (`IInitializeWithWindow` and
//! `Microsoft.UI.Interop` handle ↔ ID conversions).

use pyo3::exceptions::{PyOverflowError, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::PyBool;
use pyo3::{ffi, intern};
use windows::Win32::Foundation::E_POINTER;

use crate::errors::{map_dynwinrt_error, map_windows_error};
use crate::runtime::{
    DetachedValue, DynWinRTValue, WinGUID, detach_native, pin_com_receiver, tracked_detached_value,
};

fn extract_index<'py>(value: &Bound<'py, PyAny>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    if value.is_instance_of::<PyBool>() {
        return Err(PyTypeError::new_err(format!(
            "{name} must be an integer, not bool"
        )));
    }
    let py = value.py();
    if unsafe { ffi::PyIndex_Check(value.as_ptr()) } == 0 {
        return Err(PyTypeError::new_err(format!(
            "{name} must be an integer (SupportsIndex), not {}",
            value.get_type().name()?
        )));
    }
    let ptr = unsafe { ffi::PyNumber_Index(value.as_ptr()) };
    unsafe { Bound::from_owned_ptr_or_err(py, ptr) }
}

pub(crate) fn parse_handle(value: &Bound<'_, PyAny>, name: &str) -> PyResult<usize> {
    let index = extract_index(value, name)?;
    index.extract::<usize>().map_err(|_| {
        PyOverflowError::new_err(format!(
            "{name} must be an unsigned pointer-sized integer between 0 and {}",
            usize::MAX
        ))
    })
}

fn parse_u64_index(value: &Bound<'_, PyAny>, name: &str) -> PyResult<u64> {
    let index = extract_index(value, name)?;
    index.extract::<u64>().map_err(|_| {
        PyOverflowError::new_err(format!(
            "{name} must be an unsigned 64-bit integer between 0 and {}",
            u64::MAX
        ))
    })
}

fn parse_id_u64(value: &Bound<'_, PyAny>, name: &str) -> PyResult<u64> {
    if value.is_instance_of::<PyBool>() {
        return Err(PyTypeError::new_err(format!(
            "{name} must be an integer or an ID object with an integer .value attribute, not bool"
        )));
    }
    if unsafe { ffi::PyIndex_Check(value.as_ptr()) } != 0 {
        return parse_u64_index(value, name);
    }
    if let Some(inner) = value.getattr_opt(intern!(value.py(), "value"))? {
        return parse_u64_index(&inner, &format!("{name}.value"));
    }
    Err(PyTypeError::new_err(format!(
        "{name} must be an integer or an ID object with an integer .value attribute, not {}",
        value.get_type().name()?
    )))
}

fn extract_winrt_object<'py>(
    obj: &Bound<'py, PyAny>,
    operation: &str,
) -> PyResult<Bound<'py, DynWinRTValue>> {
    if let Ok(raw) = obj.cast::<DynWinRTValue>() {
        return Ok(raw.clone());
    }
    if let Some(inner) = obj.getattr_opt(intern!(obj.py(), "_obj"))? {
        return inner.cast_into::<DynWinRTValue>().map_err(|_| {
            PyTypeError::new_err(format!(
                "{operation} wrapper '_obj' attribute must be a DynWinRTValue"
            ))
        });
    }
    Err(PyTypeError::new_err(format!(
        "{operation} requires a DynWinRTValue or projected WinRT object, not {}",
        obj.get_type().name()?
    )))
}

/// Return an independently releasable copy of a raw or projected WinRT value.
#[pyfunction]
pub fn unwrap_native_value(value: &Bound<'_, PyAny>) -> PyResult<Py<DynWinRTValue>> {
    extract_winrt_object(value, "unwrap_native_value()")?
        .get()
        .clone_owned(value.py())
}

/// Return the borrowed HWND of a WinUI Window.
#[pyfunction]
pub fn get_window_native_handle(window: &Bound<'_, PyAny>) -> PyResult<usize> {
    let raw = extract_winrt_object(window, "get_window_native_handle()")?;
    let value = raw.get().snapshot_live_arc()?;
    detach_native(window.py(), &*value, dynwinrt::get_window_native_handle)
        .map_err(map_windows_error)
}

fn window_result(
    py: Python<'_>,
    call: impl FnOnce() -> dynwinrt::Result<dynwinrt::WinRTValue> + Send,
) -> PyResult<Py<DynWinRTValue>> {
    let value = detach_native(py, (), move |_| call().and_then(DetachedValue::resolve))
        .map_err(map_dynwinrt_error)?;
    tracked_detached_value(py, value)
}

#[pyfunction]
pub fn get_for_window(
    py: Python<'_>,
    class_name: String,
    interop_iid: &WinGUID,
    hwnd: &Bound<'_, PyAny>,
    target_iid: &WinGUID,
    vtable_slot: &Bound<'_, PyAny>,
) -> PyResult<Py<DynWinRTValue>> {
    let hwnd = parse_handle(hwnd, "hwnd")?;
    let slot = parse_handle(vtable_slot, "vtable_slot")?;
    let (interop, target) = (interop_iid.0, target_iid.0);
    window_result(py, move || {
        dynwinrt::get_for_window(&class_name, interop, hwnd, target, slot)
    })
}

#[pyfunction]
pub fn create_graphics_capture_item_for_window(
    py: Python<'_>,
    hwnd: &Bound<'_, PyAny>,
) -> PyResult<Py<DynWinRTValue>> {
    let hwnd = parse_handle(hwnd, "hwnd")?;
    window_result(py, move || {
        dynwinrt::create_graphics_capture_item_for_window(hwnd)
    })
}

#[pyfunction]
pub fn create_graphics_capture_item_for_monitor(
    py: Python<'_>,
    hmonitor: &Bound<'_, PyAny>,
) -> PyResult<Py<DynWinRTValue>> {
    let hmonitor = parse_handle(hmonitor, "hmonitor")?;
    window_result(py, move || {
        dynwinrt::create_graphics_capture_item_for_monitor(hmonitor)
    })
}

#[pyfunction]
pub fn get_data_transfer_manager_for_window(
    py: Python<'_>,
    hwnd: &Bound<'_, PyAny>,
) -> PyResult<Py<DynWinRTValue>> {
    let hwnd = parse_handle(hwnd, "hwnd")?;
    window_result(py, move || {
        dynwinrt::get_data_transfer_manager_for_window(hwnd)
    })
}

#[pyfunction]
pub fn show_share_ui_for_window(py: Python<'_>, hwnd: &Bound<'_, PyAny>) -> PyResult<()> {
    let hwnd = parse_handle(hwnd, "hwnd")?;
    detach_native(py, hwnd, dynwinrt::show_share_ui_for_window).map_err(map_dynwinrt_error)
}

#[pyfunction]
pub fn get_system_media_transport_controls_for_window(
    py: Python<'_>,
    hwnd: &Bound<'_, PyAny>,
) -> PyResult<Py<DynWinRTValue>> {
    let hwnd = parse_handle(hwnd, "hwnd")?;
    window_result(py, move || {
        dynwinrt::get_system_media_transport_controls_for_window(hwnd)
    })
}

/// Bind a WinRT desktop UI object (such as `FileOpenPicker`, `FolderPicker`, or
/// `MessageDialog`) to an owner `HWND` via `IInitializeWithWindow::Initialize`.
#[pyfunction]
#[pyo3(signature = (obj, hwnd))]
pub fn initialize_with_window(
    py: Python<'_>,
    obj: &Bound<'_, PyAny>,
    hwnd: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let raw = extract_winrt_object(obj, "initialize_with_window()")?;
    let hwnd = parse_handle(hwnd, "hwnd")?;
    let receiver = pin_com_receiver(&raw, "initialize_with_window()")?;
    detach_native(py, receiver, move |receiver| {
        receiver
            .with_iunknown(|unk| dynwinrt::initialize_with_window(unk, hwnd))
            .unwrap_or_else(|| Err(windows::core::Error::from_hresult(E_POINTER)))
    })
    .map_err(map_windows_error)
}

/// Convert a Win32 `HWND` to a `Microsoft.UI.WindowId` value via
/// `Microsoft.Internal.FrameworkUdk.dll!Windowing_GetWindowIdFromWindow`.
#[pyfunction]
#[pyo3(signature = (hwnd))]
pub fn get_window_id_from_window(py: Python<'_>, hwnd: &Bound<'_, PyAny>) -> PyResult<u64> {
    let hwnd = parse_handle(hwnd, "hwnd")?;
    py.detach(move || dynwinrt::get_window_id_from_window(hwnd))
        .map_err(map_windows_error)
}

/// Convert a `Microsoft.UI.WindowId` (or raw `int` value) to a Win32 `HWND` via
/// `Microsoft.Internal.FrameworkUdk.dll!Windowing_GetWindowFromWindowId`.
#[pyfunction]
#[pyo3(signature = (window_id))]
pub fn get_window_from_window_id(py: Python<'_>, window_id: &Bound<'_, PyAny>) -> PyResult<usize> {
    let id = parse_id_u64(window_id, "window_id")?;
    py.detach(move || dynwinrt::get_window_from_window_id(id))
        .map_err(map_windows_error)
}

/// Convert a Win32 `HMONITOR` to a `Microsoft.UI.DisplayId` value via
/// `Microsoft.Internal.FrameworkUdk.dll!Windowing_GetDisplayIdFromMonitor`.
#[pyfunction]
#[pyo3(signature = (hmonitor))]
pub fn get_display_id_from_monitor(py: Python<'_>, hmonitor: &Bound<'_, PyAny>) -> PyResult<u64> {
    let hmonitor = parse_handle(hmonitor, "hmonitor")?;
    py.detach(move || dynwinrt::get_display_id_from_monitor(hmonitor))
        .map_err(map_windows_error)
}

/// Convert a `Microsoft.UI.DisplayId` (or raw `int` value) to a Win32 `HMONITOR` via
/// `Microsoft.Internal.FrameworkUdk.dll!Windowing_GetMonitorFromDisplayId`.
#[pyfunction]
#[pyo3(signature = (display_id))]
pub fn get_monitor_from_display_id(
    py: Python<'_>,
    display_id: &Bound<'_, PyAny>,
) -> PyResult<usize> {
    let id = parse_id_u64(display_id, "display_id")?;
    py.detach(move || dynwinrt::get_monitor_from_display_id(id))
        .map_err(map_windows_error)
}

/// Convert a Win32 `HICON` to a `Microsoft.UI.IconId` value via
/// `Microsoft.Internal.FrameworkUdk.dll!Windowing_GetIconIdFromIcon`.
#[pyfunction]
#[pyo3(signature = (hicon))]
pub fn get_icon_id_from_icon(py: Python<'_>, hicon: &Bound<'_, PyAny>) -> PyResult<u64> {
    let hicon = parse_handle(hicon, "hicon")?;
    py.detach(move || dynwinrt::get_icon_id_from_icon(hicon))
        .map_err(map_windows_error)
}

/// Convert a `Microsoft.UI.IconId` (or raw `int` value) to a Win32 `HICON` via
/// `Microsoft.Internal.FrameworkUdk.dll!Windowing_GetIconFromIconId`.
#[pyfunction]
#[pyo3(signature = (icon_id))]
pub fn get_icon_from_icon_id(py: Python<'_>, icon_id: &Bound<'_, PyAny>) -> PyResult<usize> {
    let id = parse_id_u64(icon_id, "icon_id")?;
    py.detach(move || dynwinrt::get_icon_from_icon_id(id))
        .map_err(map_windows_error)
}
