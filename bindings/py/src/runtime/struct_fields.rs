// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::*;
use dynwinrt::{TypeHandle, TypeKind, ValueTypeData, WinRTValue};
use pyo3::IntoPyObjectExt;
use pyo3::exceptions::PyValueError;
use pyo3::types::{PyByteArray, PySequence, PyTuple, PyType};

static UUID_TYPE: PyOnceLock<Py<PyType>> = PyOnceLock::new();

fn check_depth(depth: usize) -> PyResult<()> {
    if depth > 64 {
        return Err(PyValueError::new_err("struct nesting exceeds 64 levels"));
    }
    Ok(())
}

pub(super) fn pack(typ: &TypeHandle, fields: &Bound<'_, PyAny>) -> PyResult<ValueTypeData> {
    if !matches!(typ.kind(), TypeKind::Struct(_)) {
        return Err(PyTypeError::new_err("expected a WinRT struct type"));
    }
    pack_nested(typ, fields, 0)
}

fn pack_nested(
    typ: &TypeHandle,
    fields: &Bound<'_, PyAny>,
    depth: usize,
) -> PyResult<ValueTypeData> {
    check_depth(depth)?;
    let py = fields.py();
    let snapshot;
    let fields = if let Ok(tuple) = fields.cast::<PyTuple>() {
        tuple
    } else {
        if fields.is_instance_of::<PyString>()
            || fields.is_instance_of::<PyBytes>()
            || fields.is_instance_of::<PyByteArray>()
        {
            return Err(PyTypeError::new_err(
                "expected a sequence of fields, not text or bytes",
            ));
        }
        // Snapshot mutable sequences before any field conversion can reenter Python.
        snapshot = fields.cast::<PySequence>()?.to_tuple()?;
        &snapshot
    };
    let count = typ.field_count();
    if fields.len() != count {
        return Err(PyValueError::new_err(format!(
            "{} requires {count} fields, received {}",
            typ.display_name(),
            fields.len()
        )));
    }
    let owns_com = typ.contains_com_references();
    if owns_com {
        crate::tracking::preflight_active_scope_owner(py)?;
        detach_native(py, (), |_| dynwinrt::ensure_winrt_apartment())
            .map_err(map_dynwinrt_error)?;
    }
    let mut data = typ.default_value();
    for (index, value) in fields.iter().enumerate() {
        if let Err(err) = write_field(&mut data, index, &value, depth) {
            if owns_com {
                detach_native(py, data, drop);
            }
            let kind = err.get_type(py);
            let message = || format!("{} field {index}: {err}", typ.display_name());
            let error = if kind.is(&py.get_type::<PyOverflowError>()) {
                PyOverflowError::new_err(message())
            } else if kind.is(&py.get_type::<PyTypeError>()) {
                PyTypeError::new_err(message())
            } else if kind.is(&py.get_type::<PyValueError>()) {
                PyValueError::new_err(message())
            } else {
                return Err(err);
            };
            error.set_cause(py, Some(err));
            return Err(error);
        }
    }
    Ok(data)
}

fn write_field(
    data: &mut ValueTypeData,
    index: usize,
    value: &Bound<'_, PyAny>,
    depth: usize,
) -> PyResult<()> {
    let py = value.py();
    let field = data.type_handle().field_type(index);
    match field.underlying_kind() {
        TypeKind::Bool => data.set_field(index, u8::from(value.extract::<bool>()?)),
        TypeKind::I8 => data.set_field(index, value.extract::<i8>()?),
        TypeKind::U8 => data.set_field(index, value.extract::<u8>()?),
        TypeKind::I16 => data.set_field(index, value.extract::<i16>()?),
        TypeKind::U16 => data.set_field(index, value.extract::<u16>()?),
        TypeKind::I32 | TypeKind::HResult => data.set_field(index, value.extract::<i32>()?),
        TypeKind::U32 => data.set_field(index, value.extract::<u32>()?),
        TypeKind::I64 => data.set_field(index, value.extract::<i64>()?),
        TypeKind::U64 => data.set_field(index, value.extract::<u64>()?),
        TypeKind::F32 => data.set_field(index, value.extract::<f32>()?),
        TypeKind::F64 => data.set_field(index, value.extract::<f64>()?),
        TypeKind::Char16 => data.set_field(index, crate::object_value::char16_unit(value, None)?),
        TypeKind::HString => data
            .set_field_hstring(index, py_str_to_hstring(value.cast::<PyString>()?)?)
            .map_err(map_dynwinrt_error)?,
        TypeKind::Guid => {
            let guid = if let Ok(guid) = value.cast::<WinGUID>() {
                guid.get().0
            } else {
                let uuid = UUID_TYPE.get_or_try_init(py, || {
                    Ok::<_, PyErr>(
                        py.import("uuid")?
                            .getattr("UUID")?
                            .cast_into::<PyType>()?
                            .unbind(),
                    )
                })?;
                if !value.is_instance(uuid.bind(py))? {
                    return Err(PyTypeError::new_err("expected WinGUID or uuid.UUID"));
                }
                GUID::from_u128(value.getattr("int")?.extract()?)
            };
            data.set_field(index, guid);
        }
        TypeKind::Struct(_) => {
            let owns_com = field.contains_com_references();
            if let Ok(nested) = value.cast::<DynWinRTStruct>() {
                nested.get().with_pinned_data(py, |nested| {
                    if nested.type_handle() != &field {
                        return Err(PyTypeError::new_err(format!(
                            "expected {}, got {}",
                            field.display_name(),
                            nested.type_handle().display_name()
                        )));
                    }
                    if owns_com {
                        detach_native(py, (data, nested), move |(data, nested)| {
                            data.set_field_struct_checked(index, nested)
                        })
                    } else {
                        data.set_field_struct_checked(index, nested)
                    }
                    .map_err(map_dynwinrt_error)
                })?;
            } else if value.is_instance_of::<PyTuple>() || value.is_instance_of::<PyList>() {
                let nested = pack_nested(&field, value, depth + 1)?;
                if owns_com {
                    detach_native(py, (data, nested), move |(data, nested)| {
                        data.set_field_struct_checked(index, &nested)
                    })
                } else {
                    data.set_field_struct_checked(index, &nested)
                }
                .map_err(map_dynwinrt_error)?;
            } else {
                return Err(PyTypeError::new_err("expected a struct, tuple or list"));
            }
        }
        kind if kind.is_com_pointer() => {
            if !value.is_none() {
                let projected;
                let raw = if let Ok(raw) = value.cast::<DynWinRTValue>() {
                    raw
                } else {
                    projected = value.getattr("_obj").map_err(|err| {
                        if err.is_instance_of::<PyAttributeError>(py) {
                            PyTypeError::new_err(
                                "expected a projected object, DynWinRTValue or None",
                            )
                        } else {
                            err
                        }
                    })?;
                    projected.cast::<DynWinRTValue>()?
                };
                let pin = raw
                    .get()
                    .pin_input_arc("from_fields()", InputSlot::Field(index))?;
                if !matches!(&*pin, WinRTValue::Object(_) | WinRTValue::Null) {
                    return Err(PyTypeError::new_err("expected a WinRT object or null"));
                }
                // QueryInterface may call back into Python. Only the unpublished
                // struct and the pinned native argument cross the detach boundary.
                detach_native(py, (data, PinnedArcReceiver(pin)), move |(data, pin)| {
                    if let WinRTValue::Object(object) = &*pin.0 {
                        data.set_field_object(index, Some(object.as_unknown()))?;
                    }
                    Ok::<_, dynwinrt::Error>(())
                })
                .map_err(map_dynwinrt_error)?;
            }
        }
        kind => {
            return Err(PyTypeError::new_err(format!(
                "unsupported struct field {kind:?}"
            )));
        }
    }
    Ok(())
}

pub(super) fn unpack<'py>(
    py: Python<'py>,
    data: &ValueTypeData,
    expected_type: Option<&DynWinRTType>,
) -> PyResult<Bound<'py, PyTuple>> {
    if let Some(expected) = expected_type {
        if !matches!(expected.0.kind(), TypeKind::Struct(_)) {
            return Err(PyTypeError::new_err(
                "expected_type must be a WinRT struct type",
            ));
        }
        if data.type_handle() != &expected.0 {
            return Err(PyTypeError::new_err(format!(
                "expected {}, got {}",
                expected.0.display_name(),
                data.type_handle().display_name()
            )));
        }
    }
    unpack_nested(py, data, 0)
}

fn unpack_nested<'py>(
    py: Python<'py>,
    data: &ValueTypeData,
    depth: usize,
) -> PyResult<Bound<'py, PyTuple>> {
    check_depth(depth)?;
    let typ = data.type_handle();
    let mut fields = Vec::with_capacity(typ.field_count());
    for i in 0..typ.field_count() {
        let field = typ.field_type(i);
        let value = match field.underlying_kind() {
            TypeKind::Bool => (data.get_field::<u8>(i) != 0).into_py_any(py)?,
            TypeKind::I8 => data.get_field::<i8>(i).into_py_any(py)?,
            TypeKind::U8 => data.get_field::<u8>(i).into_py_any(py)?,
            TypeKind::I16 => data.get_field::<i16>(i).into_py_any(py)?,
            TypeKind::U16 => data.get_field::<u16>(i).into_py_any(py)?,
            TypeKind::I32 | TypeKind::HResult => data.get_field::<i32>(i).into_py_any(py)?,
            TypeKind::U32 => data.get_field::<u32>(i).into_py_any(py)?,
            TypeKind::I64 => data.get_field::<i64>(i).into_py_any(py)?,
            TypeKind::U64 => data.get_field::<u64>(i).into_py_any(py)?,
            TypeKind::F32 => data.get_field::<f32>(i).into_py_any(py)?,
            TypeKind::F64 => data.get_field::<f64>(i).into_py_any(py)?,
            TypeKind::Char16 => crate::object_value::char16(py, data.get_field(i))?.unbind(),
            TypeKind::Guid => WinGUID(data.get_field(i)).into_py_any(py)?,
            TypeKind::HString => wide_to_py_str_preserving_surrogates(
                py,
                &data.get_field_hstring(i).map_err(map_dynwinrt_error)?,
            )?
            .into_any()
            .unbind(),
            TypeKind::Struct(_) => {
                let owns_com = field.contains_com_references();
                let nested = if owns_com {
                    detach_native(py, data, move |data| data.get_field_struct_checked(i))
                } else {
                    data.get_field_struct_checked(i)
                }
                .map_err(map_dynwinrt_error)?;
                let result = unpack_nested(py, &nested, depth + 1);
                if owns_com {
                    detach_native(py, nested, drop);
                }
                result?.into_any().unbind()
            }
            kind if kind.is_com_pointer() => object_field(py, data, i)?.into_any(),
            kind => {
                return Err(PyTypeError::new_err(format!(
                    "unsupported struct field {i}: {kind:?}"
                )));
            }
        };
        fields.push(value);
    }
    PyTuple::new(py, fields)
}

pub(super) fn object_field(
    py: Python<'_>,
    data: &ValueTypeData,
    index: usize,
) -> PyResult<Py<DynWinRTValue>> {
    let value = detach_native(py, data, move |data| data.get_field_object(index))
        .map_err(map_dynwinrt_error)?
        .map_or(WinRTValue::Null, WinRTValue::object);
    tracked_detached_value(py, resolve_detached_value(py, value)?)
}
