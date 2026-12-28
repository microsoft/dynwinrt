// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Python struct field helpers.

use crate::types::TypeMeta;

use super::naming::{PythonProjectionContext, PythonSymbol};
use super::native_types::{FoundationType, foundation_type};
use super::signature::{py_runtime_symbol, py_wrap_arg};
use super::type_helpers::py_optional_type;
use crate::codegen::winrt::shared::imports::ireference_inner_type;

// ======================================================================
// Struct field type helpers (Python)
// ======================================================================

/// Convert between projected fields and the runtime's declaration-order tuples.
pub(super) fn tuple_field(
    context: &PythonProjectionContext,
    typ: &TypeMeta,
    value: &str,
    packing: bool,
) -> String {
    if ireference_inner_type(typ).is_some() {
        if packing {
            return py_wrap_arg(value, typ, context);
        }
        let concrete = context.projected_name_for_type(typ);
        let wrapper = py_runtime_symbol(context, &context.identity_for_type(typ), &concrete);
        return format!("None if {value}.is_null() else {wrapper}({value}).value");
    }
    match typ {
        TypeMeta::Struct { name, .. } if name != "HResult" => {
            let role = if packing {
                PythonSymbol::StructFields
            } else {
                PythonSymbol::StructFromFields
            };
            format!("{}({value})", context.struct_symbol(typ, role))
        }
        TypeMeta::Guid if !packing => format!("_dynwinrt_uuid({value})"),
        TypeMeta::Enum { .. } if packing => format!("int({value})"),
        TypeMeta::Enum { .. } => format!(
            "_dynwinrt_enum('{}', '{}', {value})",
            context.implementation_module_for_type(typ),
            context.projected_name_for_type(typ),
        ),
        TypeMeta::Bool if packing => format!("bool({value})"),
        _ => value.to_owned(),
    }
}

/// Python struct field getter expression.
pub(crate) fn py_struct_field_getter(
    context: &PythonProjectionContext,
    typ: &TypeMeta,
    index: usize,
) -> String {
    if ireference_inner_type(typ).is_some() {
        let concrete = context.projected_name_for_type(typ);
        return format!(
            "(lambda value: None if value.is_null() else {}(value).value)(s.get_object({}))",
            py_runtime_symbol(context, &context.identity_for_type(typ), &concrete),
            index
        );
    }
    match typ {
        TypeMeta::Bool => format!("s.get_u8({}) != 0", index),
        TypeMeta::I8 => format!("s.get_i8({})", index),
        TypeMeta::U8 => format!("s.get_u8({})", index),
        TypeMeta::I16 => format!("s.get_i16({})", index),
        TypeMeta::U16 => format!("s.get_u16({})", index),
        TypeMeta::Char16 => format!("chr(s.get_u16({}))", index),
        TypeMeta::I32 => format!("s.get_i32({})", index),
        TypeMeta::U32 => format!("s.get_u32({})", index),
        TypeMeta::I64 => format!("s.get_i64({})", index),
        TypeMeta::U64 => format!("s.get_u64({})", index),
        TypeMeta::F32 => format!("s.get_f32({})", index),
        TypeMeta::F64 => format!("s.get_f64({})", index),
        TypeMeta::String => format!("s.get_hstring({})", index),
        TypeMeta::Guid => format!("_dynwinrt_uuid(s.get_guid({}))", index),
        TypeMeta::Enum { underlying, .. } => format!(
            "_dynwinrt_enum('{}', '{}', {})",
            context.implementation_module_for_type(typ),
            context.projected_name_for_type(typ),
            py_struct_field_getter(context, underlying, index)
        ),
        TypeMeta::Struct { name, .. } if name == "HResult" => format!("s.get_i32({})", index),
        TypeMeta::Struct { .. } => format!(
            "{}(s.get_struct({}).to_value())",
            context.struct_symbol(typ, PythonSymbol::PrivateUnpack),
            index
        ),
        _ => format!("s.get_object({})", index),
    }
}

/// Python struct field setter expression.
pub(crate) fn py_struct_field_setter(
    context: &PythonProjectionContext,
    typ: &TypeMeta,
    index: usize,
    value_expr: &str,
) -> String {
    if ireference_inner_type(typ).is_some() {
        return format!(
            "s.set_object({}, {})",
            index,
            py_wrap_arg(value_expr, typ, context)
        );
    }

    match typ {
        TypeMeta::Bool => format!("s.set_u8({}, 1 if {} else 0)", index, value_expr),
        TypeMeta::I8 => format!("s.set_i8({}, {})", index, value_expr),
        TypeMeta::U8 => format!("s.set_u8({}, {})", index, value_expr),
        TypeMeta::I16 => format!("s.set_i16({}, {})", index, value_expr),
        TypeMeta::U16 => format!("s.set_u16({}, {})", index, value_expr),
        TypeMeta::Char16 => format!("s.set_u16({}, ord({}))", index, value_expr),
        TypeMeta::I32 => format!("s.set_i32({}, {})", index, value_expr),
        TypeMeta::U32 => format!("s.set_u32({}, {})", index, value_expr),
        TypeMeta::I64 => format!("s.set_i64({}, {})", index, value_expr),
        TypeMeta::U64 => format!("s.set_u64({}, {})", index, value_expr),
        TypeMeta::F32 => format!("s.set_f32({}, {})", index, value_expr),
        TypeMeta::F64 => format!("s.set_f64({}, {})", index, value_expr),
        TypeMeta::String => format!("s.set_hstring({}, {})", index, value_expr),
        TypeMeta::Guid => format!("s.set_guid({}, _dynwinrt_guid({}))", index, value_expr),
        TypeMeta::Enum { underlying, .. } => {
            py_struct_field_setter(context, underlying, index, &format!("int({value_expr})"))
        }
        TypeMeta::Struct { name, .. } if name == "HResult" => {
            format!("s.set_i32({}, {})", index, value_expr)
        }
        TypeMeta::Struct { .. } => format!(
            "s.set_struct({}, {}({}))",
            index,
            context.struct_symbol(typ, PythonSymbol::PrivatePack),
            value_expr
        ),
        _ => format!("s.set_object({}, {})", index, value_expr),
    }
}

/// Python type annotation for a struct field.
pub(crate) fn py_struct_field_type(context: &PythonProjectionContext, typ: &TypeMeta) -> String {
    if let Some(inner) = ireference_inner_type(typ) {
        let native = py_optional_type(py_struct_field_read_type(context, inner));
        let wrapper = context.reference_name_for_type(typ);
        return format!("{native} | {wrapper}");
    }

    py_struct_field_read_type(context, typ)
}

/// Python read annotation for a struct field.
pub(crate) fn py_struct_field_read_type(
    context: &PythonProjectionContext,
    typ: &TypeMeta,
) -> String {
    if let Some(inner) = ireference_inner_type(typ) {
        return py_optional_type(py_struct_field_read_type(context, inner));
    }

    match typ {
        TypeMeta::Bool => "bool".to_string(),
        TypeMeta::String => "str".to_string(),
        TypeMeta::Guid => "UUID".to_string(),
        TypeMeta::I8
        | TypeMeta::U8
        | TypeMeta::I16
        | TypeMeta::U16
        | TypeMeta::I32
        | TypeMeta::U32
        | TypeMeta::I64
        | TypeMeta::U64 => "int".to_string(),
        TypeMeta::Char16 => "str".to_string(),
        TypeMeta::F32 | TypeMeta::F64 => "float".to_string(),
        TypeMeta::Enum { .. } => format!("'{}'", context.reference_name_for_type(typ)),
        TypeMeta::Struct { name, .. } if name == "HResult" => "int".to_string(),
        typ if foundation_type(typ) == Some(FoundationType::DateTime) => "datetime".to_string(),
        typ if foundation_type(typ) == Some(FoundationType::TimeSpan) => "timedelta".to_string(),
        TypeMeta::Struct { .. } => format!("'{}'", context.reference_name_for_type(typ)),
        _ => "'DynWinRTValue'".to_string(),
    }
}
