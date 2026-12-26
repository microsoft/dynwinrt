// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Safe Classic COM POD native struct, contiguous struct array (with PEP 3118
//! buffer export), and C-POD union storage for `dynwinrt.com`.

use std::collections::HashMap;
use std::ffi::{CString, c_int, c_void};
use std::fmt::Write as _;
use std::mem::size_of;
use std::sync::{
    Arc, Mutex, MutexGuard, OnceLock,
    atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering},
};

use pyo3::exceptions::{
    PyBufferError, PyIndexError, PyKeyError, PyOverflowError, PyRuntimeError, PyTypeError,
    PyValueError,
};
use pyo3::ffi;
use pyo3::prelude::*;
use pyo3::types::{
    PyBool, PyBytes, PyDict, PyFloat, PyInt, PyList, PyMapping, PySequence, PyString, PyTuple,
};
use windows::core::GUID;

use crate::com_input::{
    extract_index, parse_f32_strict, parse_f64_strict, parse_guid, parse_i8, parse_i16, parse_i32,
    parse_i64, parse_isize, parse_u8, parse_u16, parse_u32, parse_u64, parse_usize,
    snapshot_bytes_like,
};
use crate::com_value::AlignedBlock;
use crate::errors::map_com_dynwinrt_error as map_dynwinrt_error;
use crate::runtime::WinGUID;

const MAX_NATIVE_AGGREGATE_DEPTH: usize = 64;
const MAX_CACHED_POD_LAYOUTS: usize = 4096;
const GUID_PEP3118_FORMAT: &str = "T{<I:data1:<H:data2:<H:data3:(8)<B:data4:}";

// ======================================================================
// 16-byte-aligned Rust-owned backing buffer
// ======================================================================

pub(crate) struct AlignedBytes {
    blocks: Box<[AlignedBlock]>,
    byte_len: usize,
}

impl AlignedBytes {
    pub(crate) fn zeroed(byte_len: usize) -> PyResult<Self> {
        if byte_len > i32::MAX as usize {
            return Err(PyOverflowError::new_err(
                "native aggregate byte size exceeds maximum supported buffer size",
            ));
        }
        let block_len = byte_len.div_ceil(size_of::<AlignedBlock>()).max(1);
        let mut blocks = Vec::new();
        blocks
            .try_reserve_exact(block_len)
            .map_err(|_| PyRuntimeError::new_err("native aggregate buffer allocation failed"))?;
        blocks.resize(block_len, AlignedBlock::zeroed());
        Ok(Self {
            blocks: blocks.into_boxed_slice(),
            byte_len,
        })
    }

    pub(crate) fn from_slice(src: &[u8]) -> PyResult<Self> {
        let mut aligned = Self::zeroed(src.len())?;
        if !src.is_empty() {
            aligned.as_mut_slice().copy_from_slice(src);
        }
        Ok(aligned)
    }

    pub(crate) fn as_ptr(&self) -> *const u8 {
        self.blocks.as_ptr().cast::<u8>()
    }

    pub(crate) fn as_mut_ptr(&mut self) -> *mut u8 {
        self.blocks.as_mut_ptr().cast::<u8>()
    }

    pub(crate) fn as_slice(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.as_ptr(), self.byte_len) }
    }

    pub(crate) fn as_mut_slice(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.as_mut_ptr(), self.byte_len) }
    }

    pub(crate) fn byte_len(&self) -> usize {
        self.byte_len
    }
}

// ======================================================================
// Descriptor parsing (canonical JSON str or Python Mapping)
// ======================================================================

fn py_any_to_json(value: &Bound<'_, PyAny>, depth: usize) -> PyResult<serde_json::Value> {
    if depth > MAX_NATIVE_AGGREGATE_DEPTH * 4 {
        return Err(PyValueError::new_err(
            "Native aggregate descriptor exceeds maximum nesting depth",
        ));
    }
    if value.is_none() {
        return Ok(serde_json::Value::Null);
    }
    if let Ok(b) = value.cast::<PyBool>() {
        return Ok(serde_json::Value::Bool(b.is_true()));
    }
    if let Ok(i) = value.cast::<PyInt>() {
        if let Ok(u) = i.extract::<u64>() {
            return Ok(serde_json::Value::Number(u.into()));
        }
        if let Ok(s) = i.extract::<i64>() {
            return Ok(serde_json::Value::Number(s.into()));
        }
        return Err(PyOverflowError::new_err(
            "Integer in native aggregate descriptor overflows 64 bits",
        ));
    }
    if let Ok(f) = value.cast::<PyFloat>() {
        let num = f.value();
        let Some(n) = serde_json::Number::from_f64(num) else {
            return Err(PyValueError::new_err(
                "Non-finite float in native aggregate descriptor",
            ));
        };
        return Ok(serde_json::Value::Number(n));
    }
    if let Ok(s) = value.cast::<PyString>() {
        return Ok(serde_json::Value::String(s.to_str()?.to_owned()));
    }
    if let Ok(dict) = value.cast::<PyDict>() {
        let mut map = serde_json::Map::with_capacity(dict.len());
        for (k, v) in dict.iter() {
            let key = k
                .cast::<PyString>()
                .map_err(|_| {
                    PyTypeError::new_err("Native aggregate descriptor mapping keys must be str")
                })?
                .to_str()?
                .to_owned();
            map.insert(key, py_any_to_json(&v, depth + 1)?);
        }
        return Ok(serde_json::Value::Object(map));
    }
    if let Ok(mapping) = value.cast::<PyMapping>() {
        let items = mapping.items()?;
        let mut map = serde_json::Map::with_capacity(items.len());
        for pair in items.iter() {
            let tuple = pair.cast::<PyTuple>()?;
            let k = tuple.get_item(0)?;
            let v = tuple.get_item(1)?;
            let key = k
                .cast::<PyString>()
                .map_err(|_| {
                    PyTypeError::new_err("Native aggregate descriptor mapping keys must be str")
                })?
                .to_str()?
                .to_owned();
            map.insert(key, py_any_to_json(&v, depth + 1)?);
        }
        return Ok(serde_json::Value::Object(map));
    }
    if let Ok(seq) = value.cast::<PySequence>() {
        let len = seq.len()?;
        let mut items = Vec::with_capacity(len);
        for index in 0..len {
            items.push(py_any_to_json(&seq.get_item(index)?, depth + 1)?);
        }
        return Ok(serde_json::Value::Array(items));
    }
    Err(PyTypeError::new_err(format!(
        "Unsupported value type {} inside native aggregate descriptor",
        value.get_type().name()?
    )))
}

fn map_raw_error(error: dynwinrt::com::raw::RawError) -> PyErr {
    use dynwinrt::com::raw::RawErrorKind;
    match error.kind() {
        RawErrorKind::Overflow => PyOverflowError::new_err(error.into_message()),
        RawErrorKind::InvalidArgument | RawErrorKind::OutOfBounds => {
            PyValueError::new_err(error.into_message())
        }
        RawErrorKind::Released
        | RawErrorKind::WrongThread
        | RawErrorKind::Poisoned
        | RawErrorKind::AllocationFailed
        | RawErrorKind::InvalidState => PyRuntimeError::new_err(error.into_message()),
    }
}

fn descriptor_to_json(descriptor: &Bound<'_, PyAny>) -> PyResult<(String, serde_json::Value)> {
    if let Ok(text) = descriptor.cast::<PyString>() {
        let raw = text.to_str()?;
        dynwinrt::com::raw::validate_descriptor_size(raw).map_err(map_raw_error)?;
        let root: serde_json::Value = serde_json::from_str(raw).map_err(|err| {
            PyValueError::new_err(format!("Invalid native descriptor JSON: {err}"))
        })?;
        return Ok((raw.to_owned(), root));
    }
    if descriptor.cast::<PyMapping>().is_ok() {
        let root = py_any_to_json(descriptor, 0)?;
        let serialized = serde_json::to_string(&root).map_err(|err| {
            PyValueError::new_err(format!("Failed to serialize native descriptor: {err}"))
        })?;
        dynwinrt::com::raw::validate_descriptor_size(&serialized).map_err(map_raw_error)?;
        return Ok((serialized, root));
    }
    Err(PyTypeError::new_err(format!(
        "Native aggregate descriptor must be a JSON str or Mapping, not {}",
        descriptor.get_type().name()?
    )))
}

fn current_architecture_key() -> PyResult<&'static str> {
    dynwinrt::com::raw::host_architecture()
        .map_err(|err| PyRuntimeError::new_err(err.into_message()))
}

fn cached_native_struct_layout(raw: &str) -> PyResult<Arc<dynwinrt::com::NativeStructLayout>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Arc<dynwinrt::com::NativeStructLayout>>>> =
        OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(layout) = guard.get(raw) {
            return Ok(Arc::clone(layout));
        }
    }
    dynwinrt::com::raw::validate_descriptor_size(raw).map_err(map_raw_error)?;
    let root: serde_json::Value = serde_json::from_str(raw)
        .map_err(|err| PyValueError::new_err(format!("Invalid native descriptor JSON: {err}")))?;
    let layout = dynwinrt::com::raw::parse_native_struct_value(&root).map_err(map_raw_error)?;
    if let Ok(mut guard) = cache.lock() {
        if let Some(existing) = guard.get(raw) {
            return Ok(Arc::clone(existing));
        }
        if guard.len() < MAX_CACHED_POD_LAYOUTS {
            guard.insert(raw.to_owned(), Arc::clone(&layout));
        }
    }
    Ok(layout)
}

fn cached_native_union_layout(raw: &str) -> PyResult<Arc<dynwinrt::com::NativeUnionLayout>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Arc<dynwinrt::com::NativeUnionLayout>>>> =
        OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(layout) = guard.get(raw) {
            return Ok(Arc::clone(layout));
        }
    }
    dynwinrt::com::raw::validate_descriptor_size(raw).map_err(map_raw_error)?;
    let root: serde_json::Value = serde_json::from_str(raw)
        .map_err(|err| PyValueError::new_err(format!("Invalid native descriptor JSON: {err}")))?;
    let layout = dynwinrt::com::raw::parse_native_union_value(&root).map_err(map_raw_error)?;
    if let Ok(mut guard) = cache.lock() {
        if guard.len() < MAX_CACHED_POD_LAYOUTS {
            guard.insert(raw.to_owned(), Arc::clone(&layout));
        }
    }
    Ok(layout)
}

fn resolve_native_struct_layout(
    descriptor: &Bound<'_, PyAny>,
) -> PyResult<Arc<dynwinrt::com::NativeStructLayout>> {
    if let Ok(text) = descriptor.cast::<PyString>() {
        return cached_native_struct_layout(text.to_str()?);
    }
    let (_, root) = descriptor_to_json(descriptor)?;
    dynwinrt::com::raw::parse_native_struct_value(&root).map_err(map_raw_error)
}

fn resolve_native_union_layout(
    descriptor: &Bound<'_, PyAny>,
) -> PyResult<Arc<dynwinrt::com::NativeUnionLayout>> {
    if let Ok(text) = descriptor.cast::<PyString>() {
        return cached_native_union_layout(text.to_str()?);
    }
    let (_, root) = descriptor_to_json(descriptor)?;
    dynwinrt::com::raw::parse_native_union_value(&root).map_err(map_raw_error)
}

pub(crate) fn parse_native_struct_descriptor(
    descriptor: &Bound<'_, PyAny>,
) -> PyResult<(String, Arc<dynwinrt::com::NativeStructLayout>)> {
    if let Ok(text) = descriptor.cast::<PyString>() {
        let raw = text.to_str()?;
        let layout = cached_native_struct_layout(raw)?;
        return Ok((raw.to_owned(), layout));
    }
    let (canonical, _) = descriptor_to_json(descriptor)?;
    let layout = cached_native_struct_layout(&canonical)?;
    Ok((canonical, layout))
}

pub(crate) fn parse_native_union_descriptor(
    descriptor: &Bound<'_, PyAny>,
) -> PyResult<(String, Arc<dynwinrt::com::NativeUnionLayout>)> {
    if let Ok(text) = descriptor.cast::<PyString>() {
        let raw = text.to_str()?;
        let layout = cached_native_union_layout(raw)?;
        return Ok((raw.to_owned(), layout));
    }
    let (canonical, root) = descriptor_to_json(descriptor)?;
    let layout = dynwinrt::com::raw::parse_native_union_value(&root).map_err(map_raw_error)?;
    Ok((canonical, layout))
}

fn validate_size_fields_for_write(
    layout: &dynwinrt::com::NativeStructLayout,
    field_offset: usize,
    staged: &[u8],
    current_struct_slice: &[u8],
) -> PyResult<()> {
    if layout.size_field_offsets().is_empty() {
        return Ok(());
    }
    let expected = layout.size() as u32;
    let write_end = field_offset + staged.len();
    for &size_offset in layout.size_field_offsets() {
        let size_end = size_offset + 4;
        if write_end <= size_offset || field_offset >= size_end {
            continue;
        }
        let mut bytes = [0u8; 4];
        bytes.copy_from_slice(&current_struct_slice[size_offset..size_end]);
        let overlap_start = field_offset.max(size_offset);
        let overlap_end = write_end.min(size_end);
        bytes[overlap_start - size_offset..overlap_end - size_offset]
            .copy_from_slice(&staged[overlap_start - field_offset..overlap_end - field_offset]);
        let actual = u32::from_ne_bytes(bytes);
        if actual != expected {
            return Err(PyValueError::new_err(format!(
                "Cannot modify read-only sizeOfLayout field in `{}` to {actual} (must remain {expected})",
                layout.name()
            )));
        }
    }
    Ok(())
}

/// Build a canonical JSON descriptor string from a core `NativeStructLayout`
/// (used when surfacing struct outputs returned from native COM calls).
pub(crate) fn serialize_struct_layout_descriptor(
    layout: &dynwinrt::com::NativeStructLayout,
) -> String {
    let arch = current_architecture_key().unwrap_or("x64");
    let variant = struct_layout_to_json(layout);
    let mut root = serde_json::Map::new();
    root.insert(
        "name".to_owned(),
        serde_json::Value::String(layout.name().to_owned()),
    );
    if !layout.size_field_offsets().is_empty() {
        let inits: Vec<serde_json::Value> = layout
            .size_field_offsets()
            .iter()
            .filter_map(|offset| {
                layout
                    .fields()
                    .iter()
                    .find(|field| field.offset() == *offset)
                    .map(|field| {
                        serde_json::json!({
                            "kind": "sizeOfLayout",
                            "field": field.name(),
                        })
                    })
            })
            .collect();
        if !inits.is_empty() {
            root.insert("initializers".to_owned(), serde_json::Value::Array(inits));
        }
    }
    root.insert(arch.to_owned(), variant);
    serde_json::Value::Object(root).to_string()
}

fn struct_layout_to_json(layout: &dynwinrt::com::NativeStructLayout) -> serde_json::Value {
    let fields: Vec<serde_json::Value> = layout
        .fields()
        .iter()
        .map(|field| {
            serde_json::json!({
                "name": field.name(),
                "offset": field.offset(),
                "count": field.count(),
                "type": struct_field_type_to_json(field.field_type()),
            })
        })
        .collect();
    serde_json::json!({
        "size": layout.size(),
        "alignment": layout.alignment(),
        "fields": fields,
    })
}

fn scalar_kind_name(scalar: dynwinrt::com::NativeStructScalar) -> &'static str {
    use dynwinrt::com::NativeStructScalar;
    match scalar {
        NativeStructScalar::I8 => "i8",
        NativeStructScalar::U8 => "u8",
        NativeStructScalar::I16 => "i16",
        NativeStructScalar::U16 => "u16",
        NativeStructScalar::I32 => "i32",
        NativeStructScalar::U32 => "u32",
        NativeStructScalar::I64 => "i64",
        NativeStructScalar::U64 => "u64",
        NativeStructScalar::F32 => "f32",
        NativeStructScalar::F64 => "f64",
        NativeStructScalar::ISize => "isize",
        NativeStructScalar::USize => "usize",
    }
}

fn struct_field_type_to_json(typ: &dynwinrt::com::NativeStructFieldType) -> serde_json::Value {
    use dynwinrt::com::NativeStructFieldType;
    match typ {
        NativeStructFieldType::Scalar(s) => serde_json::json!({"kind": scalar_kind_name(*s)}),
        NativeStructFieldType::Guid => serde_json::json!({"kind": "guid"}),
        NativeStructFieldType::Pointer => serde_json::json!({"kind": "pointer"}),
        NativeStructFieldType::Struct(nested) => serde_json::json!({
            "kind": "struct",
            "name": nested.name(),
            "layout": struct_layout_to_json(nested),
        }),
        NativeStructFieldType::Union(nested) => serde_json::json!({
            "kind": "union",
            "name": nested.name(),
            "layout": union_layout_to_json(nested),
        }),
    }
}

fn union_field_type_to_json(typ: &dynwinrt::com::NativeUnionFieldType) -> serde_json::Value {
    use dynwinrt::com::NativeUnionFieldType;
    match typ {
        NativeUnionFieldType::Scalar(s) => serde_json::json!({"kind": scalar_kind_name(*s)}),
        NativeUnionFieldType::Guid => serde_json::json!({"kind": "guid"}),
        NativeUnionFieldType::Pointer => serde_json::json!({"kind": "pointer"}),
        NativeUnionFieldType::Struct(nested) => serde_json::json!({
            "kind": "struct",
            "name": nested.name(),
            "layout": struct_layout_to_json(nested),
        }),
        NativeUnionFieldType::Union(nested) => serde_json::json!({
            "kind": "union",
            "name": nested.name(),
            "layout": union_layout_to_json(nested),
        }),
    }
}

fn union_layout_to_json(layout: &dynwinrt::com::NativeUnionLayout) -> serde_json::Value {
    let fields: Vec<serde_json::Value> = layout
        .fields()
        .iter()
        .map(|field| {
            serde_json::json!({
                "name": field.name(),
                "count": field.count(),
                "type": union_field_type_to_json(field.field_type()),
            })
        })
        .collect();
    serde_json::json!({
        "size": layout.size(),
        "alignment": layout.alignment(),
        "complete": layout.raw_by_value_complete(),
        "fields": fields,
    })
}

pub(crate) fn serialize_union_layout_descriptor(
    layout: &dynwinrt::com::NativeUnionLayout,
) -> String {
    let arch = current_architecture_key().unwrap_or("x64");
    let mut root = serde_json::Map::new();
    root.insert(
        "name".to_owned(),
        serde_json::Value::String(layout.name().to_owned()),
    );
    root.insert(arch.to_owned(), union_layout_to_json(layout));
    serde_json::Value::Object(root).to_string()
}

// ======================================================================
// Typed scalar / GUID / pointer / nested aggregate byte codecs
// ======================================================================

fn read_scalar<'py>(
    py: Python<'py>,
    scalar: dynwinrt::com::NativeStructScalar,
    slice: &[u8],
) -> PyResult<Py<PyAny>> {
    use dynwinrt::com::NativeStructScalar;
    Ok(match scalar {
        NativeStructScalar::I8 => i8::from_ne_bytes(slice.try_into().unwrap())
            .into_pyobject(py)?
            .into_any()
            .unbind(),
        NativeStructScalar::U8 => u8::from_ne_bytes(slice.try_into().unwrap())
            .into_pyobject(py)?
            .into_any()
            .unbind(),
        NativeStructScalar::I16 => i16::from_ne_bytes(slice.try_into().unwrap())
            .into_pyobject(py)?
            .into_any()
            .unbind(),
        NativeStructScalar::U16 => u16::from_ne_bytes(slice.try_into().unwrap())
            .into_pyobject(py)?
            .into_any()
            .unbind(),
        NativeStructScalar::I32 => i32::from_ne_bytes(slice.try_into().unwrap())
            .into_pyobject(py)?
            .into_any()
            .unbind(),
        NativeStructScalar::U32 => u32::from_ne_bytes(slice.try_into().unwrap())
            .into_pyobject(py)?
            .into_any()
            .unbind(),
        NativeStructScalar::I64 => i64::from_ne_bytes(slice.try_into().unwrap())
            .into_pyobject(py)?
            .into_any()
            .unbind(),
        NativeStructScalar::U64 => u64::from_ne_bytes(slice.try_into().unwrap())
            .into_pyobject(py)?
            .into_any()
            .unbind(),
        NativeStructScalar::F32 => f64::from(f32::from_ne_bytes(slice.try_into().unwrap()))
            .into_pyobject(py)?
            .into_any()
            .unbind(),
        NativeStructScalar::F64 => f64::from_ne_bytes(slice.try_into().unwrap())
            .into_pyobject(py)?
            .into_any()
            .unbind(),
        NativeStructScalar::ISize => isize::from_ne_bytes(slice.try_into().unwrap())
            .into_pyobject(py)?
            .into_any()
            .unbind(),
        NativeStructScalar::USize => usize::from_ne_bytes(slice.try_into().unwrap())
            .into_pyobject(py)?
            .into_any()
            .unbind(),
    })
}

fn write_scalar(
    scalar: dynwinrt::com::NativeStructScalar,
    value: &Bound<'_, PyAny>,
    name: &str,
    dst: &mut [u8],
) -> PyResult<()> {
    use dynwinrt::com::NativeStructScalar;
    match scalar {
        NativeStructScalar::I8 => dst.copy_from_slice(&parse_i8(value, name)?.to_ne_bytes()),
        NativeStructScalar::U8 => dst.copy_from_slice(&parse_u8(value, name)?.to_ne_bytes()),
        NativeStructScalar::I16 => dst.copy_from_slice(&parse_i16(value, name)?.to_ne_bytes()),
        NativeStructScalar::U16 => dst.copy_from_slice(&parse_u16(value, name)?.to_ne_bytes()),
        NativeStructScalar::I32 => dst.copy_from_slice(&parse_i32(value, name)?.to_ne_bytes()),
        NativeStructScalar::U32 => dst.copy_from_slice(&parse_u32(value, name)?.to_ne_bytes()),
        NativeStructScalar::I64 => dst.copy_from_slice(&parse_i64(value, name)?.to_ne_bytes()),
        NativeStructScalar::U64 => dst.copy_from_slice(&parse_u64(value, name)?.to_ne_bytes()),
        NativeStructScalar::F32 => {
            dst.copy_from_slice(&parse_f32_strict(value, name)?.to_ne_bytes())
        }
        NativeStructScalar::F64 => {
            dst.copy_from_slice(&parse_f64_strict(value, name)?.to_ne_bytes())
        }
        NativeStructScalar::ISize => dst.copy_from_slice(&parse_isize(value, name)?.to_ne_bytes()),
        NativeStructScalar::USize => dst.copy_from_slice(&parse_usize(value, name)?.to_ne_bytes()),
    }
    Ok(())
}

fn read_single_struct_field<'py>(
    py: Python<'py>,
    parent: Option<&Arc<NativeStructInner>>,
    field_offset: usize,
    typ: &dynwinrt::com::NativeStructFieldType,
    slice: &[u8],
) -> PyResult<Py<PyAny>> {
    use dynwinrt::com::NativeStructFieldType;
    match typ {
        NativeStructFieldType::Scalar(s) => read_scalar(py, *s, slice),
        NativeStructFieldType::Guid => {
            let guid = unsafe { std::ptr::read_unaligned(slice.as_ptr().cast::<GUID>()) };
            Ok(Py::new(py, WinGUID(guid))?.into_any())
        }
        NativeStructFieldType::Pointer => {
            let addr = usize::from_ne_bytes(slice.try_into().unwrap());
            Ok(addr.into_pyobject(py)?.into_any().unbind())
        }
        NativeStructFieldType::Struct(nested) => {
            let obj = match parent {
                Some(parent_inner) => DynComNativeStruct::subview_of_struct(
                    parent_inner,
                    Arc::clone(nested),
                    field_offset,
                )?,
                None => DynComNativeStruct::from_layout_and_bytes(
                    Arc::clone(nested),
                    serialize_struct_layout_descriptor(nested),
                    slice,
                )?,
            };
            Ok(Py::new(py, obj)?.into_any())
        }
        NativeStructFieldType::Union(nested) => {
            let obj = DynComNativeUnion::from_layout_and_bytes(
                Arc::clone(nested),
                serialize_union_layout_descriptor(nested),
                None,
                slice,
            )?;
            Ok(Py::new(py, obj)?.into_any())
        }
    }
}

fn write_single_struct_field(
    typ: &dynwinrt::com::NativeStructFieldType,
    value: &Bound<'_, PyAny>,
    name: &str,
    dst: &mut [u8],
) -> PyResult<()> {
    use dynwinrt::com::NativeStructFieldType;
    match typ {
        NativeStructFieldType::Scalar(s) => write_scalar(*s, value, name, dst),
        NativeStructFieldType::Guid => {
            let guid = parse_guid(value, name)?;
            unsafe {
                std::ptr::write_unaligned(dst.as_mut_ptr().cast::<GUID>(), guid);
            }
            Ok(())
        }
        NativeStructFieldType::Pointer => {
            let addr = parse_usize(value, name)?;
            dst.copy_from_slice(&addr.to_ne_bytes());
            Ok(())
        }
        NativeStructFieldType::Struct(nested) => {
            let nested_obj = value.cast::<DynComNativeStruct>().map_err(|_| {
                PyTypeError::new_err(format!(
                    "Field `{name}` requires a DynComNativeStruct for `{}`",
                    nested.name()
                ))
            })?;
            if &nested_obj.get().inner.layout != nested {
                return Err(PyTypeError::new_err(format!(
                    "Nested native struct mismatch for `{name}`: expected `{}`, got `{}`",
                    nested.name(),
                    nested_obj.get().inner.layout.name()
                )));
            }
            let src = nested_obj.get().inner.snapshot_bytes_checked()?;
            dst.copy_from_slice(&src);
            Ok(())
        }
        NativeStructFieldType::Union(nested) => {
            let nested_obj = value.cast::<DynComNativeUnion>().map_err(|_| {
                PyTypeError::new_err(format!(
                    "Field `{name}` requires a DynComNativeUnion for `{}`",
                    nested.name()
                ))
            })?;
            if &nested_obj.get().inner.layout != nested {
                return Err(PyTypeError::new_err(format!(
                    "Nested native union mismatch for `{name}`: expected `{}`, got `{}`",
                    nested.name(),
                    nested_obj.get().inner.layout.name()
                )));
            }
            let src = nested_obj.get().inner.snapshot_bytes_checked()?;
            dst.copy_from_slice(&src);
            Ok(())
        }
    }
}

fn read_struct_field_value<'py>(
    py: Python<'py>,
    parent: Option<&Arc<NativeStructInner>>,
    field: &dynwinrt::com::NativeStructField,
    bytes: &[u8],
) -> PyResult<Py<PyAny>> {
    let (elem_size, _) = field.field_type().size_alignment();
    if field.count() == 1 {
        let start = field.offset();
        read_single_struct_field(
            py,
            parent,
            start,
            field.field_type(),
            &bytes[start..start + elem_size],
        )
    } else {
        let count = field.count() as usize;
        let mut items = Vec::with_capacity(count);
        for index in 0..count {
            let start = field.offset() + index * elem_size;
            items.push(read_single_struct_field(
                py,
                parent,
                start,
                field.field_type(),
                &bytes[start..start + elem_size],
            )?);
        }
        Ok(PyList::new(py, items)?.into_any().unbind())
    }
}

fn stage_struct_field_value(
    field: &dynwinrt::com::NativeStructField,
    value: &Bound<'_, PyAny>,
) -> PyResult<Vec<u8>> {
    let (elem_size, _) = field.field_type().size_alignment();
    let count = field.count() as usize;
    let total_bytes = elem_size
        .checked_mul(count)
        .ok_or_else(|| PyOverflowError::new_err("native struct field size overflow"))?;
    let mut staged = vec![0u8; total_bytes];
    if count == 1 {
        write_single_struct_field(field.field_type(), value, field.name(), &mut staged)?;
        return Ok(staged);
    }
    // Convenience: accept bytes-like directly for u8 fixed arrays.
    if matches!(
        field.field_type(),
        dynwinrt::com::NativeStructFieldType::Scalar(dynwinrt::com::NativeStructScalar::U8)
    ) && let Ok(raw) = value.cast::<PyBytes>()
    {
        let src = raw.as_bytes();
        if src.len() != count {
            return Err(PyValueError::new_err(format!(
                "Field `{}` expects {} byte(s), got {}",
                field.name(),
                count,
                src.len()
            )));
        }
        staged.copy_from_slice(src);
        return Ok(staged);
    }
    if value.is_instance_of::<PyString>() {
        return Err(PyTypeError::new_err(format!(
            "Field `{}` expects a sequence of {} elements, not str (use write_utf16_field / write_ansi_field for text)",
            field.name(),
            count
        )));
    }
    let seq = value.cast::<PySequence>().map_err(|_| {
        PyTypeError::new_err(format!(
            "Field `{}` expects a sequence of {} elements",
            field.name(),
            count
        ))
    })?;
    let len = seq.len()?;
    if len != count {
        return Err(PyValueError::new_err(format!(
            "Field `{}` expects {} elements, got {len}",
            field.name(),
            count
        )));
    }
    for index in 0..count {
        let item = seq.get_item(index)?;
        write_single_struct_field(
            field.field_type(),
            &item,
            field.name(),
            &mut staged[index * elem_size..(index + 1) * elem_size],
        )?;
    }
    Ok(staged)
}

fn union_type_as_struct_type(
    typ: &dynwinrt::com::NativeUnionFieldType,
) -> dynwinrt::com::NativeStructFieldType {
    use dynwinrt::com::{NativeStructFieldType, NativeUnionFieldType};
    match typ {
        NativeUnionFieldType::Scalar(s) => NativeStructFieldType::Scalar(*s),
        NativeUnionFieldType::Guid => NativeStructFieldType::Guid,
        NativeUnionFieldType::Pointer => NativeStructFieldType::Pointer,
        NativeUnionFieldType::Struct(l) => NativeStructFieldType::Struct(Arc::clone(l)),
        NativeUnionFieldType::Union(l) => NativeStructFieldType::Union(Arc::clone(l)),
    }
}

fn resolve_struct_field<'a>(
    layout: &'a dynwinrt::com::NativeStructLayout,
    key: &Bound<'_, PyAny>,
) -> PyResult<&'a dynwinrt::com::NativeStructField> {
    if let Ok(name) = key.cast::<PyString>() {
        let name_str = name.to_str()?;
        return layout
            .fields()
            .iter()
            .find(|f| f.name() == name_str)
            .ok_or_else(|| {
                PyKeyError::new_err(format!(
                    "Native struct `{}` has no field `{name_str}`",
                    layout.name()
                ))
            });
    }
    let idx = extract_index(key, "field")?.extract::<isize>()?;
    let fields = layout.fields();
    let len = fields.len() as isize;
    let normalized = if idx < 0 { idx + len } else { idx };
    if normalized < 0 || normalized >= len {
        return Err(PyIndexError::new_err(format!(
            "Native struct `{}` field index {idx} out of range (0..{})",
            layout.name(),
            fields.len()
        )));
    }
    Ok(&fields[normalized as usize])
}

// ======================================================================
// DynComNativeStruct (owned or live bound sub-view)
// ======================================================================

enum NativeStructBacking {
    Owned {
        state: Mutex<Option<AlignedBytes>>,
        /// Atomic RW invocation lease: 0 = idle, > 0 = shared read, -1 = exclusive write.
        lease: AtomicIsize,
    },
    StructView {
        /// Flattened directly to the root Owned NativeStructInner so depth is O(1).
        root: Arc<NativeStructInner>,
        base_offset: usize,
        view_released: AtomicBool,
    },
    ArrayView {
        root: Arc<NativeStructArrayInner>,
        base_offset: usize,
        view_released: AtomicBool,
    },
}

pub(crate) struct NativeStructInner {
    pub(crate) layout: Arc<dynwinrt::com::NativeStructLayout>,
    pub(crate) descriptor: String,
    backing: NativeStructBacking,
}

// Safety: all access to AlignedBytes is synchronized via `state` Mutex,
// `active_buffer_exports`, and atomic RW invocation lease checks.
unsafe impl Send for NativeStructInner {}
unsafe impl Sync for NativeStructInner {}

enum NativeStructLeaseTarget {
    Struct(Arc<NativeStructInner>),
    Array(Arc<NativeStructArrayInner>),
}

pub(crate) struct NativeStructLease {
    target: NativeStructLeaseTarget,
    exclusive: bool,
}

impl Drop for NativeStructLease {
    fn drop(&mut self) {
        let lease = match &self.target {
            NativeStructLeaseTarget::Struct(root) => match &root.backing {
                NativeStructBacking::Owned { lease, .. } => lease,
                _ => unreachable!("NativeStructLease root is always Owned"),
            },
            NativeStructLeaseTarget::Array(root) => &root.lease,
        };
        if self.exclusive {
            lease.store(0, Ordering::Release);
        } else {
            lease.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

fn released_struct_err(name: &str) -> PyErr {
    PyRuntimeError::new_err(format!(
        "This DynComNativeStruct (`{name}`) has been released and can no longer be used."
    ))
}

impl NativeStructInner {
    fn new_owned(
        layout: Arc<dynwinrt::com::NativeStructLayout>,
        descriptor: String,
        aligned: AlignedBytes,
    ) -> Arc<Self> {
        Arc::new(Self {
            layout,
            descriptor,
            backing: NativeStructBacking::Owned {
                state: Mutex::new(Some(aligned)),
                lease: AtomicIsize::new(0),
            },
        })
    }

    fn is_released(&self) -> bool {
        match &self.backing {
            NativeStructBacking::Owned { state, .. } => state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_none(),
            NativeStructBacking::StructView {
                root,
                view_released,
                ..
            } => view_released.load(Ordering::Acquire) || root.is_released(),
            NativeStructBacking::ArrayView {
                root,
                view_released,
                ..
            } => view_released.load(Ordering::Acquire) || root.is_released(),
        }
    }

    #[cfg(test)]
    fn lease_count(&self) -> isize {
        match &self.backing {
            NativeStructBacking::Owned { lease, .. } => lease.load(Ordering::Acquire),
            NativeStructBacking::StructView { root, .. } => root.lease_count(),
            NativeStructBacking::ArrayView { root, .. } => root.lease.load(Ordering::Acquire),
        }
    }

    fn lock_owned_state(&self) -> PyResult<(MutexGuard<'_, Option<AlignedBytes>>, &AtomicIsize)> {
        match &self.backing {
            NativeStructBacking::Owned { state, lease } => {
                let guard = state
                    .lock()
                    .map_err(|_| PyRuntimeError::new_err("DynComNativeStruct state is poisoned"))?;
                Ok((guard, lease))
            }
            _ => unreachable!("lock_owned_state called on non-owned NativeStructInner"),
        }
    }

    fn with_readable_slice<R>(
        &self,
        op: &str,
        f: impl FnOnce(&[u8]) -> PyResult<R>,
    ) -> PyResult<R> {
        let len = self.layout.size();
        match &self.backing {
            NativeStructBacking::Owned { .. } => {
                let (guard, lease) = self.lock_owned_state()?;
                let storage = guard
                    .as_ref()
                    .ok_or_else(|| released_struct_err(self.layout.name()))?;
                if lease.load(Ordering::Acquire) < 0 {
                    return Err(PyRuntimeError::new_err(format!(
                        "Cannot {op} DynComNativeStruct `{}` while it is exclusively leased by an in-flight native COM invocation",
                        self.layout.name()
                    )));
                }
                f(&storage.as_slice()[..len])
            }
            NativeStructBacking::StructView {
                root,
                base_offset,
                view_released,
            } => {
                if view_released.load(Ordering::Acquire) {
                    return Err(released_struct_err(self.layout.name()));
                }
                let (guard, lease) = root.lock_owned_state()?;
                if view_released.load(Ordering::Acquire) {
                    return Err(released_struct_err(self.layout.name()));
                }
                let storage = guard
                    .as_ref()
                    .ok_or_else(|| released_struct_err(self.layout.name()))?;
                if lease.load(Ordering::Acquire) < 0 {
                    return Err(PyRuntimeError::new_err(format!(
                        "Cannot {op} DynComNativeStruct `{}` while its backing struct is exclusively leased by an in-flight native COM invocation",
                        self.layout.name()
                    )));
                }
                let end = base_offset.checked_add(len).ok_or_else(|| {
                    PyOverflowError::new_err("nested struct slice offset overflow")
                })?;
                let slice = storage.as_slice();
                if end > slice.len() {
                    return Err(PyRuntimeError::new_err(format!(
                        "Nested DynComNativeStruct `{}` slice [{base_offset}..{end}) exceeds parent storage",
                        self.layout.name()
                    )));
                }
                f(&slice[*base_offset..end])
            }
            NativeStructBacking::ArrayView {
                root,
                base_offset,
                view_released,
            } => {
                if view_released.load(Ordering::Acquire) {
                    return Err(released_struct_err(self.layout.name()));
                }
                let guard = root.lock_state()?;
                if view_released.load(Ordering::Acquire) {
                    return Err(released_struct_err(self.layout.name()));
                }
                let storage = guard
                    .as_ref()
                    .ok_or_else(|| released_struct_err(self.layout.name()))?;
                root.ensure_readable(op)?;
                let end = base_offset.checked_add(len).ok_or_else(|| {
                    PyOverflowError::new_err("array element slice offset overflow")
                })?;
                let slice = storage.as_slice();
                if end > slice.len() {
                    return Err(PyRuntimeError::new_err(format!(
                        "DynComNativeStruct `{}` element slice [{base_offset}..{end}) exceeds parent array storage",
                        self.layout.name()
                    )));
                }
                f(&slice[*base_offset..end])
            }
        }
    }

    fn with_writable_slice<R>(
        &self,
        op: &str,
        f: impl FnOnce(&mut [u8]) -> PyResult<R>,
    ) -> PyResult<R> {
        let len = self.layout.size();
        match &self.backing {
            NativeStructBacking::Owned { .. } => {
                let (mut guard, lease) = self.lock_owned_state()?;
                let storage = guard
                    .as_mut()
                    .ok_or_else(|| released_struct_err(self.layout.name()))?;
                if lease.load(Ordering::Acquire) != 0 {
                    return Err(PyRuntimeError::new_err(format!(
                        "Cannot {op} DynComNativeStruct `{}` while a native COM invocation is in flight",
                        self.layout.name()
                    )));
                }
                f(&mut storage.as_mut_slice()[..len])
            }
            NativeStructBacking::StructView {
                root,
                base_offset,
                view_released,
            } => {
                if view_released.load(Ordering::Acquire) {
                    return Err(released_struct_err(self.layout.name()));
                }
                let (mut guard, lease) = root.lock_owned_state()?;
                if view_released.load(Ordering::Acquire) {
                    return Err(released_struct_err(self.layout.name()));
                }
                let storage = guard
                    .as_mut()
                    .ok_or_else(|| released_struct_err(self.layout.name()))?;
                if lease.load(Ordering::Acquire) != 0 {
                    return Err(PyRuntimeError::new_err(format!(
                        "Cannot {op} DynComNativeStruct `{}` while a native COM invocation is in flight",
                        self.layout.name()
                    )));
                }
                let end = base_offset.checked_add(len).ok_or_else(|| {
                    PyOverflowError::new_err("nested struct slice offset overflow")
                })?;
                let slice = storage.as_mut_slice();
                if end > slice.len() {
                    return Err(PyRuntimeError::new_err(format!(
                        "Nested DynComNativeStruct `{}` slice [{base_offset}..{end}) exceeds parent storage",
                        self.layout.name()
                    )));
                }
                f(&mut slice[*base_offset..end])
            }
            NativeStructBacking::ArrayView {
                root,
                base_offset,
                view_released,
            } => {
                if view_released.load(Ordering::Acquire) {
                    return Err(released_struct_err(self.layout.name()));
                }
                let mut guard = root.lock_state()?;
                if view_released.load(Ordering::Acquire) {
                    return Err(released_struct_err(self.layout.name()));
                }
                let storage = guard
                    .as_mut()
                    .ok_or_else(|| released_struct_err(self.layout.name()))?;
                root.ensure_writable(op)?;
                let end = base_offset.checked_add(len).ok_or_else(|| {
                    PyOverflowError::new_err("array element slice offset overflow")
                })?;
                let slice = storage.as_mut_slice();
                if end > slice.len() {
                    return Err(PyRuntimeError::new_err(format!(
                        "DynComNativeStruct `{}` element slice [{base_offset}..{end}) exceeds parent array storage",
                        self.layout.name()
                    )));
                }
                f(&mut slice[*base_offset..end])
            }
        }
    }

    pub(crate) fn snapshot_bytes_checked(&self) -> PyResult<Vec<u8>> {
        self.with_readable_slice("read", |slice| Ok(slice.to_vec()))
    }

    fn acquire_shared_on_root(
        lease: &AtomicIsize,
        name: &str,
        target: NativeStructLeaseTarget,
    ) -> PyResult<NativeStructLease> {
        let mut current = lease.load(Ordering::Acquire);
        loop {
            if current < 0 {
                return Err(PyRuntimeError::new_err(format!(
                    "DynComNativeStruct `{name}` is exclusively leased by an in-flight native COM invocation"
                )));
            }
            let next = current.checked_add(1).ok_or_else(|| {
                PyRuntimeError::new_err("DynComNativeStruct invocation lease counter overflow")
            })?;
            match lease.compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => break,
                Err(observed) => current = observed,
            }
        }
        Ok(NativeStructLease {
            target,
            exclusive: false,
        })
    }

    fn acquire_exclusive_on_root(
        lease: &AtomicIsize,
        name: &str,
        target: NativeStructLeaseTarget,
    ) -> PyResult<NativeStructLease> {
        if lease
            .compare_exchange(0, -1, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(PyRuntimeError::new_err(format!(
                "Cannot exclusively borrow DynComNativeStruct `{name}` concurrently or alias it twice in the same COM invocation"
            )));
        }
        Ok(NativeStructLease {
            target,
            exclusive: true,
        })
    }

    pub(crate) fn acquire_shared_lease(
        self: &Arc<Self>,
    ) -> PyResult<(dynwinrt::com::NativeStructValue, NativeStructLease)> {
        let len = self.layout.size();
        match &self.backing {
            NativeStructBacking::Owned { .. } => {
                let (guard, lease) = self.lock_owned_state()?;
                let storage = guard
                    .as_ref()
                    .ok_or_else(|| released_struct_err(self.layout.name()))?;
                let pin = Self::acquire_shared_on_root(
                    lease,
                    self.layout.name(),
                    NativeStructLeaseTarget::Struct(Arc::clone(self)),
                )?;
                let value = dynwinrt::com::NativeStructValue::new(
                    Arc::clone(&self.layout),
                    storage.as_slice()[..len].to_vec(),
                )
                .map_err(map_dynwinrt_error)?;
                Ok((value, pin))
            }
            NativeStructBacking::StructView {
                root,
                base_offset,
                view_released,
            } => {
                if view_released.load(Ordering::Acquire) {
                    return Err(released_struct_err(self.layout.name()));
                }
                let (guard, lease) = root.lock_owned_state()?;
                if view_released.load(Ordering::Acquire) {
                    return Err(released_struct_err(self.layout.name()));
                }
                let storage = guard
                    .as_ref()
                    .ok_or_else(|| released_struct_err(self.layout.name()))?;
                let pin = Self::acquire_shared_on_root(
                    lease,
                    self.layout.name(),
                    NativeStructLeaseTarget::Struct(Arc::clone(root)),
                )?;
                let value = dynwinrt::com::NativeStructValue::new(
                    Arc::clone(&self.layout),
                    storage.as_slice()[*base_offset..*base_offset + len].to_vec(),
                )
                .map_err(map_dynwinrt_error)?;
                Ok((value, pin))
            }
            NativeStructBacking::ArrayView {
                root,
                base_offset,
                view_released,
            } => {
                if view_released.load(Ordering::Acquire) {
                    return Err(released_struct_err(self.layout.name()));
                }
                let guard = root.lock_state()?;
                if view_released.load(Ordering::Acquire) {
                    return Err(released_struct_err(self.layout.name()));
                }
                let storage = guard
                    .as_ref()
                    .ok_or_else(|| released_struct_err(self.layout.name()))?;
                let pin = Self::acquire_shared_on_root(
                    &root.lease,
                    self.layout.name(),
                    NativeStructLeaseTarget::Array(Arc::clone(root)),
                )?;
                let value = dynwinrt::com::NativeStructValue::new(
                    Arc::clone(&self.layout),
                    storage.as_slice()[*base_offset..*base_offset + len].to_vec(),
                )
                .map_err(map_dynwinrt_error)?;
                Ok((value, pin))
            }
        }
    }

    pub(crate) fn acquire_exclusive_lease(
        self: &Arc<Self>,
    ) -> PyResult<(dynwinrt::com::NativeStructValue, NativeStructLease)> {
        let len = self.layout.size();
        match &self.backing {
            NativeStructBacking::Owned { .. } => {
                let (guard, lease) = self.lock_owned_state()?;
                let storage = guard
                    .as_ref()
                    .ok_or_else(|| released_struct_err(self.layout.name()))?;
                let pin = Self::acquire_exclusive_on_root(
                    lease,
                    self.layout.name(),
                    NativeStructLeaseTarget::Struct(Arc::clone(self)),
                )?;
                let value = dynwinrt::com::NativeStructValue::new(
                    Arc::clone(&self.layout),
                    storage.as_slice()[..len].to_vec(),
                )
                .map_err(map_dynwinrt_error)?;
                Ok((value, pin))
            }
            NativeStructBacking::StructView {
                root,
                base_offset,
                view_released,
            } => {
                if view_released.load(Ordering::Acquire) {
                    return Err(released_struct_err(self.layout.name()));
                }
                let (guard, lease) = root.lock_owned_state()?;
                if view_released.load(Ordering::Acquire) {
                    return Err(released_struct_err(self.layout.name()));
                }
                let storage = guard
                    .as_ref()
                    .ok_or_else(|| released_struct_err(self.layout.name()))?;
                let pin = Self::acquire_exclusive_on_root(
                    lease,
                    self.layout.name(),
                    NativeStructLeaseTarget::Struct(Arc::clone(root)),
                )?;
                let value = dynwinrt::com::NativeStructValue::new(
                    Arc::clone(&self.layout),
                    storage.as_slice()[*base_offset..*base_offset + len].to_vec(),
                )
                .map_err(map_dynwinrt_error)?;
                Ok((value, pin))
            }
            NativeStructBacking::ArrayView {
                root,
                base_offset,
                view_released,
            } => {
                if view_released.load(Ordering::Acquire) {
                    return Err(released_struct_err(self.layout.name()));
                }
                let guard = root.lock_state()?;
                if view_released.load(Ordering::Acquire) {
                    return Err(released_struct_err(self.layout.name()));
                }
                let storage = guard
                    .as_ref()
                    .ok_or_else(|| released_struct_err(self.layout.name()))?;
                root.ensure_no_buffer_exports("exclusively invoke on")?;
                let pin = Self::acquire_exclusive_on_root(
                    &root.lease,
                    self.layout.name(),
                    NativeStructLeaseTarget::Array(Arc::clone(root)),
                )?;
                if root.active_buffer_exports() > 0 {
                    return Err(PyBufferError::new_err(format!(
                        "Cannot exclusively invoke on DynComNativeStruct `{}` while an exported memoryview of its parent array is active",
                        self.layout.name()
                    )));
                }
                let value = dynwinrt::com::NativeStructValue::new(
                    Arc::clone(&self.layout),
                    storage.as_slice()[*base_offset..*base_offset + len].to_vec(),
                )
                .map_err(map_dynwinrt_error)?;
                Ok((value, pin))
            }
        }
    }

    pub(crate) fn acquire_exclusive_pointer(
        self: &Arc<Self>,
    ) -> PyResult<(*mut c_void, NativeStructLease)> {
        let len = self.layout.size();
        match &self.backing {
            NativeStructBacking::Owned { .. } => {
                let (mut guard, lease) = self.lock_owned_state()?;
                let storage = guard
                    .as_mut()
                    .ok_or_else(|| released_struct_err(self.layout.name()))?;
                let pin = Self::acquire_exclusive_on_root(
                    lease,
                    self.layout.name(),
                    NativeStructLeaseTarget::Struct(Arc::clone(self)),
                )?;
                if !self.layout.size_field_offsets().is_empty() {
                    dynwinrt::com::NativeStructValue::new(
                        Arc::clone(&self.layout),
                        storage.as_slice()[..len].to_vec(),
                    )
                    .map_err(map_dynwinrt_error)?;
                }
                let ptr = storage.as_mut_ptr().cast::<c_void>();
                Ok((ptr, pin))
            }
            NativeStructBacking::StructView {
                root,
                base_offset,
                view_released,
            } => {
                if view_released.load(Ordering::Acquire) {
                    return Err(released_struct_err(self.layout.name()));
                }
                let (mut guard, lease) = root.lock_owned_state()?;
                if view_released.load(Ordering::Acquire) {
                    return Err(released_struct_err(self.layout.name()));
                }
                let storage = guard
                    .as_mut()
                    .ok_or_else(|| released_struct_err(self.layout.name()))?;
                let pin = Self::acquire_exclusive_on_root(
                    lease,
                    self.layout.name(),
                    NativeStructLeaseTarget::Struct(Arc::clone(root)),
                )?;
                if !self.layout.size_field_offsets().is_empty() {
                    dynwinrt::com::NativeStructValue::new(
                        Arc::clone(&self.layout),
                        storage.as_slice()[*base_offset..*base_offset + len].to_vec(),
                    )
                    .map_err(map_dynwinrt_error)?;
                }
                let ptr = unsafe { storage.as_mut_ptr().add(*base_offset) }.cast::<c_void>();
                Ok((ptr, pin))
            }
            NativeStructBacking::ArrayView {
                root,
                base_offset,
                view_released,
            } => {
                if view_released.load(Ordering::Acquire) {
                    return Err(released_struct_err(self.layout.name()));
                }
                let mut guard = root.lock_state()?;
                if view_released.load(Ordering::Acquire) {
                    return Err(released_struct_err(self.layout.name()));
                }
                let storage = guard
                    .as_mut()
                    .ok_or_else(|| released_struct_err(self.layout.name()))?;
                root.ensure_no_buffer_exports("exclusively invoke on")?;
                let pin = Self::acquire_exclusive_on_root(
                    &root.lease,
                    self.layout.name(),
                    NativeStructLeaseTarget::Array(Arc::clone(root)),
                )?;
                if root.active_buffer_exports() > 0 {
                    return Err(PyBufferError::new_err(format!(
                        "Cannot exclusively invoke on DynComNativeStruct `{}` while an exported memoryview of its parent array is active",
                        self.layout.name()
                    )));
                }
                if !self.layout.size_field_offsets().is_empty() {
                    dynwinrt::com::NativeStructValue::new(
                        Arc::clone(&self.layout),
                        storage.as_slice()[*base_offset..*base_offset + len].to_vec(),
                    )
                    .map_err(map_dynwinrt_error)?;
                }
                let ptr = unsafe { storage.as_mut_ptr().add(*base_offset) }.cast::<c_void>();
                Ok((ptr, pin))
            }
        }
    }

    pub(crate) fn release(&self) -> PyResult<()> {
        match &self.backing {
            NativeStructBacking::Owned { .. } => {
                let (mut guard, lease) = self.lock_owned_state()?;
                if guard.is_none() {
                    return Ok(());
                }
                if lease.load(Ordering::Acquire) != 0 {
                    return Err(PyRuntimeError::new_err(format!(
                        "Cannot release DynComNativeStruct `{}` while a native COM invocation is in flight",
                        self.layout.name()
                    )));
                }
                drop(guard.take());
                Ok(())
            }
            NativeStructBacking::StructView { view_released, .. }
            | NativeStructBacking::ArrayView { view_released, .. } => {
                // Sub-views detach only themselves without destroying the parent storage.
                view_released.store(true, Ordering::Release);
                Ok(())
            }
        }
    }
}

#[pyclass(frozen, module = "dynwinrt.com")]
pub struct DynComNativeStruct {
    pub(crate) inner: Arc<NativeStructInner>,
}

impl DynComNativeStruct {
    pub(crate) fn from_layout_and_bytes(
        layout: Arc<dynwinrt::com::NativeStructLayout>,
        descriptor: String,
        bytes: &[u8],
    ) -> PyResult<Self> {
        let validated = dynwinrt::com::NativeStructValue::new(Arc::clone(&layout), bytes.to_vec())
            .map_err(map_dynwinrt_error)?;
        let aligned = AlignedBytes::from_slice(validated.bytes())?;
        Ok(Self {
            inner: NativeStructInner::new_owned(layout, descriptor, aligned),
        })
    }

    pub(crate) fn from_core_value(value: dynwinrt::com::NativeStructValue) -> PyResult<Self> {
        let layout = Arc::clone(value.layout());
        let descriptor = serialize_struct_layout_descriptor(&layout);
        let aligned = AlignedBytes::from_slice(value.bytes())?;
        Ok(Self {
            inner: NativeStructInner::new_owned(layout, descriptor, aligned),
        })
    }

    fn subview_of_struct(
        parent: &Arc<NativeStructInner>,
        nested_layout: Arc<dynwinrt::com::NativeStructLayout>,
        field_offset: usize,
    ) -> PyResult<Self> {
        // Verify parent is alive and readable before constructing the live sub-view.
        parent.with_readable_slice("view", |slice| {
            let end = field_offset
                .checked_add(nested_layout.size())
                .ok_or_else(|| PyOverflowError::new_err("nested struct offset overflow"))?;
            if end > slice.len() {
                return Err(PyRuntimeError::new_err(format!(
                    "Nested struct `{}` range [{field_offset}..{end}) exceeds parent struct size {}",
                    nested_layout.name(),
                    slice.len()
                )));
            }
            Ok(())
        })?;
        let descriptor = serialize_struct_layout_descriptor(&nested_layout);
        let backing = match &parent.backing {
            NativeStructBacking::Owned { .. } => NativeStructBacking::StructView {
                root: Arc::clone(parent),
                base_offset: field_offset,
                view_released: AtomicBool::new(false),
            },
            NativeStructBacking::StructView {
                root, base_offset, ..
            } => NativeStructBacking::StructView {
                root: Arc::clone(root),
                base_offset: base_offset
                    .checked_add(field_offset)
                    .ok_or_else(|| PyOverflowError::new_err("nested struct offset overflow"))?,
                view_released: AtomicBool::new(false),
            },
            NativeStructBacking::ArrayView {
                root, base_offset, ..
            } => NativeStructBacking::ArrayView {
                root: Arc::clone(root),
                base_offset: base_offset
                    .checked_add(field_offset)
                    .ok_or_else(|| PyOverflowError::new_err("nested struct offset overflow"))?,
                view_released: AtomicBool::new(false),
            },
        };
        Ok(Self {
            inner: Arc::new(NativeStructInner {
                layout: nested_layout,
                descriptor,
                backing,
            }),
        })
    }

    fn subview_of_array(parent: &Arc<NativeStructArrayInner>, base_offset: usize) -> Self {
        Self {
            inner: Arc::new(NativeStructInner {
                layout: Arc::clone(&parent.layout),
                descriptor: parent.descriptor.clone(),
                backing: NativeStructBacking::ArrayView {
                    root: Arc::clone(parent),
                    base_offset,
                    view_released: AtomicBool::new(false),
                },
            }),
        }
    }
}

#[pymethods]
impl DynComNativeStruct {
    #[new]
    #[pyo3(signature = (descriptor, data=None))]
    fn new(descriptor: &Bound<'_, PyAny>, data: Option<&Bound<'_, PyAny>>) -> PyResult<Self> {
        let (canonical, layout) = parse_native_struct_descriptor(descriptor)?;
        let aligned = match data {
            None => {
                let zeroed = dynwinrt::com::NativeStructValue::try_zeroed(Arc::clone(&layout))
                    .map_err(map_dynwinrt_error)?;
                AlignedBytes::from_slice(zeroed.bytes())?
            }
            Some(buf) => {
                let bytes = snapshot_bytes_like(buf, "DynComNativeStruct()")?;
                let validated = dynwinrt::com::NativeStructValue::new(Arc::clone(&layout), bytes)
                    .map_err(map_dynwinrt_error)?;
                AlignedBytes::from_slice(validated.bytes())?
            }
        };
        Ok(Self {
            inner: NativeStructInner::new_owned(layout, canonical, aligned),
        })
    }

    #[staticmethod]
    fn zeroed(descriptor: &Bound<'_, PyAny>) -> PyResult<Self> {
        Self::new(descriptor, None)
    }

    #[staticmethod]
    fn from_bytes(descriptor: &Bound<'_, PyAny>, data: &Bound<'_, PyAny>) -> PyResult<Self> {
        Self::new(descriptor, Some(data))
    }

    #[getter]
    fn name(&self) -> &str {
        self.inner.layout.name()
    }

    #[getter]
    fn byte_size(&self) -> usize {
        self.inner.layout.size()
    }

    #[getter]
    fn alignment(&self) -> usize {
        self.inner.layout.alignment()
    }

    #[getter]
    fn field_count(&self) -> usize {
        self.inner.layout.fields().len()
    }

    #[getter]
    fn field_names<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, self.inner.layout.fields().iter().map(|f| f.name()))
    }

    #[getter]
    fn descriptor(&self) -> &str {
        &self.inner.descriptor
    }

    #[getter]
    fn is_released(&self) -> bool {
        self.inner.is_released()
    }

    fn get_field(&self, py: Python<'_>, field: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let spec = resolve_struct_field(&self.inner.layout, field)?;
        let snapshot = self.inner.snapshot_bytes_checked()?;
        read_struct_field_value(py, Some(&self.inner), spec, &snapshot)
    }

    fn get_nested_struct_view(&self, field: &Bound<'_, PyAny>) -> PyResult<DynComNativeStruct> {
        let spec = resolve_struct_field(&self.inner.layout, field)?;
        if spec.count() != 1 {
            return Err(PyTypeError::new_err(format!(
                "get_nested_struct_view() requires a single nested struct field, got `{}`[{}]",
                spec.name(),
                spec.count()
            )));
        }
        let dynwinrt::com::NativeStructFieldType::Struct(nested) = spec.field_type() else {
            return Err(PyTypeError::new_err(format!(
                "get_nested_struct_view() requires a nested struct field, got `{}`",
                spec.name()
            )));
        };
        DynComNativeStruct::subview_of_struct(&self.inner, Arc::clone(nested), spec.offset())
    }

    fn assert_layout(&self, descriptor: &Bound<'_, PyAny>) -> PyResult<()> {
        let expected = resolve_native_struct_layout(descriptor)?;
        if Arc::ptr_eq(&self.inner.layout, &expected) || self.inner.layout == expected {
            return Ok(());
        }
        Err(PyTypeError::new_err(format!(
            "Native struct layout mismatch: expected `{}`, received `{}`",
            expected.name(),
            self.inner.layout.name()
        )))
    }

    fn set_field(&self, field: &Bound<'_, PyAny>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let spec = resolve_struct_field(&self.inner.layout, field)?;
        // Stage and validate all Python coercions outside `self.inner` locks so
        // custom `__index__` / overlapping sub-view copies never deadlock.
        let staged = stage_struct_field_value(spec, value)?;
        self.inner.with_writable_slice("write", |slice| {
            validate_size_fields_for_write(&self.inner.layout, spec.offset(), &staged, slice)?;
            slice[spec.offset()..spec.offset() + staged.len()].copy_from_slice(&staged);
            Ok(())
        })
    }

    fn __getitem__(&self, py: Python<'_>, field: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        self.get_field(py, field)
    }

    fn __setitem__(&self, field: &Bound<'_, PyAny>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        self.set_field(field, value)
    }

    fn read_utf16_field(&self, field: &Bound<'_, PyAny>) -> PyResult<String> {
        let spec = resolve_struct_field(&self.inner.layout, field)?;
        if !matches!(
            spec.field_type(),
            dynwinrt::com::NativeStructFieldType::Scalar(dynwinrt::com::NativeStructScalar::U16)
        ) {
            return Err(PyTypeError::new_err(format!(
                "read_utf16_field() requires a u16 field, got `{}`",
                spec.name()
            )));
        }
        self.inner.with_readable_slice("read", |bytes| {
            let count = spec.count() as usize;
            let slice = &bytes[spec.offset()..spec.offset() + count * 2];
            let mut units = Vec::with_capacity(count);
            for chunk in slice.as_chunks::<2>().0 {
                let unit = u16::from_ne_bytes(*chunk);
                if unit == 0 {
                    break;
                }
                units.push(unit);
            }
            String::from_utf16(&units)
                .map_err(|_| PyValueError::new_err("UTF-16 field contains invalid surrogate data"))
        })
    }

    fn write_utf16_field(&self, field: &Bound<'_, PyAny>, text: &str) -> PyResult<()> {
        let spec = resolve_struct_field(&self.inner.layout, field)?;
        if !matches!(
            spec.field_type(),
            dynwinrt::com::NativeStructFieldType::Scalar(dynwinrt::com::NativeStructScalar::U16)
        ) {
            return Err(PyTypeError::new_err(format!(
                "write_utf16_field() requires a u16 field, got `{}`",
                spec.name()
            )));
        }
        if text.contains('\0') {
            return Err(PyValueError::new_err(
                "write_utf16_field() text must not contain embedded NUL characters",
            ));
        }
        let units: Vec<u16> = text.encode_utf16().collect();
        let capacity = spec.count() as usize;
        if units.len() >= capacity {
            return Err(PyValueError::new_err(format!(
                "Text of {} UTF-16 code units does not fit in `{}`[{capacity}] with NUL terminator",
                units.len(),
                spec.name()
            )));
        }
        self.inner.with_writable_slice("write", |bytes| {
            let dst = &mut bytes[spec.offset()..spec.offset() + capacity * 2];
            dst.fill(0);
            for (i, unit) in units.iter().copied().enumerate() {
                dst[i * 2..i * 2 + 2].copy_from_slice(&unit.to_ne_bytes());
            }
            Ok(())
        })
    }

    fn read_ansi_field(&self, field: &Bound<'_, PyAny>) -> PyResult<String> {
        let spec = resolve_struct_field(&self.inner.layout, field)?;
        if !matches!(
            spec.field_type(),
            dynwinrt::com::NativeStructFieldType::Scalar(
                dynwinrt::com::NativeStructScalar::U8 | dynwinrt::com::NativeStructScalar::I8
            )
        ) {
            return Err(PyTypeError::new_err(format!(
                "read_ansi_field() requires a u8/i8 field, got `{}`",
                spec.name()
            )));
        }
        self.inner.with_readable_slice("read", |bytes| {
            let count = spec.count() as usize;
            let slice = &bytes[spec.offset()..spec.offset() + count];
            let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
            std::str::from_utf8(&slice[..end])
                .map(str::to_owned)
                .map_err(|_| PyValueError::new_err("ANSI field does not contain valid UTF-8/ASCII"))
        })
    }

    fn write_ansi_field(&self, field: &Bound<'_, PyAny>, text: &str) -> PyResult<()> {
        let spec = resolve_struct_field(&self.inner.layout, field)?;
        if !matches!(
            spec.field_type(),
            dynwinrt::com::NativeStructFieldType::Scalar(
                dynwinrt::com::NativeStructScalar::U8 | dynwinrt::com::NativeStructScalar::I8
            )
        ) {
            return Err(PyTypeError::new_err(format!(
                "write_ansi_field() requires a u8/i8 field, got `{}`",
                spec.name()
            )));
        }
        if text.contains('\0') {
            return Err(PyValueError::new_err(
                "write_ansi_field() text must not contain embedded NUL characters",
            ));
        }
        if !text.is_ascii() {
            return Err(PyValueError::new_err(
                "write_ansi_field() currently accepts ASCII text only",
            ));
        }
        let capacity = spec.count() as usize;
        if text.len() >= capacity {
            return Err(PyValueError::new_err(format!(
                "Text of {} bytes does not fit in `{}`[{capacity}] with NUL terminator",
                text.len(),
                spec.name()
            )));
        }
        self.inner.with_writable_slice("write", |bytes| {
            let dst = &mut bytes[spec.offset()..spec.offset() + capacity];
            dst.fill(0);
            dst[..text.len()].copy_from_slice(text.as_bytes());
            Ok(())
        })
    }

    fn to_bytes<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyBytes>> {
        let bytes = self.inner.snapshot_bytes_checked()?;
        Ok(PyBytes::new(py, &bytes))
    }

    fn clone(&self) -> PyResult<Self> {
        let bytes = self.inner.snapshot_bytes_checked()?;
        let aligned = AlignedBytes::from_slice(&bytes)?;
        Ok(Self {
            inner: NativeStructInner::new_owned(
                Arc::clone(&self.inner.layout),
                self.inner.descriptor.clone(),
                aligned,
            ),
        })
    }

    fn copy(&self) -> PyResult<Self> {
        self.clone()
    }

    fn __copy__(&self) -> PyResult<Self> {
        self.clone()
    }

    fn release(&self) -> PyResult<()> {
        self.inner.release()
    }

    fn __enter__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<Self>> {
        {
            let borrowed = slf.borrow(py);
            borrowed.inner.with_readable_slice("enter", |_| Ok(()))?;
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
        match self.inner.release() {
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

    fn __repr__(&self) -> String {
        if self.is_released() {
            format!(
                "DynComNativeStruct({:?}, <released>)",
                self.inner.layout.name()
            )
        } else {
            format!(
                "DynComNativeStruct(name={:?}, byte_size={}, alignment={})",
                self.inner.layout.name(),
                self.inner.layout.size(),
                self.inner.layout.alignment()
            )
        }
    }
}

// ======================================================================
// PEP 3118 format generation for NativeStructLayout
// ======================================================================

fn append_padding(bytes: usize, out: &mut String) {
    match bytes {
        0 => {}
        1 => out.push('x'),
        n => {
            let _ = write!(out, "{n}x");
        }
    }
}

fn append_scalar_format(scalar: dynwinrt::com::NativeStructScalar, out: &mut String) {
    use dynwinrt::com::NativeStructScalar;
    match scalar {
        NativeStructScalar::I8 => out.push_str("<b"),
        NativeStructScalar::U8 => out.push_str("<B"),
        NativeStructScalar::I16 => out.push_str("<h"),
        NativeStructScalar::U16 => out.push_str("<H"),
        NativeStructScalar::I32 => out.push_str("<i"),
        NativeStructScalar::U32 => out.push_str("<I"),
        NativeStructScalar::I64 => out.push_str("<q"),
        NativeStructScalar::U64 => out.push_str("<Q"),
        NativeStructScalar::F32 => out.push_str("<f"),
        NativeStructScalar::F64 => out.push_str("<d"),
        NativeStructScalar::ISize => {
            #[cfg(target_pointer_width = "64")]
            out.push_str("<q");
            #[cfg(target_pointer_width = "32")]
            out.push_str("<i");
        }
        NativeStructScalar::USize => {
            #[cfg(target_pointer_width = "64")]
            out.push_str("<Q");
            #[cfg(target_pointer_width = "32")]
            out.push_str("<I");
        }
    }
}

fn append_struct_field_type_format(
    typ: &dynwinrt::com::NativeStructFieldType,
    out: &mut String,
) -> PyResult<()> {
    use dynwinrt::com::NativeStructFieldType;
    match typ {
        NativeStructFieldType::Scalar(s) => append_scalar_format(*s, out),
        NativeStructFieldType::Guid => out.push_str(GUID_PEP3118_FORMAT),
        NativeStructFieldType::Pointer => {
            #[cfg(target_pointer_width = "64")]
            out.push_str("<Q");
            #[cfg(target_pointer_width = "32")]
            out.push_str("<I");
        }
        NativeStructFieldType::Struct(nested) => append_native_struct_format(nested, out)?,
        NativeStructFieldType::Union(nested) => {
            let _ = write!(out, "({})<B", nested.size());
        }
    }
    Ok(())
}

fn is_safe_pep3118_field_name(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn append_native_struct_format(
    layout: &dynwinrt::com::NativeStructLayout,
    out: &mut String,
) -> PyResult<()> {
    let total_size = layout.size();
    if total_size == 0 {
        return Err(PyBufferError::new_err(
            "DynComNativeStructArray cannot export zero-sized struct elements via the buffer protocol",
        ));
    }
    let mut fields: Vec<&dynwinrt::com::NativeStructField> = layout.fields().iter().collect();
    fields.sort_by_key(|f| f.offset());
    out.push_str("T{");
    let mut cursor = 0usize;
    for (index, field) in fields.into_iter().enumerate() {
        let offset = field.offset();
        if offset < cursor {
            return Err(PyBufferError::new_err(
                "struct field offsets are not monotonically non-decreasing",
            ));
        }
        append_padding(offset - cursor, out);
        if field.count() > 1 {
            let _ = write!(out, "({})", field.count());
        }
        append_struct_field_type_format(field.field_type(), out)?;
        if is_safe_pep3118_field_name(field.name()) {
            let _ = write!(out, ":{}:", field.name());
        } else {
            let _ = write!(out, ":f{index}:");
        }
        let (elem_size, _) = field.field_type().size_alignment();
        let field_bytes = elem_size
            .checked_mul(field.count() as usize)
            .ok_or_else(|| PyBufferError::new_err("struct field size overflow"))?;
        cursor = offset
            .checked_add(field_bytes)
            .ok_or_else(|| PyBufferError::new_err("struct field offset overflow"))?;
    }
    if total_size < cursor {
        return Err(PyBufferError::new_err(
            "struct size is smaller than the end of its last field",
        ));
    }
    append_padding(total_size - cursor, out);
    out.push('}');
    Ok(())
}

pub(crate) fn pep3118_format_for_native_struct(
    layout: &dynwinrt::com::NativeStructLayout,
) -> PyResult<CString> {
    let mut out = String::new();
    append_native_struct_format(layout, &mut out)?;
    CString::new(out).map_err(|_| {
        PyBufferError::new_err("internal error: PEP 3118 struct format contains embedded NUL")
    })
}

// ======================================================================
// DynComNativeStructArray (with PEP 3118 buffer export)
// ======================================================================

pub(crate) struct NativeStructArrayInner {
    pub(crate) layout: Arc<dynwinrt::com::NativeStructLayout>,
    pub(crate) descriptor: String,
    pub(crate) count: usize,
    state: Mutex<Option<AlignedBytes>>,
    buffer_exports: Arc<AtomicUsize>,
    /// Atomic RW invocation lease: 0 = idle, > 0 = shared read, -1 = exclusive write.
    lease: AtomicIsize,
}

// Safety: `state` Mutex + `buffer_exports` + `lease` synchronize all reads,
// writes, buffer exports, native invocations, and teardown across threads.
unsafe impl Send for NativeStructArrayInner {}
unsafe impl Sync for NativeStructArrayInner {}

pub(crate) struct NativeStructArrayLease {
    inner: Arc<NativeStructArrayInner>,
    exclusive: bool,
}

impl Drop for NativeStructArrayLease {
    fn drop(&mut self) {
        if self.exclusive {
            self.inner.lease.store(0, Ordering::Release);
        } else {
            self.inner.lease.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

fn released_struct_array_err(name: &str) -> PyErr {
    PyRuntimeError::new_err(format!(
        "This DynComNativeStructArray (`{name}`) has been released and can no longer be used."
    ))
}

fn validate_struct_element_bytes(
    layout: &Arc<dynwinrt::com::NativeStructLayout>,
    bytes: &[u8],
) -> PyResult<()> {
    if !layout.size_field_offsets().is_empty() {
        dynwinrt::com::NativeStructValue::new(Arc::clone(layout), bytes.to_vec())
            .map_err(map_dynwinrt_error)?;
    }
    Ok(())
}

impl NativeStructArrayInner {
    fn lock_state(&self) -> PyResult<MutexGuard<'_, Option<AlignedBytes>>> {
        self.state
            .lock()
            .map_err(|_| PyRuntimeError::new_err("DynComNativeStructArray state is poisoned"))
    }

    fn is_released(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_none()
    }

    fn active_buffer_exports(&self) -> usize {
        self.buffer_exports.load(Ordering::Acquire)
    }

    fn ensure_no_buffer_exports(&self, action: &str) -> PyResult<()> {
        let count = self.active_buffer_exports();
        if count > 0 {
            return Err(PyBufferError::new_err(format!(
                "Cannot {action} DynComNativeStructArray `{}` while {count} exported memoryview(s) are still active; release all memoryviews and retry",
                self.layout.name()
            )));
        }
        Ok(())
    }

    fn ensure_readable(&self, action: &str) -> PyResult<()> {
        if self.lease.load(Ordering::Acquire) < 0 {
            return Err(PyRuntimeError::new_err(format!(
                "Cannot {action} DynComNativeStructArray `{}` while it is exclusively leased by an in-flight native COM invocation",
                self.layout.name()
            )));
        }
        Ok(())
    }

    fn ensure_writable(&self, action: &str) -> PyResult<()> {
        self.ensure_no_buffer_exports(action)?;
        if self.lease.load(Ordering::Acquire) != 0 {
            return Err(PyRuntimeError::new_err(format!(
                "Cannot {action} DynComNativeStructArray `{}` while a native COM invocation is in flight",
                self.layout.name()
            )));
        }
        Ok(())
    }

    pub(crate) fn acquire_shared_input(
        self: &Arc<Self>,
    ) -> PyResult<(dynwinrt::com::ComBufferValue, NativeStructArrayLease)> {
        let guard = self.lock_state()?;
        let storage = guard
            .as_ref()
            .ok_or_else(|| released_struct_array_err(self.layout.name()))?;
        let mut current = self.lease.load(Ordering::Acquire);
        loop {
            if current < 0 {
                return Err(PyRuntimeError::new_err(format!(
                    "DynComNativeStructArray `{}` is exclusively leased by an in-flight native COM invocation",
                    self.layout.name()
                )));
            }
            let next = current.checked_add(1).ok_or_else(|| {
                PyRuntimeError::new_err("DynComNativeStructArray invocation lease counter overflow")
            })?;
            match self.lease.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(observed) => current = observed,
            }
        }
        let pin = NativeStructArrayLease {
            inner: Arc::clone(self),
            exclusive: false,
        };
        if !self.layout.size_field_offsets().is_empty() {
            for chunk in storage.as_slice().chunks_exact(self.layout.size()) {
                validate_struct_element_bytes(&self.layout, chunk)?;
            }
        }
        let buffer = dynwinrt::com::ComBufferValue::native_struct_input(
            storage.as_slice().to_vec(),
            &self.layout,
        )
        .map_err(map_dynwinrt_error)?;
        Ok((buffer, pin))
    }

    pub(crate) fn acquire_exclusive_pointer(
        self: &Arc<Self>,
    ) -> PyResult<(*mut c_void, NativeStructArrayLease)> {
        let mut guard = self.lock_state()?;
        let storage = guard
            .as_mut()
            .ok_or_else(|| released_struct_array_err(self.layout.name()))?;
        self.ensure_no_buffer_exports("exclusively invoke on")?;
        if self
            .lease
            .compare_exchange(0, -1, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(PyRuntimeError::new_err(format!(
                "Cannot exclusively borrow DynComNativeStructArray `{}` concurrently or alias it twice in the same COM invocation",
                self.layout.name()
            )));
        }
        let pin = NativeStructArrayLease {
            inner: Arc::clone(self),
            exclusive: true,
        };
        // Re-check exports after publishing the exclusive lease under the lock.
        if self.active_buffer_exports() > 0 {
            return Err(PyBufferError::new_err(format!(
                "Cannot exclusively invoke on DynComNativeStructArray `{}` while an exported memoryview is active",
                self.layout.name()
            )));
        }
        if !self.layout.size_field_offsets().is_empty() {
            for chunk in storage.as_slice().chunks_exact(self.layout.size()) {
                validate_struct_element_bytes(&self.layout, chunk)?;
            }
        }
        let ptr = storage.as_mut_ptr().cast::<c_void>();
        Ok((ptr, pin))
    }

    pub(crate) fn release(&self) -> PyResult<()> {
        let mut guard = self.lock_state()?;
        if guard.is_none() {
            return Ok(());
        }
        self.ensure_writable("release")?;
        drop(guard.take());
        Ok(())
    }

    fn reserve_buffer_export(self: &Arc<Self>) -> PyResult<(*mut c_void, usize, Arc<AtomicUsize>)> {
        let guard = self.lock_state()?;
        let storage = guard
            .as_ref()
            .ok_or_else(|| PyBufferError::new_err("DynComNativeStructArray has been released"))?;
        if self.lease.load(Ordering::Acquire) < 0 {
            return Err(PyBufferError::new_err(format!(
                "Cannot export memoryview of DynComNativeStructArray `{}` while an exclusive native COM invocation is in flight",
                self.layout.name()
            )));
        }
        self.buffer_exports.fetch_add(1, Ordering::AcqRel);
        if self.lease.load(Ordering::Acquire) < 0 {
            self.buffer_exports.fetch_sub(1, Ordering::Release);
            return Err(PyBufferError::new_err(format!(
                "Cannot export memoryview of DynComNativeStructArray `{}` while an exclusive native COM invocation is in flight",
                self.layout.name()
            )));
        }
        Ok((
            storage.as_ptr().cast_mut().cast::<c_void>(),
            storage.byte_len(),
            Arc::clone(&self.buffer_exports),
        ))
    }
}

struct ExportedStructArrayBuffer {
    _inner: Arc<NativeStructArrayInner>,
    exports: Arc<AtomicUsize>,
    format: CString,
    shape: ffi::Py_ssize_t,
    stride: ffi::Py_ssize_t,
}

struct ExportReserveGuard(Option<Arc<AtomicUsize>>);

impl Drop for ExportReserveGuard {
    fn drop(&mut self) {
        if let Some(exports) = self.0.take() {
            exports.fetch_sub(1, Ordering::Release);
        }
    }
}

#[pyclass(frozen, module = "dynwinrt.com")]
pub struct DynComNativeStructArray {
    pub(crate) inner: Arc<NativeStructArrayInner>,
}

impl DynComNativeStructArray {
    pub(crate) fn from_layout_and_bytes(
        layout: Arc<dynwinrt::com::NativeStructLayout>,
        descriptor: String,
        bytes: &[u8],
    ) -> PyResult<Self> {
        let elem_size = layout.size();
        if !bytes.len().is_multiple_of(elem_size) {
            return Err(PyValueError::new_err(format!(
                "Byte length {} is not a multiple of `{}` element size {elem_size}",
                bytes.len(),
                layout.name()
            )));
        }
        let count = bytes.len() / elem_size;
        for chunk in bytes.chunks_exact(elem_size) {
            dynwinrt::com::NativeStructValue::new(Arc::clone(&layout), chunk.to_vec())
                .map_err(map_dynwinrt_error)?;
        }
        let aligned = AlignedBytes::from_slice(bytes)?;
        Ok(Self {
            inner: Arc::new(NativeStructArrayInner {
                layout,
                descriptor,
                count,
                state: Mutex::new(Some(aligned)),
                buffer_exports: Arc::new(AtomicUsize::new(0)),
                lease: AtomicIsize::new(0),
            }),
        })
    }
}

#[pymethods]
impl DynComNativeStructArray {
    #[new]
    #[pyo3(signature = (descriptor, count))]
    fn new(descriptor: &Bound<'_, PyAny>, count: &Bound<'_, PyAny>) -> PyResult<Self> {
        let (canonical, layout) = parse_native_struct_descriptor(descriptor)?;
        let count = parse_usize(count, "count")?;
        let elem_size = layout.size();
        let total_bytes = count.checked_mul(elem_size).ok_or_else(|| {
            PyOverflowError::new_err("DynComNativeStructArray byte length overflow")
        })?;
        let mut aligned = AlignedBytes::zeroed(total_bytes)?;
        if count > 0 && !layout.size_field_offsets().is_empty() {
            let zeroed = dynwinrt::com::NativeStructValue::try_zeroed(Arc::clone(&layout))
                .map_err(map_dynwinrt_error)?;
            for chunk in aligned.as_mut_slice().chunks_exact_mut(elem_size) {
                chunk.copy_from_slice(zeroed.bytes());
            }
        }
        Ok(Self {
            inner: Arc::new(NativeStructArrayInner {
                layout,
                descriptor: canonical,
                count,
                state: Mutex::new(Some(aligned)),
                buffer_exports: Arc::new(AtomicUsize::new(0)),
                lease: AtomicIsize::new(0),
            }),
        })
    }

    #[staticmethod]
    fn zeroed(descriptor: &Bound<'_, PyAny>, count: &Bound<'_, PyAny>) -> PyResult<Self> {
        Self::new(descriptor, count)
    }

    #[staticmethod]
    fn from_bytes(descriptor: &Bound<'_, PyAny>, data: &Bound<'_, PyAny>) -> PyResult<Self> {
        let (canonical, layout) = parse_native_struct_descriptor(descriptor)?;
        let bytes = snapshot_bytes_like(data, "DynComNativeStructArray.from_bytes()")?;
        Self::from_layout_and_bytes(layout, canonical, &bytes)
    }

    #[staticmethod]
    fn from_structs(descriptor: &Bound<'_, PyAny>, items: &Bound<'_, PyAny>) -> PyResult<Self> {
        let (canonical, layout) = parse_native_struct_descriptor(descriptor)?;
        let seq = items.cast::<PySequence>().map_err(|_| {
            PyTypeError::new_err("from_structs() requires a sequence of DynComNativeStruct")
        })?;
        let count = seq.len()?;
        let elem_size = layout.size();
        let total_bytes = count.checked_mul(elem_size).ok_or_else(|| {
            PyOverflowError::new_err("DynComNativeStructArray byte length overflow")
        })?;
        let mut aligned = AlignedBytes::zeroed(total_bytes)?;
        for index in 0..count {
            let item = seq.get_item(index)?;
            let elem = item.cast::<DynComNativeStruct>().map_err(|_| {
                PyTypeError::new_err(format!(
                    "from_structs() element {index} must be a DynComNativeStruct"
                ))
            })?;
            if elem.get().inner.layout != layout {
                return Err(PyTypeError::new_err(format!(
                    "from_structs() element {index} layout mismatch: expected `{}`, got `{}`",
                    layout.name(),
                    elem.get().inner.layout.name()
                )));
            }
            let src = elem.get().inner.snapshot_bytes_checked()?;
            validate_struct_element_bytes(&layout, &src)?;
            aligned.as_mut_slice()[index * elem_size..(index + 1) * elem_size]
                .copy_from_slice(&src);
        }
        Ok(Self {
            inner: Arc::new(NativeStructArrayInner {
                layout,
                descriptor: canonical,
                count,
                state: Mutex::new(Some(aligned)),
                buffer_exports: Arc::new(AtomicUsize::new(0)),
                lease: AtomicIsize::new(0),
            }),
        })
    }

    #[getter]
    fn name(&self) -> &str {
        self.inner.layout.name()
    }

    #[getter]
    fn element_size(&self) -> usize {
        self.inner.layout.size()
    }

    #[getter]
    fn alignment(&self) -> usize {
        self.inner.layout.alignment()
    }

    #[getter]
    fn byte_size(&self) -> usize {
        self.inner.count * self.inner.layout.size()
    }

    #[getter]
    fn descriptor(&self) -> &str {
        &self.inner.descriptor
    }

    #[getter]
    fn is_released(&self) -> bool {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_none()
    }

    #[getter]
    fn active_buffer_exports(&self) -> usize {
        self.inner.active_buffer_exports()
    }

    fn assert_layout(&self, descriptor: &Bound<'_, PyAny>) -> PyResult<()> {
        let expected = resolve_native_struct_layout(descriptor)?;
        if Arc::ptr_eq(&self.inner.layout, &expected) || self.inner.layout == expected {
            return Ok(());
        }
        Err(PyTypeError::new_err(format!(
            "Native struct array layout mismatch: expected `{}`, received `{}`",
            expected.name(),
            self.inner.layout.name()
        )))
    }

    fn __len__(&self) -> PyResult<usize> {
        let guard = self.inner.lock_state()?;
        if guard.is_none() {
            return Err(released_struct_array_err(self.inner.layout.name()));
        }
        Ok(self.inner.count)
    }

    fn get(&self, index: &Bound<'_, PyAny>) -> PyResult<DynComNativeStruct> {
        let idx = extract_index(index, "index")?.extract::<isize>()?;
        let start = {
            let guard = self.inner.lock_state()?;
            if guard.is_none() {
                return Err(released_struct_array_err(self.inner.layout.name()));
            }
            self.inner.ensure_readable("read")?;
            let len = self.inner.count as isize;
            let normalized = if idx < 0 { idx + len } else { idx };
            if normalized < 0 || normalized >= len {
                return Err(PyIndexError::new_err(format!(
                    "DynComNativeStructArray index {idx} out of range (len {})",
                    self.inner.count
                )));
            }
            let elem_size = self.inner.layout.size();
            (normalized as usize) * elem_size
        };
        Ok(DynComNativeStruct::subview_of_array(&self.inner, start))
    }

    fn set(&self, index: &Bound<'_, PyAny>, value: &DynComNativeStruct) -> PyResult<()> {
        let idx = extract_index(index, "index")?.extract::<isize>()?;
        if value.inner.layout != self.inner.layout {
            return Err(PyTypeError::new_err(format!(
                "DynComNativeStructArray element layout mismatch: expected `{}`, got `{}`",
                self.inner.layout.name(),
                value.inner.layout.name()
            )));
        }
        let src = value.inner.snapshot_bytes_checked()?;
        validate_struct_element_bytes(&self.inner.layout, &src)?;
        let mut guard = self.inner.lock_state()?;
        let storage = guard
            .as_mut()
            .ok_or_else(|| released_struct_array_err(self.inner.layout.name()))?;
        self.inner.ensure_writable("mutate")?;
        let len = self.inner.count as isize;
        let normalized = if idx < 0 { idx + len } else { idx };
        if normalized < 0 || normalized >= len {
            return Err(PyIndexError::new_err(format!(
                "DynComNativeStructArray index {idx} out of range (len {})",
                self.inner.count
            )));
        }
        let elem_size = self.inner.layout.size();
        let start = (normalized as usize) * elem_size;
        storage.as_mut_slice()[start..start + elem_size].copy_from_slice(&src);
        Ok(())
    }

    fn __getitem__(&self, index: &Bound<'_, PyAny>) -> PyResult<DynComNativeStruct> {
        self.get(index)
    }

    fn __setitem__(&self, index: &Bound<'_, PyAny>, value: &DynComNativeStruct) -> PyResult<()> {
        self.set(index, value)
    }

    fn to_bytes<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyBytes>> {
        let guard = self.inner.lock_state()?;
        let storage = guard
            .as_ref()
            .ok_or_else(|| released_struct_array_err(self.inner.layout.name()))?;
        self.inner.ensure_readable("read")?;
        Ok(PyBytes::new(py, storage.as_slice()))
    }

    fn clone(&self) -> PyResult<Self> {
        let bytes = {
            let guard = self.inner.lock_state()?;
            let storage = guard
                .as_ref()
                .ok_or_else(|| released_struct_array_err(self.inner.layout.name()))?;
            self.inner.ensure_readable("clone")?;
            storage.as_slice().to_vec()
        };
        let aligned = AlignedBytes::from_slice(&bytes)?;
        Ok(Self {
            inner: Arc::new(NativeStructArrayInner {
                layout: Arc::clone(&self.inner.layout),
                descriptor: self.inner.descriptor.clone(),
                count: self.inner.count,
                state: Mutex::new(Some(aligned)),
                buffer_exports: Arc::new(AtomicUsize::new(0)),
                lease: AtomicIsize::new(0),
            }),
        })
    }

    fn copy(&self) -> PyResult<Self> {
        self.clone()
    }

    fn __copy__(&self) -> PyResult<Self> {
        self.clone()
    }

    unsafe fn __getbuffer__(
        slf: Bound<'_, Self>,
        view: *mut ffi::Py_buffer,
        flags: c_int,
    ) -> PyResult<()> {
        if view.is_null() {
            return Err(PyBufferError::new_err("null Py_buffer pointer"));
        }
        unsafe {
            (*view).obj = std::ptr::null_mut();
            (*view).internal = std::ptr::null_mut();
        }
        if (flags & ffi::PyBUF_WRITABLE) != 0 {
            return Err(PyBufferError::new_err(
                "DynComNativeStructArray buffer is read-only; writable views are not supported",
            ));
        }

        let inner = Arc::clone(&slf.get().inner);
        let (buf_ptr, total_bytes, exports) = inner.reserve_buffer_export()?;
        let mut reserve = ExportReserveGuard(Some(exports));

        let format = pep3118_format_for_native_struct(&inner.layout)?;
        let itemsize = ffi::Py_ssize_t::try_from(inner.layout.size()).map_err(|_| {
            PyBufferError::new_err("DynComNativeStructArray element size exceeds Py_ssize_t")
        })?;
        let shape = ffi::Py_ssize_t::try_from(inner.count).map_err(|_| {
            PyBufferError::new_err("DynComNativeStructArray length exceeds Py_ssize_t")
        })?;
        let byte_len = ffi::Py_ssize_t::try_from(total_bytes).map_err(|_| {
            PyBufferError::new_err("DynComNativeStructArray byte length exceeds Py_ssize_t")
        })?;

        let exports = reserve.0.take().expect("buffer export reserved");
        let exported = Box::new(ExportedStructArrayBuffer {
            _inner: inner,
            exports,
            format,
            shape,
            stride: itemsize,
        });
        let raw = Box::into_raw(exported);

        let shape_ptr = if (flags & ffi::PyBUF_ND) == ffi::PyBUF_ND {
            unsafe { std::ptr::addr_of_mut!((*raw).shape) }
        } else {
            std::ptr::null_mut()
        };
        let strides_ptr = if (flags & ffi::PyBUF_STRIDES) == ffi::PyBUF_STRIDES {
            unsafe { std::ptr::addr_of_mut!((*raw).stride) }
        } else {
            std::ptr::null_mut()
        };
        let format_ptr = if (flags & ffi::PyBUF_FORMAT) == ffi::PyBUF_FORMAT {
            unsafe { (*raw).format.as_ptr().cast_mut() }
        } else {
            std::ptr::null_mut()
        };

        unsafe {
            let exporter = slf.as_ptr();
            ffi::Py_INCREF(exporter);
            (*view).buf = buf_ptr;
            (*view).obj = exporter;
            (*view).len = byte_len;
            (*view).itemsize = itemsize;
            (*view).readonly = 1;
            (*view).ndim = 1;
            (*view).format = format_ptr;
            (*view).shape = shape_ptr;
            (*view).strides = strides_ptr;
            (*view).suboffsets = std::ptr::null_mut();
            (*view).internal = raw.cast::<c_void>();
        }
        Ok(())
    }

    unsafe fn __releasebuffer__(&self, view: *mut ffi::Py_buffer) {
        if view.is_null() {
            return;
        }
        let internal = unsafe { (*view).internal };
        if internal.is_null() {
            return;
        }
        unsafe {
            (*view).internal = std::ptr::null_mut();
            (*view).shape = std::ptr::null_mut();
            (*view).strides = std::ptr::null_mut();
            (*view).format = std::ptr::null_mut();
        }
        let exported = unsafe { Box::from_raw(internal.cast::<ExportedStructArrayBuffer>()) };
        exported.exports.fetch_sub(1, Ordering::Release);
        drop(exported);
    }

    fn release(&self) -> PyResult<()> {
        self.inner.release()
    }

    fn __enter__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<Self>> {
        {
            let borrowed = slf.borrow(py);
            let guard = borrowed.inner.lock_state()?;
            if guard.is_none() {
                return Err(released_struct_array_err(borrowed.inner.layout.name()));
            }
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
        match self.inner.release() {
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

    fn __repr__(&self) -> String {
        if self.is_released() {
            format!(
                "DynComNativeStructArray({:?}, <released>)",
                self.inner.layout.name()
            )
        } else {
            format!(
                "DynComNativeStructArray(name={:?}, len={}, element_size={})",
                self.inner.layout.name(),
                self.inner.count,
                self.inner.layout.size()
            )
        }
    }
}

// ======================================================================
// DynComNativeUnion
// ======================================================================

struct NativeUnionState {
    active_field: Option<String>,
    bytes: AlignedBytes,
}

pub(crate) struct NativeUnionInner {
    pub(crate) layout: Arc<dynwinrt::com::NativeUnionLayout>,
    pub(crate) descriptor: String,
    state: Mutex<Option<NativeUnionState>>,
    lease: AtomicIsize,
}

// Safety: `state` Mutex + atomic RW invocation lease synchronize all access.
unsafe impl Send for NativeUnionInner {}
unsafe impl Sync for NativeUnionInner {}

pub(crate) struct NativeUnionLease {
    inner: Arc<NativeUnionInner>,
    exclusive: bool,
}

impl Drop for NativeUnionLease {
    fn drop(&mut self) {
        if self.exclusive {
            self.inner.lease.store(0, Ordering::Release);
        } else {
            self.inner.lease.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

fn released_union_err(name: &str) -> PyErr {
    PyRuntimeError::new_err(format!(
        "This DynComNativeUnion (`{name}`) has been released and can no longer be used."
    ))
}

impl NativeUnionInner {
    fn lock_state(&self) -> PyResult<MutexGuard<'_, Option<NativeUnionState>>> {
        self.state
            .lock()
            .map_err(|_| PyRuntimeError::new_err("DynComNativeUnion state is poisoned"))
    }

    fn ensure_readable(&self, op: &str) -> PyResult<()> {
        if self.lease.load(Ordering::Acquire) < 0 {
            return Err(PyRuntimeError::new_err(format!(
                "Cannot {op} DynComNativeUnion `{}` while it is exclusively leased by an in-flight native COM invocation",
                self.layout.name()
            )));
        }
        Ok(())
    }

    fn ensure_writable(&self, op: &str) -> PyResult<()> {
        if self.lease.load(Ordering::Acquire) != 0 {
            return Err(PyRuntimeError::new_err(format!(
                "Cannot {op} DynComNativeUnion `{}` while a native COM invocation is in flight",
                self.layout.name()
            )));
        }
        Ok(())
    }

    pub(crate) fn snapshot_bytes_checked(&self) -> PyResult<Vec<u8>> {
        let guard = self.lock_state()?;
        let state = guard
            .as_ref()
            .ok_or_else(|| released_union_err(self.layout.name()))?;
        self.ensure_readable("read")?;
        Ok(state.bytes.as_slice().to_vec())
    }

    pub(crate) fn acquire_lease(
        self: &Arc<Self>,
        exclusive: bool,
    ) -> PyResult<(dynwinrt::com::NativeUnionValue, NativeUnionLease)> {
        let guard = self.lock_state()?;
        let state = guard
            .as_ref()
            .ok_or_else(|| released_union_err(self.layout.name()))?;
        if exclusive {
            if self
                .lease
                .compare_exchange(0, -1, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                return Err(PyRuntimeError::new_err(format!(
                    "Cannot exclusively borrow DynComNativeUnion `{}` concurrently or alias it twice in the same COM invocation",
                    self.layout.name()
                )));
            }
        } else {
            let mut current = self.lease.load(Ordering::Acquire);
            loop {
                if current < 0 {
                    return Err(PyRuntimeError::new_err(format!(
                        "DynComNativeUnion `{}` is exclusively leased by an in-flight native COM invocation",
                        self.layout.name()
                    )));
                }
                let next = current.checked_add(1).ok_or_else(|| {
                    PyRuntimeError::new_err("DynComNativeUnion invocation lease counter overflow")
                })?;
                match self.lease.compare_exchange_weak(
                    current,
                    next,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => break,
                    Err(observed) => current = observed,
                }
            }
        }
        let pin = NativeUnionLease {
            inner: Arc::clone(self),
            exclusive,
        };
        let value = match &state.active_field {
            Some(field) => dynwinrt::com::NativeUnionValue::new(
                Arc::clone(&self.layout),
                field.clone(),
                state.bytes.as_slice().to_vec(),
            )
            .map_err(map_dynwinrt_error)?,
            None => dynwinrt::com::NativeUnionValue::from_returned_bytes(
                Arc::clone(&self.layout),
                state.bytes.as_slice().to_vec(),
            )
            .map_err(map_dynwinrt_error)?,
        };
        Ok((value, pin))
    }

    pub(crate) fn release(&self) -> PyResult<()> {
        let mut guard = self.lock_state()?;
        if guard.is_none() {
            return Ok(());
        }
        self.ensure_writable("release")?;
        drop(guard.take());
        Ok(())
    }
}

#[pyclass(frozen, module = "dynwinrt.com")]
pub struct DynComNativeUnion {
    pub(crate) inner: Arc<NativeUnionInner>,
}

impl DynComNativeUnion {
    pub(crate) fn from_layout_and_bytes(
        layout: Arc<dynwinrt::com::NativeUnionLayout>,
        descriptor: String,
        active_field: Option<String>,
        bytes: &[u8],
    ) -> PyResult<Self> {
        let validated = match active_field {
            Some(field) => {
                dynwinrt::com::NativeUnionValue::new(Arc::clone(&layout), field, bytes.to_vec())
                    .map_err(map_dynwinrt_error)?
            }
            None => dynwinrt::com::NativeUnionValue::from_returned_bytes(
                Arc::clone(&layout),
                bytes.to_vec(),
            )
            .map_err(map_dynwinrt_error)?,
        };
        let aligned = AlignedBytes::from_slice(validated.bytes())?;
        Ok(Self {
            inner: Arc::new(NativeUnionInner {
                layout,
                descriptor,
                state: Mutex::new(Some(NativeUnionState {
                    active_field: validated.active_field().map(str::to_owned),
                    bytes: aligned,
                })),
                lease: AtomicIsize::new(0),
            }),
        })
    }

    pub(crate) fn from_core_value(value: dynwinrt::com::NativeUnionValue) -> PyResult<Self> {
        let layout = Arc::clone(value.layout());
        let descriptor = serialize_union_layout_descriptor(&layout);
        let aligned = AlignedBytes::from_slice(value.bytes())?;
        Ok(Self {
            inner: Arc::new(NativeUnionInner {
                layout,
                descriptor,
                state: Mutex::new(Some(NativeUnionState {
                    active_field: value.active_field().map(str::to_owned),
                    bytes: aligned,
                })),
                lease: AtomicIsize::new(0),
            }),
        })
    }
}

#[pymethods]
impl DynComNativeUnion {
    #[new]
    #[pyo3(signature = (descriptor, active_field, data=None))]
    fn new(
        descriptor: &Bound<'_, PyAny>,
        active_field: String,
        data: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let (canonical, layout) = parse_native_union_descriptor(descriptor)?;
        let validated = match data {
            None => dynwinrt::com::NativeUnionValue::zeroed(Arc::clone(&layout), active_field)
                .map_err(map_dynwinrt_error)?,
            Some(buf) => {
                let bytes = snapshot_bytes_like(buf, "DynComNativeUnion()")?;
                dynwinrt::com::NativeUnionValue::new(Arc::clone(&layout), active_field, bytes)
                    .map_err(map_dynwinrt_error)?
            }
        };
        let aligned = AlignedBytes::from_slice(validated.bytes())?;
        Ok(Self {
            inner: Arc::new(NativeUnionInner {
                layout,
                descriptor: canonical,
                state: Mutex::new(Some(NativeUnionState {
                    active_field: validated.active_field().map(str::to_owned),
                    bytes: aligned,
                })),
                lease: AtomicIsize::new(0),
            }),
        })
    }

    #[staticmethod]
    fn zeroed(descriptor: &Bound<'_, PyAny>, active_field: String) -> PyResult<Self> {
        Self::new(descriptor, active_field, None)
    }

    #[staticmethod]
    fn from_bytes(
        descriptor: &Bound<'_, PyAny>,
        active_field: String,
        data: &Bound<'_, PyAny>,
    ) -> PyResult<Self> {
        Self::new(descriptor, active_field, Some(data))
    }

    #[getter]
    fn name(&self) -> &str {
        self.inner.layout.name()
    }

    #[getter]
    fn active_field(&self) -> PyResult<Option<String>> {
        let guard = self.inner.lock_state()?;
        let state = guard
            .as_ref()
            .ok_or_else(|| released_union_err(self.inner.layout.name()))?;
        self.inner.ensure_readable("inspect")?;
        Ok(state.active_field.clone())
    }

    #[getter]
    fn byte_size(&self) -> usize {
        self.inner.layout.size()
    }

    #[getter]
    fn alignment(&self) -> usize {
        self.inner.layout.alignment()
    }

    #[getter]
    fn field_names<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, self.inner.layout.fields().iter().map(|f| f.name()))
    }

    #[getter]
    fn descriptor(&self) -> &str {
        &self.inner.descriptor
    }

    #[getter]
    fn is_released(&self) -> bool {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_none()
    }

    fn assert_layout(&self, descriptor: &Bound<'_, PyAny>) -> PyResult<()> {
        let expected = resolve_native_union_layout(descriptor)?;
        if Arc::ptr_eq(&self.inner.layout, &expected) || self.inner.layout == expected {
            return Ok(());
        }
        Err(PyTypeError::new_err(format!(
            "Native union layout mismatch: expected `{}`, received `{}`",
            expected.name(),
            self.inner.layout.name()
        )))
    }

    #[pyo3(signature = (field=None, *, require_active=false))]
    fn get_field(
        &self,
        py: Python<'_>,
        field: Option<&str>,
        require_active: bool,
    ) -> PyResult<Py<PyAny>> {
        let (target_name, snapshot) = {
            let guard = self.inner.lock_state()?;
            let state = guard
                .as_ref()
                .ok_or_else(|| released_union_err(self.inner.layout.name()))?;
            self.inner.ensure_readable("read")?;
            let target_name = match field {
                Some(name) => {
                    if require_active {
                        let active = state.active_field.as_deref().ok_or_else(|| {
                            PyValueError::new_err(format!(
                                "DynComNativeUnion `{}` has no known active_field; cannot read `{name}`",
                                self.inner.layout.name()
                            ))
                        })?;
                        if active != name {
                            return Err(PyValueError::new_err(format!(
                                "DynComNativeUnion `{}` active_field is `{active}`, not `{name}`",
                                self.inner.layout.name()
                            )));
                        }
                    }
                    name.to_owned()
                }
                None => state.active_field.clone().ok_or_else(|| {
                    PyValueError::new_err(format!(
                        "DynComNativeUnion `{}` has no known active_field; pass an explicit field name to get_field()",
                        self.inner.layout.name()
                    ))
                })?,
            };
            (target_name, state.bytes.as_slice().to_vec())
        };
        let spec = self
            .inner
            .layout
            .fields()
            .iter()
            .find(|f| f.name() == target_name)
            .ok_or_else(|| {
                PyKeyError::new_err(format!(
                    "Native union `{}` has no field `{target_name}`",
                    self.inner.layout.name()
                ))
            })?;
        let synthetic = dynwinrt::com::NativeStructField::new(
            spec.name(),
            0,
            spec.count(),
            union_type_as_struct_type(spec.field_type()),
        )
        .map_err(map_dynwinrt_error)?;
        read_struct_field_value(py, None, &synthetic, &snapshot)
    }

    fn set_field(&self, field: &str, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let spec = self
            .inner
            .layout
            .fields()
            .iter()
            .find(|f| f.name() == field)
            .ok_or_else(|| {
                PyKeyError::new_err(format!(
                    "Native union `{}` has no field `{field}`",
                    self.inner.layout.name()
                ))
            })?;
        let synthetic = dynwinrt::com::NativeStructField::new(
            spec.name(),
            0,
            spec.count(),
            union_type_as_struct_type(spec.field_type()),
        )
        .map_err(map_dynwinrt_error)?;
        // Stage into zeroed bytes outside the mutex so invalid input or
        // reentrant Python coercions never deadlock or corrupt the union.
        let field_bytes = stage_struct_field_value(&synthetic, value)?;
        let mut staged = vec![0u8; self.inner.layout.size()];
        staged[..field_bytes.len()].copy_from_slice(&field_bytes);
        let mut guard = self.inner.lock_state()?;
        let state = guard
            .as_mut()
            .ok_or_else(|| released_union_err(self.inner.layout.name()))?;
        self.inner.ensure_writable("write")?;
        state.bytes.as_mut_slice().copy_from_slice(&staged);
        state.active_field = Some(field.to_owned());
        Ok(())
    }

    fn to_bytes<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyBytes>> {
        let guard = self.inner.lock_state()?;
        let state = guard
            .as_ref()
            .ok_or_else(|| released_union_err(self.inner.layout.name()))?;
        self.inner.ensure_readable("read")?;
        Ok(PyBytes::new(py, state.bytes.as_slice()))
    }

    fn clone(&self) -> PyResult<Self> {
        let (active_field, bytes) = {
            let guard = self.inner.lock_state()?;
            let state = guard
                .as_ref()
                .ok_or_else(|| released_union_err(self.inner.layout.name()))?;
            self.inner.ensure_readable("clone")?;
            (state.active_field.clone(), state.bytes.as_slice().to_vec())
        };
        let aligned = AlignedBytes::from_slice(&bytes)?;
        Ok(Self {
            inner: Arc::new(NativeUnionInner {
                layout: Arc::clone(&self.inner.layout),
                descriptor: self.inner.descriptor.clone(),
                state: Mutex::new(Some(NativeUnionState {
                    active_field,
                    bytes: aligned,
                })),
                lease: AtomicIsize::new(0),
            }),
        })
    }

    fn copy(&self) -> PyResult<Self> {
        self.clone()
    }

    fn __copy__(&self) -> PyResult<Self> {
        self.clone()
    }

    fn release(&self) -> PyResult<()> {
        self.inner.release()
    }

    fn __enter__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<Self>> {
        {
            let borrowed = slf.borrow(py);
            let guard = borrowed.inner.lock_state()?;
            if guard.is_none() {
                return Err(released_union_err(borrowed.inner.layout.name()));
            }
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
        match self.inner.release() {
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

    fn __repr__(&self) -> String {
        if self.is_released() {
            format!(
                "DynComNativeUnion({:?}, <released>)",
                self.inner.layout.name()
            )
        } else {
            format!(
                "DynComNativeUnion(name={:?}, byte_size={}, alignment={})",
                self.inner.layout.name(),
                self.inner.layout.size(),
                self.inner.layout.alignment()
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_DESC: &str = r#"{"name":"Test.SamplePod","x86":{"size":24,"alignment":4,"fields":[{"name":"tag","offset":0,"count":1,"type":{"kind":"u8"}},{"name":"value","offset":4,"count":1,"type":{"kind":"u32"}},{"name":"id","offset":8,"count":1,"type":{"kind":"guid"}}]},"x64":{"size":24,"alignment":4,"fields":[{"name":"tag","offset":0,"count":1,"type":{"kind":"u8"}},{"name":"value","offset":4,"count":1,"type":{"kind":"u32"}},{"name":"id","offset":8,"count":1,"type":{"kind":"guid"}}]},"arm64":{"size":24,"alignment":4,"fields":[{"name":"tag","offset":0,"count":1,"type":{"kind":"u8"}},{"name":"value","offset":4,"count":1,"type":{"kind":"u32"}},{"name":"id","offset":8,"count":1,"type":{"kind":"guid"}}]}}"#;

    #[test]
    fn native_struct_array_pep3118_format_and_exclusive_lease_handshake() {
        Python::initialize();
        Python::attach(|py| {
            let desc = PyString::new(py, SAMPLE_DESC);
            let (_, layout) = parse_native_struct_descriptor(desc.as_any()).expect("parse");
            let fmt = pep3118_format_for_native_struct(&layout).expect("pep3118 format");
            assert_eq!(
                fmt.to_str().unwrap(),
                "T{<B:tag:3x<I:value:T{<I:data1:<H:data2:<H:data3:(8)<B:data4:}:id:}"
            );

            let count = pyo3::types::PyInt::new(py, 3usize);
            let arr = DynComNativeStructArray::new(desc.as_any(), count.as_any()).expect("new");

            // Active PEP 3118 buffer export must block release() and exclusive pointer lease.
            let (_ptr, byte_len, exports) = arr.inner.reserve_buffer_export().expect("reserve");
            assert_eq!(byte_len, 72);
            assert!(
                arr.inner
                    .release()
                    .unwrap_err()
                    .is_instance_of::<PyBufferError>(py)
            );
            assert!(
                arr.inner
                    .acquire_exclusive_pointer()
                    .err()
                    .expect("exclusive pointer must fail while exported")
                    .is_instance_of::<PyBufferError>(py)
            );

            // Releasing the export allows exclusive pointer lease, which in turn blocks export & release.
            exports.fetch_sub(1, Ordering::Release);
            let (_raw, lease) = arr
                .inner
                .acquire_exclusive_pointer()
                .expect("exclusive pointer after export release");
            assert!(
                arr.inner
                    .reserve_buffer_export()
                    .unwrap_err()
                    .is_instance_of::<PyBufferError>(py)
            );
            assert!(
                arr.inner
                    .release()
                    .unwrap_err()
                    .is_instance_of::<PyRuntimeError>(py)
            );

            drop(lease);
            arr.inner.release().expect("release once idle");
            assert!(arr.is_released());
        });
    }

    const SIZED_DESC: &str = r#"{"name":"Test.SizedPod","initializers":[{"kind":"sizeOfLayout","field":"cbSize"}],"x86":{"size":8,"alignment":4,"fields":[{"name":"cbSize","offset":0,"count":1,"type":{"kind":"u32"}},{"name":"val","offset":4,"count":1,"type":{"kind":"u32"}}]},"x64":{"size":8,"alignment":4,"fields":[{"name":"cbSize","offset":0,"count":1,"type":{"kind":"u32"}},{"name":"val","offset":4,"count":1,"type":{"kind":"u32"}}]},"arm64":{"size":8,"alignment":4,"fields":[{"name":"cbSize","offset":0,"count":1,"type":{"kind":"u32"}},{"name":"val","offset":4,"count":1,"type":{"kind":"u32"}}]}}"#;

    #[test]
    fn struct_and_array_acquire_lease_before_reading_cbsize_and_release_lease_on_error() {
        Python::initialize();
        Python::attach(|py| {
            let desc = PyString::new(py, SIZED_DESC);

            // 1) DynComNativeStruct: exclusive lease must be checked BEFORE reading cbSize.
            let st = DynComNativeStruct::new(desc.as_any(), None).expect("new sized struct");
            let (raw_ptr, lease) = st
                .inner
                .acquire_exclusive_pointer()
                .expect("initial exclusive pointer");
            // Simulate in-flight native code mutating cbSize to an invalid value.
            unsafe {
                std::ptr::write_unaligned(raw_ptr.cast::<u32>(), 999);
            }
            let err_excl = st
                .inner
                .acquire_exclusive_pointer()
                .err()
                .expect("competing exclusive acquire must fail");
            assert!(
                err_excl.is_instance_of::<PyRuntimeError>(py),
                "expected lease RuntimeError, got: {err_excl}"
            );
            let err_shared = st
                .inner
                .acquire_shared_lease()
                .err()
                .expect("competing shared acquire must fail");
            assert!(
                err_shared.is_instance_of::<PyRuntimeError>(py),
                "expected lease RuntimeError, got: {err_shared}"
            );
            drop(lease);

            // Now idle with invalid cbSize: acquire_exclusive_pointer must fail
            // validation AND release the lease so the struct remains mutable/releasable.
            let cb_err = st
                .inner
                .acquire_exclusive_pointer()
                .err()
                .expect("invalid cbSize must fail");
            assert!(
                !cb_err.is_instance_of::<PyRuntimeError>(py),
                "expected cbSize validation error, got: {cb_err}"
            );
            assert_eq!(st.inner.lease_count(), 0);
            st.inner.release().expect("release after failed validation");

            // 2) DynComNativeStructArray: same invariant for both exclusive pointer and shared input.
            let count = pyo3::types::PyInt::new(py, 2usize);
            let arr =
                DynComNativeStructArray::new(desc.as_any(), count.as_any()).expect("new array");
            let (arr_ptr, arr_lease) = arr
                .inner
                .acquire_exclusive_pointer()
                .expect("initial array exclusive pointer");
            // Simulate in-flight native code mutating element 1's cbSize to an invalid value.
            unsafe {
                std::ptr::write_unaligned(arr_ptr.cast::<u8>().add(8).cast::<u32>(), 999);
            }
            let arr_excl_err = arr
                .inner
                .acquire_exclusive_pointer()
                .err()
                .expect("competing exclusive acquire must fail");
            assert!(
                arr_excl_err.is_instance_of::<PyRuntimeError>(py),
                "expected lease RuntimeError, got: {arr_excl_err}"
            );
            let arr_shared_err = arr
                .inner
                .acquire_shared_input()
                .err()
                .expect("competing shared acquire must fail");
            assert!(
                arr_shared_err.is_instance_of::<PyRuntimeError>(py),
                "expected lease RuntimeError, got: {arr_shared_err}"
            );
            drop(arr_lease);

            // Now idle with invalid cbSize in element 1: both acquire_exclusive_pointer
            // and acquire_shared_input must fail validation and restore lease == 0.
            let arr_cb_excl = arr
                .inner
                .acquire_exclusive_pointer()
                .err()
                .expect("invalid element cbSize must fail exclusive pointer");
            assert!(
                !arr_cb_excl.is_instance_of::<PyRuntimeError>(py),
                "expected cbSize validation error, got: {arr_cb_excl}"
            );
            assert_eq!(arr.inner.lease.load(Ordering::Acquire), 0);

            let arr_cb_shared = arr
                .inner
                .acquire_shared_input()
                .err()
                .expect("invalid element cbSize must fail shared input");
            assert!(
                !arr_cb_shared.is_instance_of::<PyRuntimeError>(py),
                "expected cbSize validation error, got: {arr_cb_shared}"
            );
            assert_eq!(arr.inner.lease.load(Ordering::Acquire), 0);

            arr.inner
                .release()
                .expect("release array after failed cbSize validation");
        });
    }

    #[test]
    fn live_subview_inherits_parent_lease_buffer_exports_and_detaches_safely() {
        Python::initialize();
        Python::attach(|py| {
            let outer_all = format!(
                "{{\"name\":\"Test.Outer\",\"x86\":{0},\"x64\":{0},\"arm64\":{0}}}",
                r#"{"size":12,"alignment":4,"fields":[{"name":"tag","offset":0,"count":1,"type":{"kind":"u32"}},{"name":"pt","offset":4,"count":1,"type":{"kind":"struct","name":"Test.Pt","layout":{"size":8,"alignment":4,"fields":[{"name":"x","offset":0,"count":1,"type":{"kind":"i32"}},{"name":"y","offset":4,"count":1,"type":{"kind":"i32"}}]}}}]}"#,
            );
            let desc = PyString::new(py, &outer_all);
            let outer = DynComNativeStruct::new(desc.as_any(), None).expect("new outer");
            let pt_key = PyString::new(py, "pt");
            let x_key = PyString::new(py, "x");
            let val42 = pyo3::types::PyInt::new(py, 42i32);
            let view = outer
                .get_nested_struct_view(pt_key.as_any())
                .expect("nested view");
            view.set_field(x_key.as_any(), val42.as_any())
                .expect("mutate via live subview");
            assert_eq!(
                outer
                    .get_nested_struct_view(pt_key.as_any())
                    .unwrap()
                    .get_field(py, x_key.as_any())
                    .unwrap()
                    .extract::<i32>(py)
                    .unwrap(),
                42
            );

            // Releasing the sub-view detaches only the sub-view, leaving parent alive.
            view.release().expect("release subview");
            assert!(view.is_released());
            assert!(!outer.is_released());
            assert!(view.get_field(py, x_key.as_any()).is_err());

            // Array element sub-view respects parent PEP 3118 buffer exports.
            let count = pyo3::types::PyInt::new(py, 2usize);
            let arr = DynComNativeStructArray::new(desc.as_any(), count.as_any()).expect("arr");
            let idx0 = pyo3::types::PyInt::new(py, 0usize);
            let elem0 = arr.get(idx0.as_any()).expect("elem0");
            let elem0_pt = elem0
                .get_nested_struct_view(pt_key.as_any())
                .expect("elem0.pt");
            let (_ptr, _len, exports) = arr.inner.reserve_buffer_export().expect("export");
            assert!(
                elem0_pt
                    .set_field(x_key.as_any(), val42.as_any())
                    .unwrap_err()
                    .is_instance_of::<PyBufferError>(py)
            );
            assert!(
                elem0_pt
                    .inner
                    .acquire_exclusive_pointer()
                    .err()
                    .expect("exclusive pointer blocked while exported")
                    .is_instance_of::<PyBufferError>(py)
            );
            exports.fetch_sub(1, Ordering::Release);
            elem0_pt
                .set_field(x_key.as_any(), val42.as_any())
                .expect("write after export release");
            assert_eq!(
                arr.get(idx0.as_any())
                    .unwrap()
                    .get_nested_struct_view(pt_key.as_any())
                    .unwrap()
                    .get_field(py, x_key.as_any())
                    .unwrap()
                    .extract::<i32>(py)
                    .unwrap(),
                42
            );

            // Releasing the parent array invalidates all live sub-views immediately.
            arr.release().expect("release arr");
            assert!(elem0.is_released());
            assert!(elem0_pt.is_released());
            assert!(elem0_pt.get_field(py, x_key.as_any()).is_err());
            outer.release().expect("release outer");
        });
    }
}
