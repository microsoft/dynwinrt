// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Strictly validated Python input parsing helpers for the Classic COM runtime.

use pyo3::exceptions::{PyBufferError, PyOverflowError, PyTypeError, PyValueError};
use pyo3::ffi;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyBool, PyBytes, PyString};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED as WIN_COINIT_APARTMENTTHREADED,
    COINIT_MULTITHREADED as WIN_COINIT_MULTITHREADED,
};
use windows::core::GUID;

use crate::interop::parse_handle as parse_interop_handle;
use crate::runtime::WinGUID;

pub(crate) const COINIT_MULTITHREADED: i32 = WIN_COINIT_MULTITHREADED.0;
pub(crate) const COINIT_APARTMENTTHREADED: i32 = WIN_COINIT_APARTMENTTHREADED.0;

pub(crate) const CLSCTX_INPROC_SERVER: u32 = dynwinrt::com::CLSCTX_INPROC_SERVER;
pub(crate) const CLSCTX_INPROC_HANDLER: u32 = dynwinrt::com::CLSCTX_INPROC_HANDLER;
pub(crate) const CLSCTX_LOCAL_SERVER: u32 = dynwinrt::com::CLSCTX_LOCAL_SERVER;
pub(crate) const CLSCTX_REMOTE_SERVER: u32 = dynwinrt::com::CLSCTX_REMOTE_SERVER;
pub(crate) const CLSCTX_ALL: u32 = dynwinrt::com::CLSCTX_ALL;

#[derive(Clone, Copy)]
pub(crate) struct ApartmentArg {
    pub(crate) kind: dynwinrt::com::ApartmentType,
    pub(crate) code: i32,
}

impl ApartmentArg {
    pub(crate) const MULTITHREADED: Self = Self {
        kind: dynwinrt::com::ApartmentType::MultiThreaded,
        code: COINIT_MULTITHREADED,
    };
}

impl<'a, 'py> FromPyObject<'a, 'py> for ApartmentArg {
    type Error = PyErr;

    fn extract(ob: Borrowed<'a, 'py, PyAny>) -> PyResult<Self> {
        let (kind, code) = parse_apartment_type(&ob)?;
        Ok(Self { kind, code })
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ClsCtxArg(pub(crate) u32);

impl ClsCtxArg {
    pub(crate) const INPROC_SERVER: Self = Self(CLSCTX_INPROC_SERVER);
}

impl<'a, 'py> FromPyObject<'a, 'py> for ClsCtxArg {
    type Error = PyErr;

    fn extract(ob: Borrowed<'a, 'py, PyAny>) -> PyResult<Self> {
        parse_clsctx(&ob).map(Self)
    }
}

static UUID_CLASS: PyOnceLock<Py<PyAny>> = PyOnceLock::new();

fn uuid_class<'py>(py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
    let cls = UUID_CLASS.get_or_try_init(py, || {
        Ok::<Py<PyAny>, PyErr>(py.import("uuid")?.getattr("UUID")?.unbind())
    })?;
    Ok(cls.bind(py).clone())
}

pub(crate) fn extract_index<'py>(
    value: &Bound<'py, PyAny>,
    name: &str,
) -> PyResult<Bound<'py, PyAny>> {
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

pub(crate) fn parse_bool_strict(value: &Bound<'_, PyAny>, name: &str) -> PyResult<bool> {
    if !value.is_instance_of::<PyBool>() {
        return Err(PyTypeError::new_err(format!(
            "{name} must be a bool, not {}",
            value.get_type().name()?
        )));
    }
    value.extract::<bool>()
}

pub(crate) fn parse_i8(value: &Bound<'_, PyAny>, name: &str) -> PyResult<i8> {
    extract_index(value, name)?.extract::<i8>().map_err(|_| {
        PyOverflowError::new_err(format!(
            "{name} must fit in signed 8-bit integer ({}..={})",
            i8::MIN,
            i8::MAX
        ))
    })
}

pub(crate) fn parse_u8(value: &Bound<'_, PyAny>, name: &str) -> PyResult<u8> {
    extract_index(value, name)?.extract::<u8>().map_err(|_| {
        PyOverflowError::new_err(format!(
            "{name} must fit in unsigned 8-bit integer (0..={})",
            u8::MAX
        ))
    })
}

pub(crate) fn parse_i16(value: &Bound<'_, PyAny>, name: &str) -> PyResult<i16> {
    extract_index(value, name)?.extract::<i16>().map_err(|_| {
        PyOverflowError::new_err(format!(
            "{name} must fit in signed 16-bit integer ({}..={})",
            i16::MIN,
            i16::MAX
        ))
    })
}

pub(crate) fn parse_u16(value: &Bound<'_, PyAny>, name: &str) -> PyResult<u16> {
    extract_index(value, name)?.extract::<u16>().map_err(|_| {
        PyOverflowError::new_err(format!(
            "{name} must fit in unsigned 16-bit integer (0..={})",
            u16::MAX
        ))
    })
}

pub(crate) fn parse_i32(value: &Bound<'_, PyAny>, name: &str) -> PyResult<i32> {
    extract_index(value, name)?.extract::<i32>().map_err(|_| {
        PyOverflowError::new_err(format!(
            "{name} must fit in signed 32-bit integer ({}..={})",
            i32::MIN,
            i32::MAX
        ))
    })
}

pub(crate) fn parse_u32(value: &Bound<'_, PyAny>, name: &str) -> PyResult<u32> {
    extract_index(value, name)?.extract::<u32>().map_err(|_| {
        PyOverflowError::new_err(format!(
            "{name} must fit in unsigned 32-bit integer (0..={})",
            u32::MAX
        ))
    })
}

pub(crate) fn parse_i64(value: &Bound<'_, PyAny>, name: &str) -> PyResult<i64> {
    extract_index(value, name)?.extract::<i64>().map_err(|_| {
        PyOverflowError::new_err(format!(
            "{name} must fit in signed 64-bit integer ({}..={})",
            i64::MIN,
            i64::MAX
        ))
    })
}

pub(crate) fn parse_u64(value: &Bound<'_, PyAny>, name: &str) -> PyResult<u64> {
    extract_index(value, name)?.extract::<u64>().map_err(|_| {
        PyOverflowError::new_err(format!(
            "{name} must fit in unsigned 64-bit integer (0..={})",
            u64::MAX
        ))
    })
}

pub(crate) fn parse_isize(value: &Bound<'_, PyAny>, name: &str) -> PyResult<isize> {
    extract_index(value, name)?.extract::<isize>().map_err(|_| {
        PyOverflowError::new_err(format!(
            "{name} must fit in signed pointer-sized integer ({}..={})",
            isize::MIN,
            isize::MAX
        ))
    })
}

pub(crate) fn parse_usize(value: &Bound<'_, PyAny>, name: &str) -> PyResult<usize> {
    extract_index(value, name)?.extract::<usize>().map_err(|_| {
        PyOverflowError::new_err(format!(
            "{name} must fit in unsigned pointer-sized integer (0..={})",
            usize::MAX
        ))
    })
}

pub(crate) fn parse_handle(value: &Bound<'_, PyAny>, name: &str) -> PyResult<usize> {
    parse_interop_handle(value, name)
}

pub(crate) fn parse_f64_strict(value: &Bound<'_, PyAny>, name: &str) -> PyResult<f64> {
    if value.is_instance_of::<PyBool>() {
        return Err(PyTypeError::new_err(format!(
            "{name} must be a float or int, not bool"
        )));
    }
    value.extract::<f64>().map_err(|err| {
        if err.is_instance_of::<PyOverflowError>(value.py()) {
            err
        } else {
            PyTypeError::new_err(format!(
                "{name} must be a real number (float or int), not {}",
                value
                    .get_type()
                    .name()
                    .map_or_else(|_| "unknown".to_string(), |n| n.to_string())
            ))
        }
    })
}

pub(crate) fn parse_f32_strict(value: &Bound<'_, PyAny>, name: &str) -> PyResult<f32> {
    let double = parse_f64_strict(value, name)?;
    let single = double as f32;
    if double.is_finite() && !single.is_finite() {
        return Err(PyOverflowError::new_err(format!(
            "{name} overflows 32-bit IEEE 754 float"
        )));
    }
    Ok(single)
}

pub(crate) fn parse_char16(value: &Bound<'_, PyAny>, name: &str) -> PyResult<u16> {
    let Ok(text) = value.cast::<PyString>() else {
        return Err(PyTypeError::new_err(format!(
            "{name} must be a single-character BMP str, not {}",
            value.get_type().name()?
        )));
    };
    let s = text.to_str()?;
    let mut units = s.encode_utf16();
    match (units.next(), units.next()) {
        (Some(unit), None) => Ok(unit),
        _ => Err(PyValueError::new_err(format!(
            "{name} must be exactly one UTF-16 code unit (single BMP character)"
        ))),
    }
}

pub(crate) fn parse_guid(value: &Bound<'_, PyAny>, name: &str) -> PyResult<GUID> {
    if let Ok(guid) = value.extract::<WinGUID>() {
        return Ok(guid.0);
    }
    if let Ok(text) = value.cast::<PyString>() {
        let s = text.to_str()?;
        return GUID::try_from(s)
            .map_err(|_| PyValueError::new_err(format!("Invalid {name} GUID string: {s:?}")));
    }
    let py = value.py();
    if value.is_instance(&uuid_class(py)?)? {
        let text = value.str()?;
        let s = text.to_str()?;
        return GUID::try_from(s)
            .map_err(|_| PyValueError::new_err(format!("Invalid {name} UUID: {s:?}")));
    }
    Err(PyTypeError::new_err(format!(
        "{name} must be a WinGUID, uuid.UUID, or GUID str, not {}",
        value.get_type().name()?
    )))
}

pub(crate) fn parse_apartment_type(
    value: &Bound<'_, PyAny>,
) -> PyResult<(dynwinrt::com::ApartmentType, i32)> {
    let index = extract_index(value, "apartment_type")?;
    let raw = index.extract::<i64>().map_err(|_| {
        PyValueError::new_err(format!(
            "apartment_type must be COINIT_MULTITHREADED ({COINIT_MULTITHREADED:#x}) \
             or COINIT_APARTMENTTHREADED ({COINIT_APARTMENTTHREADED:#x})"
        ))
    })?;
    match raw {
        v if v == i64::from(COINIT_MULTITHREADED) => Ok((
            dynwinrt::com::ApartmentType::MultiThreaded,
            COINIT_MULTITHREADED,
        )),
        v if v == i64::from(COINIT_APARTMENTTHREADED) => Ok((
            dynwinrt::com::ApartmentType::SingleThreaded,
            COINIT_APARTMENTTHREADED,
        )),
        other => Err(PyValueError::new_err(format!(
            "apartment_type must be COINIT_MULTITHREADED ({COINIT_MULTITHREADED:#x}) \
             or COINIT_APARTMENTTHREADED ({COINIT_APARTMENTTHREADED:#x}), got {other}"
        ))),
    }
}

pub(crate) fn parse_clsctx(value: &Bound<'_, PyAny>) -> PyResult<u32> {
    let flags = parse_u32(value, "clsctx")?;
    if flags == 0 {
        return Err(PyValueError::new_err("clsctx must be non-zero"));
    }
    Ok(flags)
}

pub(crate) fn encode_pwstr(text: &str) -> PyResult<Box<[u16]>> {
    if text.contains('\0') {
        return Err(PyValueError::new_err(
            "PWSTR string must not contain embedded NUL characters",
        ));
    }
    Ok(text
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>()
        .into_boxed_slice())
}

pub(crate) fn encode_pstr(text: &str) -> PyResult<Box<[u8]>> {
    if text.contains('\0') {
        return Err(PyValueError::new_err(
            "PSTR string must not contain embedded NUL characters",
        ));
    }
    if !text.is_ascii() {
        return Err(PyValueError::new_err(
            "PSTR string currently accepts ASCII text only; pass encoded bytes via from_bytes() for another code page",
        ));
    }
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(0);
    Ok(bytes.into_boxed_slice())
}

pub(crate) fn snapshot_bytes_like(data: &Bound<'_, PyAny>, name: &str) -> PyResult<Vec<u8>> {
    if let Ok(bytes) = data.cast::<PyBytes>() {
        return Ok(bytes.as_bytes().to_vec());
    }
    let py = data.py();
    match pyo3::buffer::PyBuffer::<u8>::get(data) {
        Ok(buf) => {
            if buf.dimensions() != 1 {
                return Err(PyTypeError::new_err(format!(
                    "{name}: expected bytes, bytearray, or a 1D 1-byte buffer such as memoryview"
                )));
            }
            // Snapshot while attached so mutable Python buffers are never read
            // or pointed to across py.detach().
            buf.to_vec(py)
        }
        Err(err)
            if err.is_instance_of::<PyTypeError>(py) || err.is_instance_of::<PyBufferError>(py) =>
        {
            Err(PyTypeError::new_err(format!(
                "{name}: expected bytes, bytearray, or a 1D 1-byte buffer such as memoryview"
            )))
        }
        Err(err) => Err(err),
    }
}
