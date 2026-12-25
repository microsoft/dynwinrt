// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! JavaScript struct field helpers.

use std::collections::HashSet;

use crate::codegen::winrt::shared::imports::ireference_inner_type;
use crate::types::TypeMeta;

use super::JavaScriptProjectionContext;
use super::naming::to_camel_case;
use super::signature::{
    contains_com_storage, normalize_unsigned_flags, ref_marker, wrap_owned_arg,
};

pub(crate) fn struct_pack_expr(context: &JavaScriptProjectionContext, name: &str) -> String {
    if context.has_standalone_struct(name) {
        ref_marker(&format!("pack{name}"))
    } else {
        format!("_pack{name}")
    }
}

pub(crate) fn struct_unpack_expr(context: &JavaScriptProjectionContext, name: &str) -> String {
    if context.has_standalone_struct(name) {
        ref_marker(&format!("unpack{name}"))
    } else {
        format!("_unpack{name}")
    }
}

pub(super) fn is_managed_struct(typ: &TypeMeta) -> bool {
    matches!(typ, TypeMeta::Struct { .. }) && contains_com_storage(typ)
}

// Reference-bearing projections need the existing field-by-field ownership
// scope: a later conversion may throw after earlier objects were acquired.
pub(super) fn field_array(
    context: &JavaScriptProjectionContext,
    typ: &TypeMeta,
    value: &str,
) -> Option<String> {
    let TypeMeta::Struct { name, fields, .. } = typ else {
        return None;
    };
    // Custom imports embed lifetime helpers and cannot negotiate struct-fields.
    if name == "HResult"
        || contains_com_storage(typ)
        || super::lifetime::support_subpath(context.runtime_import_name()).is_none()
    {
        return None;
    }
    let items = fields
        .iter()
        .map(|field| {
            let expr = format!("{value}.{}", to_camel_case(&field.name));
            match &field.typ {
                TypeMeta::Guid => format!("WinGuid.parse({expr})"),
                TypeMeta::Enum { .. } => normalize_unsigned_flags(context, &expr, &field.typ),
                TypeMeta::Struct { name, .. } if name != "HResult" => {
                    // Evaluate a nested property getter exactly once.
                    let inner = field_array(context, &field.typ, "_s").unwrap();
                    format!("(_s => {inner})({expr})")
                }
                _ => expr,
            }
        })
        .collect::<Vec<_>>();
    Some(format!("[{}]", items.join(", ")))
}

pub(super) fn field_object(typ: &TypeMeta, value: &str) -> String {
    let TypeMeta::Struct { fields, .. } = typ else {
        unreachable!()
    };
    let items = fields
        .iter()
        .enumerate()
        .map(|(i, field)| {
            let expr = format!("{value}[{i}]");
            let read = match &field.typ {
                TypeMeta::Guid => format!("{expr}.toString()"),
                TypeMeta::Struct { name, .. } if name != "HResult" => {
                    field_object(&field.typ, &expr)
                }
                _ => expr,
            };
            format!("{}: {read}", to_camel_case(&field.name))
        })
        .collect::<Vec<_>>();
    format!("{{ {} }}", items.join(", "))
}

pub(super) fn managed_read(
    context: &JavaScriptProjectionContext,
    typ: &TypeMeta,
) -> Option<String> {
    match typ {
        TypeMeta::Struct { name, .. } if contains_com_storage(typ) => {
            Some(format!("{}(v, own)", struct_unpack_expr(context, name)))
        }
        TypeMeta::Parameterized {
            namespace,
            name,
            piid,
            args,
        } if ireference_inner_type(typ).is_some_and(is_managed_struct) => {
            let wrapper =
                ref_marker(&context.projected_parameterized_name(namespace, name, piid, args));
            Some(super::signature::unwrap_nullable_reference_return(
                "v",
                &wrapper,
                false,
                Some("own"),
            ))
        }
        _ => None,
    }
}

// ======================================================================
// Struct field type helpers (TypeScript)
// ======================================================================

/// Map a struct field type to its TypeScript type annotation.
pub(crate) fn ts_struct_field_type(
    context: &JavaScriptProjectionContext,
    typ: &TypeMeta,
    known_types: &HashSet<String>,
) -> String {
    if let Some(inner) = ireference_inner_type(typ) {
        let TypeMeta::Parameterized {
            namespace,
            name,
            piid,
            args,
        } = typ
        else {
            unreachable!()
        };
        let wrapper = context.projected_parameterized_name(namespace, name, piid, args);
        return format!(
            "{} | null | {}",
            ts_struct_field_read_type(inner, known_types),
            wrapper
        );
    }

    ts_struct_field_read_type(typ, known_types)
}

fn ts_struct_field_read_type(typ: &TypeMeta, known_types: &HashSet<String>) -> String {
    match typ {
        TypeMeta::Bool => "boolean".to_string(),
        TypeMeta::String => "string".to_string(),
        TypeMeta::Guid => "string".to_string(),
        TypeMeta::Enum { name, .. } if known_types.contains(name) => name.clone(),
        TypeMeta::I8
        | TypeMeta::U8
        | TypeMeta::I16
        | TypeMeta::U16
        | TypeMeta::Char16
        | TypeMeta::I32
        | TypeMeta::U32
        | TypeMeta::F32
        | TypeMeta::F64
        | TypeMeta::Enum { .. } => "number".to_string(),
        TypeMeta::I64 | TypeMeta::U64 => "bigint".to_string(),
        TypeMeta::Struct { name, .. } if name == "HResult" => "number".to_string(),
        TypeMeta::Struct { name, .. } => name.clone(),
        _ => "DynWinRtValue".to_string(),
    }
}

/// Generate a `DynWinRtStruct.getXxx(index)` expression for a struct field.
pub(crate) fn struct_field_getter(
    context: &JavaScriptProjectionContext,
    typ: &TypeMeta,
    index: usize,
) -> String {
    if let Some(inner) = ireference_inner_type(typ) {
        let TypeMeta::Parameterized {
            namespace,
            name,
            piid,
            args,
        } = typ
        else {
            unreachable!()
        };
        let wrapper =
            ref_marker(&context.projected_parameterized_name(namespace, name, piid, args));
        return super::signature::unwrap_nullable_reference_return(
            &format!("s.getObject({index})"),
            &wrapper,
            true,
            is_managed_struct(inner).then_some("_own"),
        );
    }

    match typ {
        TypeMeta::Bool => format!("s.getU8({}) !== 0", index),
        TypeMeta::I8 => format!("s.getI8({})", index),
        TypeMeta::U8 => format!("s.getU8({})", index),
        TypeMeta::I16 => format!("s.getI16({})", index),
        TypeMeta::U16 | TypeMeta::Char16 => format!("s.getU16({})", index),
        TypeMeta::Enum { underlying, .. } => struct_field_getter(context, underlying, index),
        TypeMeta::I32 => format!("s.getI32({})", index),
        TypeMeta::U32 => format!("s.getU32({})", index),
        TypeMeta::I64 => format!("s.getI64({})", index),
        TypeMeta::U64 => format!("s.getU64({})", index),
        TypeMeta::F32 => format!("s.getF32({})", index),
        TypeMeta::F64 => format!("s.getF64({})", index),
        TypeMeta::String => format!("s.getHstring({})", index),
        TypeMeta::Guid => format!("s.getGuid({}).toString()", index),
        TypeMeta::Struct { name, .. } if name == "HResult" => format!("s.getI32({})", index),
        TypeMeta::Struct { name, .. } => {
            let unpack = struct_unpack_expr(context, name);
            let parent = if contains_com_storage(typ) {
                ", _own"
            } else {
                ""
            };
            format!(
                "(() => {{ const _ns = s.getStruct({index}); try {{ const _nv = _ns.toValue(); try {{ return {unpack}(_nv{parent}); }} finally {{ _nv.release(); }} }} finally {{ _ns.release(); }} }})()"
            )
        }
        _ => format!("_own(s.getObject({index}))"),
    }
}

/// Generate a `s.setXxx(index, expr)` statement for a struct field.
pub(crate) fn struct_field_setter(
    context: &JavaScriptProjectionContext,
    typ: &TypeMeta,
    index: usize,
    value_expr: &str,
) -> String {
    if ireference_inner_type(typ).is_some() {
        let wrapped = wrap_owned_arg(context, value_expr, typ, "_own");
        return format!(
            "{{ const _owned = []; const _own = (w) => (_owned.push(w), w); try {{ s.setObject({index}, {wrapped}); }} finally {{ for (let _j = 0; _j < _owned.length; _j++) _owned[_j].release(); }} }}"
        );
    }

    match typ {
        TypeMeta::Bool => format!("s.setU8({}, {} ? 1 : 0)", index, value_expr),
        TypeMeta::I8 => format!("s.setI8({}, {})", index, value_expr),
        TypeMeta::U8 => format!("s.setU8({}, {})", index, value_expr),
        TypeMeta::I16 => format!("s.setI16({}, {})", index, value_expr),
        TypeMeta::U16 | TypeMeta::Char16 => format!("s.setU16({}, {})", index, value_expr),
        TypeMeta::Enum { underlying, .. } => struct_field_setter(
            context,
            underlying,
            index,
            &normalize_unsigned_flags(context, value_expr, typ),
        ),
        TypeMeta::I32 => format!("s.setI32({}, {})", index, value_expr),
        TypeMeta::U32 => format!("s.setU32({}, {})", index, value_expr),
        TypeMeta::I64 => format!("s.setI64({}, {})", index, value_expr),
        TypeMeta::U64 => format!("s.setU64({}, {})", index, value_expr),
        TypeMeta::F32 => format!("s.setF32({}, {})", index, value_expr),
        TypeMeta::F64 => format!("s.setF64({}, {})", index, value_expr),
        TypeMeta::String => format!("s.setHstring({}, {})", index, value_expr),
        TypeMeta::Guid => format!("s.setGuid({}, WinGuid.parse({}))", index, value_expr),
        TypeMeta::Struct { name, .. } if name == "HResult" => {
            format!("s.setI32({}, {})", index, value_expr)
        }
        TypeMeta::Struct { name, .. } => {
            let pack = struct_pack_expr(context, name);
            format!(
                "{{ const _ns = {pack}({value_expr}); try {{ s.setStruct({index}, _ns); }} finally {{ _ns.release(); }} }}"
            )
        }
        _ => format!("s.setObject({}, {})", index, value_expr), // IReference<T> etc.
    }
}
