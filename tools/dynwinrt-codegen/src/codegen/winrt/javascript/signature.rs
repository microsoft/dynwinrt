// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! JavaScript method signatures, argument wrapping, and return conversion.

use std::collections::HashSet;

use crate::codegen::winrt::shared::imports::ireference_inner_type;
use crate::meta::{InterfaceMeta, MethodMeta, ParamDirection};
use crate::types::TypeMeta;

use super::JavaScriptProjectionContext;
use super::input::CollectionInput;
use super::ir::{JsArgumentKind, JsArrayElementKind};
use super::naming::to_camel_case;

// ======================================================================
// Method signature builder (TypeScript)
// ======================================================================

/// Build a `new DynWinRtMethodSig().addIn(...)...addOut(...)` expression.
pub(crate) fn build_method_sig(
    context: &JavaScriptProjectionContext,
    method: &MethodMeta,
) -> String {
    let mut parts = Vec::new();

    // In params
    for param in &method.params {
        if param.direction == ParamDirection::In {
            parts.push(format!(".addIn({})", ts_dynwinrt_type(context, &param.typ)));
        }
    }

    // Out params (explicit [out] parameters in method signature)
    for param in &method.params {
        if param.direction == ParamDirection::Out {
            parts.push(format!(
                ".addOut({})",
                ts_dynwinrt_type(context, &param.typ)
            ));
        } else if param.direction == ParamDirection::OutFill {
            parts.push(format!(
                ".addOutFill({})",
                ts_dynwinrt_type(context, &param.typ)
            ));
        }
    }

    // Return type (WinRT return value = [out, retval])
    if let Some(ref return_type) = method.return_type {
        parts.push(format!(
            ".addOut({})",
            ts_dynwinrt_type(context, return_type)
        ));
    }

    if parts.is_empty() {
        "new DynWinRtMethodSig()".to_string()
    } else {
        format!("new DynWinRtMethodSig(){}", parts.join(""))
    }
}

// ======================================================================
// Type expression: recursive expansion (TypeScript)
// ======================================================================

pub(crate) fn enum_type_export_name(enum_name: &str) -> String {
    format!("_enumType_{enum_name}")
}

pub(crate) fn interface_mixin_export_name(iface_name: &str) -> String {
    format!("_castProto_{iface_name}")
}

pub(crate) fn format_enum_type_expr(
    type_obj: &str,
    full_name: &str,
    members: &[crate::types::EnumMember],
    underlying: &TypeMeta,
) -> String {
    let backing = match underlying {
        TypeMeta::I32 => String::new(),
        TypeMeta::U32 => format!(", {type_obj}.u32()"),
        _ => panic!("WinRT enum backing type must be I32 or U32"),
    };
    if members.is_empty() && backing.is_empty() {
        format!("{type_obj}.enumType('{full_name}')")
    } else {
        let names: Vec<String> = members.iter().map(|m| format!("'{}'", m.name)).collect();
        let values: Vec<String> = members
            .iter()
            .map(|m| m.numeric_value(underlying).to_string())
            .collect();
        format!(
            "{type_obj}.enumType('{full_name}', [{}], [{}]{backing})",
            names.join(", "),
            values.join(", "),
        )
    }
}

fn ts_interface_iid(context: &JavaScriptProjectionContext, typ: &TypeMeta) -> Option<String> {
    match typ {
        TypeMeta::Interface { iid, .. } if !iid.is_empty() => {
            Some(format!("WinGuid.parse('{}')", iid))
        }
        TypeMeta::Parameterized { .. } => Some(format!("{}.iid()", ts_dynwinrt_type(context, typ))),
        _ => None,
    }
}

/// Map a TypeMeta to a fully-expanded `DynWinRtType.*()` expression.
/// Recursively expands all compound types to leaf primitives.
pub(crate) fn ts_dynwinrt_type(context: &JavaScriptProjectionContext, typ: &TypeMeta) -> String {
    match typ {
        // Primitives
        TypeMeta::Bool => "DynWinRtType.boolType()".to_string(),
        TypeMeta::I8 => "DynWinRtType.i8Type()".to_string(),
        TypeMeta::I16 => "DynWinRtType.i16()".to_string(),
        TypeMeta::Char16 => "DynWinRtType.char16()".to_string(),
        TypeMeta::I32 => "DynWinRtType.i32()".to_string(),
        TypeMeta::U8 => "DynWinRtType.u8()".to_string(),
        TypeMeta::U16 => "DynWinRtType.u16()".to_string(),
        TypeMeta::U32 => "DynWinRtType.u32()".to_string(),
        TypeMeta::I64 => "DynWinRtType.i64()".to_string(),
        TypeMeta::U64 => "DynWinRtType.u64()".to_string(),
        TypeMeta::F32 => "DynWinRtType.f32()".to_string(),
        TypeMeta::F64 => "DynWinRtType.f64()".to_string(),

        // Strings
        TypeMeta::String => "DynWinRtType.hstring()".to_string(),

        // GUID — native type in dynwinrt
        TypeMeta::Guid => "DynWinRtType.guidType()".to_string(),

        // Generic object
        TypeMeta::Object => "DynWinRtType.object()".to_string(),

        // Interface — use interface(IID) if available
        TypeMeta::Interface { iid, .. } if !iid.is_empty() => {
            format!("DynWinRtType.interface(WinGuid.parse('{}'))", iid)
        }
        TypeMeta::Interface { .. } => "DynWinRtType.object()".to_string(),

        // RuntimeClass — preserve the full default-interface type signature.
        TypeMeta::RuntimeClass {
            namespace,
            name,
            default_interface,
        } => {
            let full_name = format!(
                "{}.{}",
                namespace,
                context.metadata_type_name(namespace, name)
            );
            match default_interface.as_deref() {
                Some(default) => format!(
                    "DynWinRtType.runtimeClass('{}', {})",
                    full_name,
                    ts_dynwinrt_type(context, default)
                ),
                None => "DynWinRtType.object()".to_string(),
            }
        }

        TypeMeta::Delegate { iid, .. } if !iid.is_empty() => {
            format!("DynWinRtType.delegate(WinGuid.parse('{iid}'))")
        }
        TypeMeta::Delegate { .. } => "DynWinRtType.object()".to_string(),

        // Async patterns — recursively expand inner types
        TypeMeta::AsyncOperation(inner) => {
            format!(
                "DynWinRtType.iAsyncOperation({})",
                ts_dynwinrt_type(context, inner)
            )
        }
        TypeMeta::AsyncOperationWithProgress(result, progress) => {
            format!(
                "DynWinRtType.iAsyncOperationWithProgress({}, {})",
                ts_dynwinrt_type(context, result),
                ts_dynwinrt_type(context, progress)
            )
        }
        TypeMeta::AsyncAction => "DynWinRtType.iAsyncAction()".to_string(),
        TypeMeta::AsyncActionWithProgress(progress) => {
            format!(
                "DynWinRtType.iAsyncActionWithProgress({})",
                ts_dynwinrt_type(context, progress)
            )
        }

        // Struct — named for correct IID signature, recursively expand fields.
        // HResult is special-cased: WinRT exposes it as a single-field struct,
        // but the runtime has a dedicated HResult kind whose deserialized value
        // (WinRTValue::HResult) is the only one .toNumber() / packStruct
        // helpers know how to unwrap. Emitting structType(...) here would cause
        // the napi binding to deliver a WinRTValue::Struct and panic on read.
        TypeMeta::Struct { name, .. } if name == "HResult" => "DynWinRtType.hresult()".to_string(),
        TypeMeta::Struct {
            namespace,
            name,
            fields,
        } => {
            let full_name = format!("{}.{}", namespace, name);
            let field_types: Vec<String> = fields
                .iter()
                .map(|f| ts_dynwinrt_type(context, &f.typ))
                .collect();
            format!(
                "DynWinRtType.structType('{}', [{}])",
                full_name,
                field_types.join(", ")
            )
        }

        // Array — recursively expand element type
        TypeMeta::Array(inner) => {
            format!(
                "DynWinRtType.arrayType({})",
                ts_dynwinrt_type(context, inner)
            )
        }

        // Enum — named for correct IID signature, with member values
        TypeMeta::Enum {
            namespace,
            name,
            members,
            underlying,
            ..
        } => {
            if context.can_reuse_shared_enum_type(namespace, name, underlying) {
                format!("{}(DynWinRtType)", ref_marker(&enum_type_export_name(name)))
            } else {
                let full_name = format!(
                    "{}.{}",
                    namespace,
                    context.metadata_type_name(namespace, name)
                );
                format_enum_type_expr("DynWinRtType", &full_name, members, underlying)
            }
        }

        // Parameterized — preserve generic type info for IID computation
        TypeMeta::Parameterized { piid, args, .. } => {
            if piid.is_empty() {
                "DynWinRtType.object()".to_string()
            } else {
                let arg_types: Vec<String> =
                    args.iter().map(|a| ts_dynwinrt_type(context, a)).collect();
                format!(
                    "DynWinRtType.parameterized(WinGuid.parse('{}'), [{}])",
                    piid,
                    arg_types.join(", ")
                )
            }
        }
    }
}

// ======================================================================
// Argument wrapping (TypeScript)
// ======================================================================

pub(crate) fn type_contains_ibuffer_input(typ: &TypeMeta) -> bool {
    if crate::codegen::winrt::is_ibuffer_type(typ) {
        return true;
    }
    match typ {
        TypeMeta::Array(inner) => type_contains_ibuffer_input(inner),
        TypeMeta::Parameterized { .. } => match CollectionInput::from_type(typ) {
            Some(CollectionInput::Vector(elem)) => type_contains_ibuffer_input(elem),
            // Map keys compare by COM IUnknown* identity and never auto-wrap Uint8Array.
            Some(CollectionInput::Map(_k, v) | CollectionInput::MapView(_k, v)) => {
                type_contains_ibuffer_input(v)
            }
            Some(CollectionInput::IterableMap(_k, v, pair)) => {
                type_contains_ibuffer_input(v) || type_contains_ibuffer_input(pair)
            }
            None => false,
        },
        _ => false,
    }
}

/// True when parameter `param_index` on `iface::method` is a COM-identity lookup
/// position (`IMap`/`IMapView` keys or `IVector`/`IVectorView::IndexOf`) where
/// auto-wrapping a `Uint8Array` into a fresh `IBuffer` would break identity
/// comparisons.
pub(crate) fn is_identity_lookup_param(
    iface: Option<&InterfaceMeta>,
    method: &MethodMeta,
    param_index: usize,
) -> bool {
    if param_index != 0 {
        return false;
    }
    let Some(piid) = iface.and_then(|i| i.generic_piid.as_deref()) else {
        return false;
    };
    if piid.eq_ignore_ascii_case("3c2925fe-8519-45c1-aa79-197b6718c1c1")
        || piid.eq_ignore_ascii_case("e480ce40-a338-4ada-adcf-272272e48cb9")
    {
        return matches!(
            method.name.as_str(),
            "Lookup" | "HasKey" | "Insert" | "Remove"
        );
    }
    if piid.eq_ignore_ascii_case("913337e9-11a1-4345-a3a2-4e7f956e222d")
        || piid.eq_ignore_ascii_case("bbe1fa4c-b0e3-4583-baef-1f1b2e483e56")
    {
        return method.name == "IndexOf";
    }
    false
}

fn type_contains_ireference_input(typ: &TypeMeta) -> bool {
    if ireference_inner_type(typ).is_some() {
        return true;
    }
    match typ {
        TypeMeta::Array(inner) => type_contains_ireference_input(inner),
        TypeMeta::Struct { fields, .. } => fields
            .iter()
            .any(|f| type_contains_ireference_input(&f.typ)),
        TypeMeta::Parameterized { args, .. } if CollectionInput::from_type(typ).is_some() => {
            args.iter().any(type_contains_ireference_input)
        }
        _ => false,
    }
}

// Packing an aggregate copies even borrowed interface fields into owning storage.
fn contains_com_storage(typ: &TypeMeta) -> bool {
    match typ {
        TypeMeta::Array(inner) => contains_com_storage(inner),
        TypeMeta::Struct { fields, .. } => fields.iter().any(|f| contains_com_storage(&f.typ)),
        TypeMeta::Interface { .. }
        | TypeMeta::Delegate { .. }
        | TypeMeta::Object
        | TypeMeta::RuntimeClass { .. }
        | TypeMeta::Parameterized { .. } => true,
        _ => false,
    }
}

pub(crate) fn type_needs_owned_inputs(typ: &TypeMeta) -> bool {
    type_contains_ibuffer_input(typ) || type_needs_owned_identity_inputs(typ)
}

pub(crate) fn type_needs_owned_identity_inputs(typ: &TypeMeta) -> bool {
    match typ {
        TypeMeta::Object | TypeMeta::RuntimeClass { .. } => true,
        TypeMeta::Array(_) | TypeMeta::Struct { .. } => contains_com_storage(typ),
        _ => type_contains_ireference_input(typ) || CollectionInput::from_type(typ).is_some(),
    }
}

pub(crate) fn params_need_owned_inputs(in_params: &[&crate::meta::ParamMeta]) -> bool {
    in_params.iter().any(|p| type_needs_owned_inputs(&p.typ))
}

pub(crate) fn params_need_owned_inputs_for_method(
    iface: Option<&InterfaceMeta>,
    method: &MethodMeta,
    in_params: &[&crate::meta::ParamMeta],
) -> bool {
    in_params.iter().enumerate().any(|(idx, p)| {
        if is_identity_lookup_param(iface, method, idx) {
            type_needs_owned_identity_inputs(&p.typ)
        } else {
            type_needs_owned_inputs(&p.typ)
        }
    })
}

pub(crate) fn build_args_expr(
    context: &JavaScriptProjectionContext,
    in_params: &[&crate::meta::ParamMeta],
) -> String {
    in_params
        .iter()
        .map(|p| wrap_arg(context, &to_camel_case(&p.name), &p.typ))
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn build_args_expr_for_method(
    context: &JavaScriptProjectionContext,
    iface: Option<&InterfaceMeta>,
    method: &MethodMeta,
    in_params: &[&crate::meta::ParamMeta],
) -> String {
    in_params
        .iter()
        .enumerate()
        .map(|(idx, p)| {
            let name = to_camel_case(&p.name);
            if is_identity_lookup_param(iface, method, idx) {
                wrap_identity_arg(context, &name, &p.typ)
            } else {
                wrap_arg(context, &name, &p.typ)
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn build_args_expr_owned(
    context: &JavaScriptProjectionContext,
    in_params: &[&crate::meta::ParamMeta],
    own_fn: &str,
) -> String {
    in_params
        .iter()
        .map(|p| wrap_owned_arg(context, &to_camel_case(&p.name), &p.typ, own_fn))
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn build_args_expr_owned_for_method(
    context: &JavaScriptProjectionContext,
    iface: Option<&InterfaceMeta>,
    method: &MethodMeta,
    in_params: &[&crate::meta::ParamMeta],
    own_fn: &str,
) -> String {
    in_params
        .iter()
        .enumerate()
        .map(|(idx, p)| {
            let name = to_camel_case(&p.name);
            if is_identity_lookup_param(iface, method, idx) {
                wrap_owned_identity_arg(context, &name, &p.typ, own_fn)
            } else {
                wrap_owned_arg(context, &name, &p.typ, own_fn)
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn array_element_kind(inner: &TypeMeta) -> JsArrayElementKind {
    match inner {
        TypeMeta::String => JsArrayElementKind::String,
        TypeMeta::Guid => JsArrayElementKind::Guid,
        TypeMeta::Bool => JsArrayElementKind::Boolean,
        TypeMeta::I64 | TypeMeta::U64 => JsArrayElementKind::BigInt,
        TypeMeta::I8
        | TypeMeta::U8
        | TypeMeta::I16
        | TypeMeta::U16
        | TypeMeta::I32
        | TypeMeta::U32
        | TypeMeta::F32
        | TypeMeta::F64
        | TypeMeta::Char16
        | TypeMeta::Enum { .. } => JsArrayElementKind::Number,
        TypeMeta::Struct { name, .. } if name == "HResult" => JsArrayElementKind::Number,
        TypeMeta::Struct { .. } => JsArrayElementKind::Struct,
        TypeMeta::RuntimeClass { .. }
        | TypeMeta::Interface { .. }
        | TypeMeta::Parameterized { .. } => JsArrayElementKind::Reference,
        TypeMeta::Object
        | TypeMeta::Array(_)
        | TypeMeta::Delegate { .. }
        | TypeMeta::AsyncAction
        | TypeMeta::AsyncActionWithProgress(_)
        | TypeMeta::AsyncOperation(_)
        | TypeMeta::AsyncOperationWithProgress(_, _) => JsArrayElementKind::Any,
    }
}

pub(crate) fn js_argument_kind(
    context: &JavaScriptProjectionContext,
    typ: &TypeMeta,
    known_types: &HashSet<String>,
    delegate_names: &HashSet<String>,
) -> Option<JsArgumentKind> {
    if let Some(inner) = ireference_inner_type(typ) {
        let inner_kind = js_argument_kind(context, inner, known_types, delegate_names)?;
        let (wrapper, iid_expr) = match typ {
            TypeMeta::Parameterized {
                namespace,
                name,
                piid,
                args,
            } => {
                let concrete = context.projected_parameterized_name(namespace, name, piid, args);
                let wrapper = known_types.contains(&concrete).then_some(concrete);
                let iid_expr =
                    (!piid.is_empty()).then(|| format!("{}.iid()", ts_dynwinrt_type(context, typ)));
                (wrapper, iid_expr)
            }
            _ => (None, None),
        };
        return Some(JsArgumentKind::Reference {
            inner: Box::new(inner_kind),
            wrapper,
            iid_expr,
        });
    }
    match typ {
        TypeMeta::String | TypeMeta::Guid => Some(JsArgumentKind::String),
        TypeMeta::Bool => Some(JsArgumentKind::Boolean),
        TypeMeta::I64 => Some(JsArgumentKind::BigInt { unsigned: false }),
        TypeMeta::U64 => Some(JsArgumentKind::BigInt { unsigned: true }),
        TypeMeta::I8
        | TypeMeta::U8
        | TypeMeta::I16
        | TypeMeta::U16
        | TypeMeta::I32
        | TypeMeta::U32
        | TypeMeta::F32
        | TypeMeta::F64
        | TypeMeta::Char16
        | TypeMeta::Enum { .. } => Some(JsArgumentKind::Number),
        TypeMeta::Struct { name, .. } if name == "HResult" => Some(JsArgumentKind::Number),
        TypeMeta::Array(inner) if matches!(inner.as_ref(), TypeMeta::U8) => {
            Some(JsArgumentKind::ByteArray)
        }
        TypeMeta::Array(inner) => {
            if let Some(typed_array) = super::method::scalar_typed_array_name(inner) {
                Some(JsArgumentKind::TypedArray(typed_array))
            } else {
                Some(JsArgumentKind::Array(array_element_kind(inner)))
            }
        }
        TypeMeta::Delegate { .. } => Some(JsArgumentKind::Delegate),
        TypeMeta::RuntimeClass { name, .. } => {
            if known_types.contains(name) && !delegate_names.contains(name) {
                let iid_expr = runtime_class_iid_const(context, typ).map(|(c, _)| c);
                Some(JsArgumentKind::NamedObject {
                    name: name.clone(),
                    iid_expr,
                })
            } else {
                Some(JsArgumentKind::Object)
            }
        }
        TypeMeta::Interface {
            namespace,
            name,
            iid,
        } => {
            if delegate_names.contains(name) {
                Some(JsArgumentKind::Delegate)
            } else if crate::codegen::winrt::is_ibuffer_interface(namespace, name, iid) {
                let wrapper = known_types.contains(name).then(|| name.clone());
                let iid_expr = (!iid.is_empty()).then(|| format!("WinGuid.parse('{iid}')"));
                Some(JsArgumentKind::Buffer { wrapper, iid_expr })
            } else if known_types.contains(name) {
                let iid_expr = (!iid.is_empty()).then(|| format!("WinGuid.parse('{iid}')"));
                Some(JsArgumentKind::NamedObject {
                    name: name.clone(),
                    iid_expr,
                })
            } else {
                Some(JsArgumentKind::Object)
            }
        }
        TypeMeta::Parameterized {
            namespace,
            name,
            piid,
            args,
        } => {
            let concrete = context.projected_parameterized_name(namespace, name, piid, args);
            if delegate_names.contains(&concrete) {
                return Some(JsArgumentKind::Delegate);
            }
            let wrapper = known_types.contains(&concrete).then_some(concrete);
            let iid_expr =
                (!piid.is_empty()).then(|| format!("{}.iid()", ts_dynwinrt_type(context, typ)));
            match CollectionInput::from_type(typ) {
                Some(CollectionInput::Vector(elem)) => Some(JsArgumentKind::Vector {
                    wrapper,
                    iid_expr,
                    element: array_element_kind(elem),
                }),
                Some(CollectionInput::Map(_, _) | CollectionInput::MapView(_, _)) => {
                    Some(JsArgumentKind::Map { wrapper, iid_expr })
                }
                Some(CollectionInput::IterableMap(_, _, _)) => {
                    Some(JsArgumentKind::IterableMap { wrapper, iid_expr })
                }
                None => wrapper
                    .map(|name| JsArgumentKind::NamedObject { name, iid_expr })
                    .or(Some(JsArgumentKind::Object)),
            }
        }
        TypeMeta::Struct { fields, .. } => Some(JsArgumentKind::Struct(
            fields.iter().map(|f| to_camel_case(&f.name)).collect(),
        )),
        TypeMeta::Object => Some(JsArgumentKind::BoxableObject),
        TypeMeta::AsyncAction
        | TypeMeta::AsyncActionWithProgress(_)
        | TypeMeta::AsyncOperation(_)
        | TypeMeta::AsyncOperationWithProgress(_, _) => None,
    }
}

pub(crate) fn runtime_class_iid_const(
    context: &JavaScriptProjectionContext,
    typ: &TypeMeta,
) -> Option<(String, String)> {
    let TypeMeta::RuntimeClass {
        namespace,
        name,
        default_interface,
    } = typ
    else {
        return None;
    };
    let iid = default_interface
        .as_deref()
        .and_then(|typ| ts_interface_iid(context, typ))?;
    let qualified = format!("{}_{}", namespace, name)
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    Some((format!("IID_ARG_{}", qualified), iid))
}

pub(crate) fn collect_runtime_class_iid_consts(
    context: &JavaScriptProjectionContext,
    typ: &TypeMeta,
    output: &mut Vec<(String, String)>,
) {
    if let Some(value) = runtime_class_iid_const(context, typ) {
        output.push(value);
    }
    match typ {
        TypeMeta::Parameterized { args, .. } => {
            for argument in args {
                collect_runtime_class_iid_consts(context, argument, output);
            }
        }
        TypeMeta::Array(inner)
        | TypeMeta::AsyncActionWithProgress(inner)
        | TypeMeta::AsyncOperation(inner) => {
            collect_runtime_class_iid_consts(context, inner, output);
        }
        TypeMeta::AsyncOperationWithProgress(result, progress) => {
            collect_runtime_class_iid_consts(context, result, output);
            collect_runtime_class_iid_consts(context, progress, output);
        }
        _ => {}
    }
}

pub(crate) fn wrap_arg(
    context: &JavaScriptProjectionContext,
    name: &str,
    typ: &TypeMeta,
) -> String {
    wrap_arg_impl(context, name, typ, None, true)
}

pub(crate) fn wrap_identity_arg(
    context: &JavaScriptProjectionContext,
    name: &str,
    typ: &TypeMeta,
) -> String {
    wrap_arg_impl(context, name, typ, None, false)
}

/// Like `wrap_arg`, but wraps every newly allocated temporary `DynWinRtValue`
/// with `{own_fn}(...)` so callers (such as collection `.create()` factories)
/// can deterministically release owned temporaries without re-reading `_obj`
/// getters or releasing caller-borrowed handles.
pub(crate) fn wrap_owned_arg(
    context: &JavaScriptProjectionContext,
    name: &str,
    typ: &TypeMeta,
    own_fn: &str,
) -> String {
    wrap_arg_impl(context, name, typ, Some(own_fn), true)
}

pub(crate) fn wrap_owned_identity_arg(
    context: &JavaScriptProjectionContext,
    name: &str,
    typ: &TypeMeta,
    own_fn: &str,
) -> String {
    wrap_arg_impl(context, name, typ, Some(own_fn), false)
}

fn mark_owned(expr: String, own_fn: Option<&str>) -> String {
    match own_fn {
        Some(f) => format!("{f}({expr})"),
        None => expr,
    }
}

fn pack_struct_to_value(
    context: &JavaScriptProjectionContext,
    struct_name: &str,
    value_expr: &str,
) -> String {
    let pack = super::structs::struct_pack_expr(context, struct_name);
    format!(
        "((_s) => {{ try {{ return _s.toValue(); }} finally {{ _s.release(); }} }})({pack}({value_expr}))"
    )
}

pub(super) fn temporary_array_value(array: &str) -> String {
    // Older addons do not expose early release for DynWinRtArray.
    format!("((_a) => {{ try {{ return _a.toValue(); }} finally {{ _a.release?.(); }} }})({array})")
}

fn wrap_arg_impl(
    context: &JavaScriptProjectionContext,
    name: &str,
    typ: &TypeMeta,
    own_fn: Option<&str>,
    allow_ibuffer_auto_wrap: bool,
) -> String {
    if let Some(inner) = ireference_inner_type(typ) {
        let value_type = ts_dynwinrt_type(context, inner);
        let wrapped = wrap_reference_value(context, "value", inner);
        let null_val = mark_owned("DynWinRtValue.nullValue()".into(), own_fn);
        let boxed = mark_owned(
            format!(
                "((_p) => {{ try {{ return DynWinRtValue.boxReference(_p, {value_type}); }} finally {{ _p.release(); }} }})({wrapped})"
            ),
            own_fn,
        );
        return format!(
            "((value) => value == null ? {null_val} : value instanceof DynWinRtValue ? value : value?._obj ?? {boxed})({name})"
        );
    }

    match typ {
        TypeMeta::String => mark_owned(format!("DynWinRtValue.hstring({})", name), own_fn),
        TypeMeta::Bool => mark_owned(format!("DynWinRtValue.boolValue({})", name), own_fn),
        TypeMeta::Enum { underlying, .. } => wrap_arg_impl(
            context,
            &normalize_unsigned_flags(context, name, typ),
            underlying,
            own_fn,
            allow_ibuffer_auto_wrap,
        ),
        TypeMeta::I32 | TypeMeta::I8 | TypeMeta::U8 | TypeMeta::Char16 => {
            mark_owned(format!("DynWinRtValue.i32({})", name), own_fn)
        }
        TypeMeta::U32 => mark_owned(format!("DynWinRtValue.u32({})", name), own_fn),
        TypeMeta::I16 => mark_owned(format!("DynWinRtValue.i16({})", name), own_fn),
        TypeMeta::U16 => mark_owned(format!("DynWinRtValue.u16({})", name), own_fn),
        TypeMeta::I64 => mark_owned(format!("DynWinRtValue.i64({})", name), own_fn),
        TypeMeta::U64 => mark_owned(format!("DynWinRtValue.u64({})", name), own_fn),
        TypeMeta::F32 => mark_owned(format!("DynWinRtValue.f32({})", name), own_fn),
        TypeMeta::F64 => mark_owned(format!("DynWinRtValue.f64({})", name), own_fn),
        TypeMeta::Guid => mark_owned(
            format!("DynWinRtValue.guid(WinGuid.parse({}))", name),
            own_fn,
        ),
        TypeMeta::RuntimeClass { .. } => runtime_class_wrap_expr_impl(context, name, typ, own_fn),
        typ if allow_ibuffer_auto_wrap && crate::codegen::winrt::is_ibuffer_type(typ) => {
            let null_val = mark_owned("DynWinRtValue.nullValue()".into(), own_fn);
            let from_buf = mark_owned(format!("DynWinRtValue.fromBuffer({name})"), own_fn);
            let is_typed = ref_marker("isTypedArray");
            format!(
                "({name} == null ? {null_val} : {is_typed}({name}, 'Uint8Array') ? {from_buf} : _unwrap({name}))"
            )
        }
        TypeMeta::Object => {
            let box_obj = ref_marker("boxOwnedObject");
            let own = own_fn.unwrap_or("_v => _v");
            format!("{box_obj}(toWinrtObject, DynWinRtValue, {name}, {own})")
        }
        TypeMeta::Interface { .. } | TypeMeta::Delegate { .. } => {
            let null_val = mark_owned("DynWinRtValue.nullValue()".into(), own_fn);
            format!("({name} == null ? {null_val} : _unwrap({name}))")
        }
        TypeMeta::Parameterized { .. } => {
            // For vector-like collections, auto-wrap JS arrays at runtime.
            //
            // createVector returns a SingleThreadedVector whose identity vtable
            // is IIterable<T> (sibling of IVector/IVectorView, not parent). If
            // the method parameter is IVector<T> or IVectorView<T>, we must QI
            // to that specific interface so the correct vtable pointer (with
            // the right method slots) is forwarded to WinRT — otherwise WinRT
            // reads the wrong vtable slots and the renderer crashes natively.
            match CollectionInput::from_type(typ) {
                Some(CollectionInput::Vector(elem)) => {
                    let elem_type = ts_dynwinrt_type(context, elem);
                    let item_wrap = vector_item_wrap_expr_impl(context, "_i", elem, own_fn, true);
                    let target_iid_expr = format!("{}.iid()", ts_dynwinrt_type(context, typ));
                    let reference =
                        nullable_reference_cast_expr_impl(name, &target_iid_expr, own_fn);
                    let null_val = mark_owned("DynWinRtValue.nullValue()".into(), own_fn);
                    let vector_expr = mark_owned(
                        format!(
                            "((value) => {{ try {{ return value.cast({target_iid_expr}); }} finally {{ value.release(); }} }})(DynWinRtValue.createVector({name}.map(_i => {item_wrap}), {elem_type}))"
                        ),
                        own_fn,
                    );
                    format!(
                        "({name} === null ? {null_val} : Array.isArray({name}) ? {vector_expr} : {reference})"
                    )
                }
                Some(CollectionInput::Map(key, value) | CollectionInput::MapView(key, value)) => {
                    let key_type = ts_dynwinrt_type(context, key);
                    let val_type = ts_dynwinrt_type(context, value);
                    // Map keys compare by COM identity: never auto-wrap Uint8Array as IBuffer.
                    let k_wrap = vector_item_wrap_expr_impl(context, "_k", key, own_fn, false);
                    let v_wrap = vector_item_wrap_expr_impl(context, "_v", value, own_fn, true);
                    let target_iid_expr = format!("{}.iid()", ts_dynwinrt_type(context, typ));
                    let reference =
                        nullable_reference_cast_expr_impl(name, &target_iid_expr, own_fn);
                    let null_val = mark_owned("DynWinRtValue.nullValue()".into(), own_fn);
                    let map = format!(
                        "DynWinRtValue.createMap([...{name}.keys()].map(_k => {k_wrap}), [...{name}.values()].map(_v => {v_wrap}), {key_type}, {val_type})"
                    );
                    let collection = if let Some(TypeMeta::Parameterized {
                        namespace,
                        name,
                        piid,
                        args,
                    }) = CollectionInput::map_view_source(typ)
                    {
                        let source = ref_marker(
                            &context.projected_parameterized_name(&namespace, &name, &piid, &args),
                        );
                        let release = ref_marker("releaseProjected");
                        // GetView owns a separate snapshot; QI cannot manufacture that identity.
                        // When `own_fn` is present (e.g. collection `.create()`), `_owned` releases
                        // the snapshot deterministically in `finally`, so keep it out of any active
                        // `ProjectedLifetimeScope`. For ordinary method calls (`own_fn == None`),
                        // leave it tracked so `scope.dispose()` releases the temporary snapshot.
                        let get_view_expr = if own_fn.is_some() {
                            let without_scope = ref_marker("withoutProjectedLifetimeScope");
                            format!("{without_scope}(() => map.getView()._obj)")
                        } else {
                            "map.getView()._obj".to_string()
                        };
                        mark_owned(
                            format!(
                                "((value) => {{ let map; try {{ map = {source}.from(value); return {get_view_expr}; }} finally {{ if (map) {release}(map); value.release(); }} }})({map})"
                            ),
                            own_fn,
                        )
                    } else {
                        mark_owned(
                            format!(
                                "((value) => {{ try {{ return value.cast({target_iid_expr}); }} finally {{ value.release(); }} }})({map})"
                            ),
                            own_fn,
                        )
                    };
                    format!(
                        "({name} === null ? {null_val} : {name} instanceof Map ? {collection} : {reference})"
                    )
                }
                Some(CollectionInput::IterableMap(key, value, pair)) => {
                    let key_type = ts_dynwinrt_type(context, key);
                    let val_type = ts_dynwinrt_type(context, value);
                    let k_wrap = wrap_owned_identity_arg(context, "_k", key, "_own");
                    let v_wrap = wrap_owned_arg(context, "_v", value, "_own");
                    let pair_type = ts_dynwinrt_type(context, pair);
                    let pair_wrap = wrap_owned_arg(context, "_i", pair, "_own");
                    let target_iid_expr = format!("{}.iid()", ts_dynwinrt_type(context, typ));
                    let reference =
                        nullable_reference_cast_expr_impl(name, &target_iid_expr, own_fn);
                    let null_val = mark_owned("DynWinRtValue.nullValue()".into(), own_fn);
                    let map_expr = mark_owned(
                        format!(
                            "(() => {{ const _keys = []; const _values = []; const _owned = []; const _own = (w) => (_owned.push(w), w); let _map; try {{ for (const [_k, _v] of {name}.entries()) {{ _keys.push({k_wrap}); _values.push({v_wrap}); }} _map = DynWinRtValue.createMap(_keys, _values, {key_type}, {val_type}); return _map.cast({target_iid_expr}); }} finally {{ _map?.release(); for (let _j = 0; _j < _owned.length; _j++) _owned[_j].release(); }} }})()"
                        ),
                        own_fn,
                    );
                    let vector_expr = mark_owned(
                        format!(
                            "(() => {{ const _items = []; const _owned = []; const _own = (w) => (_owned.push(w), w); let _vec; try {{ for (let _idx = 0; _idx < {name}.length; _idx++) {{ const _i = {name}[_idx]; _items.push({pair_wrap}); }} _vec = DynWinRtValue.createVector(_items, {pair_type}); return _vec.cast({target_iid_expr}); }} finally {{ _vec?.release(); for (let _j = 0; _j < _owned.length; _j++) _owned[_j].release(); }} }})()"
                        ),
                        own_fn,
                    );
                    format!(
                        "({name} === null ? {null_val} : {name} instanceof Map ? {map_expr} : Array.isArray({name}) ? {vector_expr} : {reference})"
                    )
                }
                None => {
                    let null_val = mark_owned("DynWinRtValue.nullValue()".into(), own_fn);
                    format!("({name} == null ? {null_val} : _unwrap({name}))")
                }
            }
        }
        TypeMeta::Array(inner) => {
            // Accept DynWinRtArray (.toValue()), matching JS TypedArray (single-memcpy
            // fast path for numeric scalars, cross-realm safe via `isTypedArray`),
            // and plain JS array.
            if let Some((typed_array, from_typed, from_values)) = match inner.as_ref() {
                TypeMeta::I8 => Some(("Int8Array", "fromInt8Array", "fromI8Values")),
                TypeMeta::U8 => Some(("Uint8Array", "fromUint8Array", "fromU8Values")),
                TypeMeta::I16 => Some(("Int16Array", "fromInt16Array", "fromI16Values")),
                TypeMeta::U16 => Some(("Uint16Array", "fromUint16Array", "fromU16Values")),
                TypeMeta::I32 => Some(("Int32Array", "fromInt32Array", "fromI32Values")),
                TypeMeta::U32 => Some(("Uint32Array", "fromUint32Array", "fromU32Values")),
                TypeMeta::F32 => Some(("Float32Array", "fromFloat32Array", "fromF32Values")),
                TypeMeta::F64 => Some(("Float64Array", "fromFloat64Array", "fromF64Values")),
                TypeMeta::I64 => Some(("BigInt64Array", "fromBigInt64Array", "fromI64Values")),
                TypeMeta::U64 => Some(("BigUint64Array", "fromBigUint64Array", "fromU64Values")),
                _ => None,
            } {
                let is_typed = ref_marker("isTypedArray");
                let typed = temporary_array_value(&format!("DynWinRtArray.{from_typed}({name})"));
                let plain = temporary_array_value(&format!("DynWinRtArray.{from_values}({name})"));
                return mark_owned(
                    format!(
                        "({is_typed}({name}, '{typed_array}') ? {typed} : Array.isArray({name}) ? {plain} : {name}.toValue())"
                    ),
                    own_fn,
                );
            }
            let array_input = normalize_unsigned_flags_array(context, name, inner);
            let from_array_expr = match inner.underlying_type() {
                TypeMeta::I8 => format!("DynWinRtArray.fromI8Values({name})"),
                TypeMeta::U8 => format!("DynWinRtArray.fromU8Values({name})"),
                TypeMeta::I16 => format!("DynWinRtArray.fromI16Values({name})"),
                TypeMeta::U16 | TypeMeta::Char16 => format!("DynWinRtArray.fromU16Values({name})"),
                TypeMeta::I32 => {
                    format!("DynWinRtArray.fromI32Values({name})")
                }
                TypeMeta::Struct {
                    name: struct_name, ..
                } if struct_name == "HResult" => {
                    format!("DynWinRtArray.fromHresultValues({name})")
                }
                TypeMeta::U32 => format!("DynWinRtArray.fromU32Values({array_input})"),
                TypeMeta::I64 => format!("DynWinRtArray.fromI64Values({name})"),
                TypeMeta::U64 => format!("DynWinRtArray.fromU64Values({name})"),
                TypeMeta::F32 => format!("DynWinRtArray.fromF32Values({name})"),
                TypeMeta::F64 => format!("DynWinRtArray.fromF64Values({name})"),
                TypeMeta::String => format!("DynWinRtArray.fromStringValues({name})"),
                _ => {
                    // Object types: wrap via DynWinRtArray.fromObjectValues so the
                    // ABI receives a native WinRTValue::Array (PassArray) rather
                    // than an IVector COM object. Required for `T[]` in-params
                    // where T is a runtime class or interface.
                    let elem_type = ts_dynwinrt_type(context, inner);
                    let item_wrap = vector_item_wrap_expr_impl(context, "_i", inner, own_fn, true);
                    let pass_array = mark_owned(
                        temporary_array_value(&format!(
                            "DynWinRtArray.fromObjectValues({name}.map(_i => {item_wrap}), {elem_type})"
                        )),
                        own_fn,
                    );
                    return format!("(Array.isArray({name}) ? {pass_array} : _unwrap({name}))");
                }
            };
            let plain = temporary_array_value(&from_array_expr);
            mark_owned(
                format!("(Array.isArray({name}) ? {plain} : {name}.toValue())"),
                own_fn,
            )
        }
        TypeMeta::Struct {
            name: struct_name, ..
        } if struct_name == "HResult" => {
            mark_owned(format!("DynWinRtValue.hresult({})", name), own_fn)
        }
        TypeMeta::Struct {
            name: struct_name, ..
        } => mark_owned(pack_struct_to_value(context, struct_name, name), own_fn),
        _ => name.to_string(),
    }
}

fn wrap_reference_value(
    context: &JavaScriptProjectionContext,
    name: &str,
    typ: &TypeMeta,
) -> String {
    match typ {
        TypeMeta::Bool => format!("DynWinRtValue.boolValue({})", name),
        TypeMeta::I8 => format!("DynWinRtValue.i8Value({})", name),
        TypeMeta::U8 => format!("DynWinRtValue.u8Value({})", name),
        TypeMeta::I16 => format!("DynWinRtValue.i16({})", name),
        TypeMeta::U16 | TypeMeta::Char16 => format!("DynWinRtValue.u16({})", name),
        TypeMeta::I32 => format!("DynWinRtValue.i32({})", name),
        TypeMeta::U32 => format!("DynWinRtValue.u32({})", name),
        TypeMeta::I64 => format!("DynWinRtValue.i64({})", name),
        TypeMeta::U64 => format!("DynWinRtValue.u64({})", name),
        TypeMeta::F32 => format!("DynWinRtValue.f32({})", name),
        TypeMeta::F64 => format!("DynWinRtValue.f64({})", name),
        TypeMeta::String => format!("DynWinRtValue.hstring({})", name),
        TypeMeta::Guid => format!("DynWinRtValue.guid(WinGuid.parse({}))", name),
        TypeMeta::Enum { .. } => format!(
            "DynWinRtValue.enumValue({}, {})",
            ts_dynwinrt_type(context, typ),
            normalize_unsigned_flags(context, name, typ)
        ),
        TypeMeta::Struct {
            name: struct_name, ..
        } if struct_name == "HResult" => format!("DynWinRtValue.hresult({})", name),
        TypeMeta::Struct {
            name: struct_name, ..
        } => pack_struct_to_value(context, struct_name, name),
        _ => panic!("unsupported IReference inner type: {:?}", typ),
    }
}

fn nullable_reference_cast_expr_impl(name: &str, iid: &str, own_fn: Option<&str>) -> String {
    let cast = mark_owned(format!("value.cast({iid})"), own_fn);
    format!(
        "((value) => value instanceof DynWinRtValue && value.isNull() ? value : {cast})(_unwrap({name}))"
    )
}

fn runtime_class_wrap_expr_impl(
    context: &JavaScriptProjectionContext,
    name: &str,
    typ: &TypeMeta,
    own_fn: Option<&str>,
) -> String {
    let null_val = mark_owned("DynWinRtValue.nullValue()".into(), own_fn);
    let value = runtime_class_iid_const(context, typ)
        .map(|(iid, _)| {
            let cast_fallback = nullable_reference_cast_expr_impl(name, &iid, own_fn);
            if let TypeMeta::RuntimeClass {
                namespace,
                name: cls_name,
                ..
            } = typ
                && context.is_sealed_runtime_class(namespace, cls_name)
            {
                let cls_ref = ref_marker(cls_name);
                format!("{name} instanceof {cls_ref} ? {name}._obj : {cast_fallback}")
            } else {
                cast_fallback
            }
        })
        .unwrap_or_else(|| format!("_unwrap({})", name));
    format!("({name} == null ? {null_val} : {value})")
}

#[cfg(test)]
fn vector_item_wrap_expr(
    context: &JavaScriptProjectionContext,
    var: &str,
    elem: &TypeMeta,
) -> String {
    vector_item_wrap_expr_impl(context, var, elem, None, true)
}

/// Generate the JS expression to wrap a single element for createVector/createMap.
/// For structs, uses pack function; for primitives, wraps as DynWinRtValue; for objects, _unwrap.
fn vector_item_wrap_expr_impl(
    context: &JavaScriptProjectionContext,
    var: &str,
    elem: &TypeMeta,
    own_fn: Option<&str>,
    allow_ibuffer_auto_wrap: bool,
) -> String {
    if ireference_inner_type(elem).is_some() {
        return wrap_arg_impl(context, var, elem, own_fn, allow_ibuffer_auto_wrap);
    }
    if allow_ibuffer_auto_wrap && crate::codegen::winrt::is_ibuffer_type(elem) {
        return wrap_arg_impl(context, var, elem, own_fn, true);
    }
    match elem {
        TypeMeta::Struct { name, .. } if name == "HResult" => {
            mark_owned(format!("DynWinRtValue.hresult({})", var), own_fn)
        }
        TypeMeta::Struct { name, .. } if name != "HResult" => {
            mark_owned(pack_struct_to_value(context, name, var), own_fn)
        }
        TypeMeta::String => mark_owned(format!("DynWinRtValue.hstring({})", var), own_fn),
        TypeMeta::Bool => mark_owned(format!("DynWinRtValue.boolValue({})", var), own_fn),
        TypeMeta::Enum { underlying, .. } => vector_item_wrap_expr_impl(
            context,
            &normalize_unsigned_flags(context, var, elem),
            underlying,
            own_fn,
            allow_ibuffer_auto_wrap,
        ),
        TypeMeta::I32 | TypeMeta::I8 | TypeMeta::U8 | TypeMeta::Char16 => {
            mark_owned(format!("DynWinRtValue.i32({})", var), own_fn)
        }
        TypeMeta::U32 => mark_owned(format!("DynWinRtValue.u32({})", var), own_fn),
        TypeMeta::I16 => mark_owned(format!("DynWinRtValue.i16({})", var), own_fn),
        TypeMeta::U16 => mark_owned(format!("DynWinRtValue.u16({})", var), own_fn),
        TypeMeta::I64 => mark_owned(format!("DynWinRtValue.i64({})", var), own_fn),
        TypeMeta::U64 => mark_owned(format!("DynWinRtValue.u64({})", var), own_fn),
        TypeMeta::F32 => mark_owned(format!("DynWinRtValue.f32({})", var), own_fn),
        TypeMeta::F64 => mark_owned(format!("DynWinRtValue.f64({})", var), own_fn),
        TypeMeta::Guid => mark_owned(
            format!("DynWinRtValue.guid(WinGuid.parse({}))", var),
            own_fn,
        ),
        TypeMeta::RuntimeClass { .. } => runtime_class_wrap_expr_impl(context, var, elem, own_fn),
        TypeMeta::Object => {
            let box_obj = ref_marker("boxOwnedObject");
            let own = own_fn.unwrap_or("_v => _v");
            format!("{box_obj}(toWinrtObject, DynWinRtValue, {var}, {own})")
        }
        typ if CollectionInput::from_type(typ).is_some() => {
            let iid = format!("{}.iid()", ts_dynwinrt_type(context, typ));
            let reference = nullable_reference_cast_expr_impl(var, &iid, own_fn);
            let null_val = mark_owned("DynWinRtValue.nullValue()".into(), own_fn);
            format!("({var} === null ? {null_val} : {reference})")
        }
        _ => {
            let null_val = mark_owned("DynWinRtValue.nullValue()".into(), own_fn);
            format!("({0} == null ? {null_val} : _unwrap({0}))", var)
        }
    }
}

pub(crate) fn is_unsigned_flags(typ: &TypeMeta) -> bool {
    matches!(
        typ,
        TypeMeta::Enum {
            underlying,
            is_flags: true,
            ..
        } if matches!(underlying.as_ref(), TypeMeta::U32)
    )
}

pub(crate) fn normalize_unsigned_flags(
    context: &JavaScriptProjectionContext,
    value: &str,
    typ: &TypeMeta,
) -> String {
    if is_unsigned_flags(typ) {
        format!("{}({value})", context.flags_helper)
    } else {
        value.to_string()
    }
}

pub(crate) fn normalize_unsigned_flags_array(
    context: &JavaScriptProjectionContext,
    value: &str,
    element: &TypeMeta,
) -> String {
    if is_unsigned_flags(element) {
        format!("{value}.map(item => {}(item))", context.flags_helper)
    } else {
        value.to_string()
    }
}

// ======================================================================
// Return conversion (TypeScript)
// ======================================================================

/// Marker prefix for cross-file lazy sibling references in emitted JS body strings.
/// See `render_js::resolve_ref_markers` for how these get resolved to target-specific
/// output shapes (e.g. `__DWRT_REF__X__` → `X` in ESM, `(__get_X())` in CJS-lazy).
pub const REF_MARKER_PREFIX: &str = "__DWRT_REF__";
pub const REF_MARKER_SUFFIX: &str = "__";

/// Wrap a bare class/struct/interface identifier in the marker syntax that
/// render_js later resolves per target. Callers use this whenever they emit a
/// cross-file type name into a pre-computed body string, so the renderer can
/// dispatch by target without doing JS tokenization.
pub fn ref_marker(name: &str) -> String {
    format!("{}{}{}", REF_MARKER_PREFIX, name, REF_MARKER_SUFFIX)
}

/// Resolve a type name for embedding in generated JS. Always wraps the name in
/// a `__DWRT_REF__<name>__` marker that the render layer translates per target
/// (real identifier for ESM or same-file self references, `(__get_X())` for
/// CJS cross-file lazy references). The renderer does the sibling-vs-self
/// disambiguation via the file's import set — this function is deliberately
/// context-free so it doesn't need `imported_names` plumbed through every
/// projection call site.
///
/// The `deferred` parameter is preserved for caller compatibility but is
/// unused for JavaScript emission.
pub(crate) fn resolve_type_name(name: &str, _deferred: &HashSet<String>) -> String {
    ref_marker(name)
}

fn wrap_nullable_class_return(expr: &str, wrapper: &str) -> String {
    format!(
        "((v) => v.isNull() ? null : {}._fromNative(v))({})",
        wrapper, expr
    )
}

fn wrap_nullable_exact_class_return(expr: &str, wrapper: &str) -> String {
    format!(
        "((v) => v.isNull() ? null : {}._fromNativeExact(v))({})",
        wrapper, expr
    )
}

pub(crate) fn can_use_exact_sealed_return(
    context: &JavaScriptProjectionContext,
    typ: &TypeMeta,
) -> bool {
    let TypeMeta::RuntimeClass {
        namespace,
        name,
        default_interface,
    } = typ
    else {
        return false;
    };
    context.is_sealed_runtime_class(namespace, name)
        && default_interface
            .as_deref()
            .and_then(|di| ts_interface_iid(context, di))
            .is_some()
}

fn wrap_nullable_interface_return(expr: &str, wrapper: &str) -> String {
    format!("((v) => v.isNull() ? null : new {}(v))({})", wrapper, expr)
}

fn wrap_nullable_parameterized_return(expr: &str, wrapper: &str) -> String {
    format!(
        "((v) => v.isNull() ? null : {}._fromOwned(v))({})",
        wrapper, expr
    )
}

fn unwrap_nullable_return(expr: &str) -> String {
    format!("((v) => v.isNull() ? null : v)({})", expr)
}

fn unwrap_nullable_reference_return(expr: &str, wrapper: &str) -> String {
    let release = ref_marker("releaseProjected");
    format!(
        "((v) => {{ if (v.isNull()) return null; const _ref = {wrapper}._fromOwned(v); try {{ return _ref.value; }} finally {{ {release}(_ref); }} }})({expr})"
    )
}

/// Convert an array return expression to the appropriate JS array type.
pub(crate) fn convert_array_return(
    context: &JavaScriptProjectionContext,
    arr_expr: &str,
    inner: &TypeMeta,
    known_types: &HashSet<String>,
    deferred: &HashSet<String>,
) -> String {
    if context.delegate_name(inner).is_some() {
        return format!("{arr_expr}.toValues().map(v => v.isNull() ? null : v)");
    }
    if ireference_inner_type(inner).is_some() {
        let value = convert_return(context, "v", Some(inner), false, known_types, deferred);
        return format!("{arr_expr}.toValues().map(v => {value})");
    }
    match inner {
        TypeMeta::I8 => format!("{}.toI8Vec()", arr_expr),
        // U8 returns: hand back a Node Buffer (Uint8Array view), avoiding the
        // ~8x V8 heap blow-up of an Array<number>. Buffer is assignment-
        // compatible with Uint8Array and works with `Array.from(...)`,
        // `Buffer.from(...)`, indexing, and `.length`.
        TypeMeta::U8 => format!("{}.toBuffer()", arr_expr),
        TypeMeta::I16 => format!("{}.toI16Vec()", arr_expr),
        TypeMeta::U16 | TypeMeta::Char16 => format!("{}.toU16Vec()", arr_expr),
        TypeMeta::Enum { underlying, .. } => {
            convert_array_return(context, arr_expr, underlying, known_types, deferred)
        }
        TypeMeta::I32 => format!("{}.toI32Vec()", arr_expr),
        TypeMeta::U32 => format!("{}.toU32Vec()", arr_expr),
        TypeMeta::I64 => format!("{}.toI64Vec()", arr_expr),
        TypeMeta::U64 => format!("{}.toU64Vec()", arr_expr),
        TypeMeta::F32 => format!("{}.toF32Vec()", arr_expr),
        TypeMeta::F64 => format!("{}.toF64Vec()", arr_expr),
        TypeMeta::Bool => format!("{}.toValues().map(v => v.toBool())", arr_expr),
        TypeMeta::String => format!("{}.toStringVec()", arr_expr),
        TypeMeta::Guid => format!("{}.toValues().map(v => v.toString())", arr_expr),
        TypeMeta::Struct { name, .. } if name == "HResult" => format!("{}.toI32Vec()", arr_expr),
        TypeMeta::Struct { name, .. } => {
            let unpack = super::structs::struct_unpack_expr(context, name);
            format!("{}.toValues().map(v => {}(v))", arr_expr, unpack)
        }
        typ @ TypeMeta::RuntimeClass {
            namespace, name, ..
        } if known_types.contains(name) => {
            let r = resolve_type_name(name, deferred);
            if context.is_unsealed_runtime_class(namespace, name) {
                let full_lit =
                    serde_json::to_string(&context.runtime_class_full_name(namespace, name))
                        .expect("runtime class full name");
                let project_cls = ref_marker("projectOwnedClass");
                format!(
                    "{}.toValues().map(v => {}(v, {}, {}))",
                    arr_expr, project_cls, full_lit, r
                )
            } else if can_use_exact_sealed_return(context, typ) {
                format!(
                    "{}.toValues().map(v => v.isNull() ? null : {}._fromNativeExact(v))",
                    arr_expr, r
                )
            } else {
                format!(
                    "{}.toValues().map(v => v.isNull() ? null : {}._fromNative(v))",
                    arr_expr, r
                )
            }
        }
        TypeMeta::Interface { name, .. } if known_types.contains(name) => {
            let r = resolve_type_name(name, deferred);
            format!(
                "{}.toValues().map(v => v.isNull() ? null : new {}(v))",
                arr_expr, r
            )
        }
        TypeMeta::Parameterized {
            namespace,
            name,
            piid,
            args,
        } => {
            let concrete = context.projected_parameterized_name(namespace, name, piid, args);
            if known_types.contains(&concrete) {
                let r = resolve_type_name(&concrete, deferred);
                format!(
                    "{}.toValues().map(v => v.isNull() ? null : {}._fromOwned(v))",
                    arr_expr, r
                )
            } else {
                format!("{}.toValues().map(v => v.isNull() ? null : v)", arr_expr)
            }
        }
        TypeMeta::Object => {
            if context.raw_object_returns() {
                format!("{}.toValues().map(v => v.isNull() ? null : v)", arr_expr)
            } else {
                let project_obj = ref_marker("projectOwnedObject");
                format!("{}.toValues().map(v => {}(v))", arr_expr, project_obj)
            }
        }
        TypeMeta::RuntimeClass { .. } | TypeMeta::Interface { .. } => {
            format!("{}.toValues().map(v => v.isNull() ? null : v)", arr_expr)
        }
        _ => format!("{}.toValues()", arr_expr),
    }
}

pub(crate) fn convert_return(
    context: &JavaScriptProjectionContext,
    expr: &str,
    return_type: Option<&TypeMeta>,
    is_async: bool,
    known_types: &HashSet<String>,
    deferred: &HashSet<String>,
) -> String {
    convert_return_impl(
        context,
        expr,
        return_type,
        is_async,
        known_types,
        deferred,
        true,
    )
}

/// Like `convert_return`, but leaves the source `DynWinRtValue` handle
/// unreleased when projecting `Object` or unsealed runtime-class values.
/// Used inside `projectDelegateValues` (`own(...)`), which already owns
/// single-release and rollback responsibility for the carrier slot.
pub(crate) fn convert_return_borrowed(
    context: &JavaScriptProjectionContext,
    expr: &str,
    return_type: Option<&TypeMeta>,
    known_types: &HashSet<String>,
    deferred: &HashSet<String>,
) -> String {
    convert_return_impl(
        context,
        expr,
        return_type,
        false,
        known_types,
        deferred,
        false,
    )
}

fn convert_return_impl(
    context: &JavaScriptProjectionContext,
    expr: &str,
    return_type: Option<&TypeMeta>,
    is_async: bool,
    known_types: &HashSet<String>,
    deferred: &HashSet<String>,
    release_source: bool,
) -> String {
    if is_async {
        let inner_type = match return_type {
            Some(TypeMeta::AsyncOperation(inner)) => Some(inner.as_ref()),
            Some(TypeMeta::AsyncOperationWithProgress(inner, _)) => Some(inner.as_ref()),
            _ => None,
        };
        let awaited = format!("(await {}.toPromise())", expr);
        return convert_return_impl(
            context,
            &awaited,
            inner_type,
            false,
            known_types,
            deferred,
            release_source,
        );
    }
    match return_type {
        Some(TypeMeta::String) | Some(TypeMeta::Guid) => format!("{}.toString()", expr),
        Some(
            TypeMeta::I8
            | TypeMeta::U8
            | TypeMeta::I16
            | TypeMeta::U16
            | TypeMeta::Char16
            | TypeMeta::I32
            | TypeMeta::U32,
        ) => format!("{}.toNumber()", expr),
        Some(TypeMeta::I64) => format!("{}.toI64Bigint()", expr),
        Some(TypeMeta::U64) => format!("{}.toU64Bigint()", expr),
        Some(TypeMeta::F32 | TypeMeta::F64) => format!("{}.toF64()", expr),
        Some(TypeMeta::Bool) => format!("{}.toBool()", expr),
        Some(TypeMeta::Enum { .. }) => format!("{}.toNumber()", expr),
        Some(
            typ @ TypeMeta::Parameterized {
                namespace,
                name,
                piid,
                args,
            },
        ) if ireference_inner_type(typ).is_some() => {
            let concrete = context.projected_parameterized_name(namespace, name, piid, args);
            let wrapper = resolve_type_name(&concrete, deferred);
            unwrap_nullable_reference_return(expr, &wrapper)
        }
        Some(
            typ @ TypeMeta::RuntimeClass {
                namespace, name, ..
            },
        ) if known_types.contains(name) => {
            let r = resolve_type_name(name, deferred);
            if context.is_unsealed_runtime_class(namespace, name) {
                let full_lit =
                    serde_json::to_string(&context.runtime_class_full_name(namespace, name))
                        .expect("runtime class full name");
                let helper = if release_source {
                    "projectOwnedClass"
                } else {
                    "projectBorrowedClass"
                };
                format!("{}({}, {}, {})", ref_marker(helper), expr, full_lit, r)
            } else if release_source {
                if can_use_exact_sealed_return(context, typ) {
                    wrap_nullable_exact_class_return(expr, &r)
                } else {
                    wrap_nullable_class_return(expr, &r)
                }
            } else {
                format!(
                    "((v) => v.isNull() ? null : {}._fromNativeBorrowed(v))({})",
                    r, expr
                )
            }
        }
        Some(TypeMeta::Struct { name, .. }) if name == "HResult" => format!("{}.toNumber()", expr),
        Some(TypeMeta::Struct { name, .. }) => {
            let unpack = super::structs::struct_unpack_expr(context, name);
            format!("{}({})", unpack, expr)
        }
        Some(TypeMeta::Object) => {
            if context.raw_object_returns() {
                unwrap_nullable_return(expr)
            } else {
                let helper = if release_source {
                    "projectOwnedObject"
                } else {
                    "projectBorrowedObject"
                };
                format!("{}({})", ref_marker(helper), expr)
            }
        }
        Some(TypeMeta::Delegate { .. }) => unwrap_nullable_return(expr),
        Some(TypeMeta::Interface { name, .. }) if known_types.contains(name) => {
            let r = resolve_type_name(name, deferred);
            wrap_nullable_interface_return(expr, &r)
        }
        Some(TypeMeta::Parameterized {
            namespace,
            name,
            piid,
            args,
        }) => {
            let concrete = context.projected_parameterized_name(namespace, name, piid, args);
            if known_types.contains(&concrete) {
                let r = resolve_type_name(&concrete, deferred);
                wrap_nullable_parameterized_return(expr, &r)
            } else {
                unwrap_nullable_return(expr)
            }
        }
        Some(TypeMeta::RuntimeClass { .. } | TypeMeta::Interface { .. }) => {
            unwrap_nullable_return(expr)
        }
        Some(TypeMeta::Array(inner)) => {
            let arr_expr = format!("{}.asArray()", expr);
            convert_array_return(context, &arr_expr, inner, known_types, deferred)
        }
        _ => expr.to_string(),
    }
}

// ======================================================================
// Interface registration helper (TypeScript)
// ======================================================================

pub(crate) fn interface_method_accessor(iface_var: &str) -> String {
    format!("_m{}", iface_var.strip_prefix('_').unwrap_or(iface_var))
}

pub(crate) fn interface_method_call(iface_var: &str, vtable_index: usize) -> String {
    format!("{}({})", interface_method_accessor(iface_var), vtable_index)
}

fn short_reg_stem(base: &str) -> String {
    if base.len() <= 24 {
        return base.to_string();
    }
    let hash = base.as_bytes().iter().fold(0x811c9dc5u32, |h, &b| {
        (h ^ u32::from(b)).wrapping_mul(0x01000193)
    });
    let prefix: String = base.chars().take(12).collect();
    format!("{prefix}_{hash:08x}")
}

/// Generate a lazy interface registration + dense per-slot method-handle cache.
/// `var_name` controls the JS base variable name (e.g. `"_IFoo"` produces
/// pairwise-disjoint `_c_IFoo`, `_s_IFoo`, and `_mIFoo(slot)`).
pub(crate) fn generate_interface_registration(
    context: &JavaScriptProjectionContext,
    iface: &InterfaceMeta,
    var_name: &str,
    exported: bool,
) -> super::ir::ProjectedRegistration {
    let base = var_name.strip_prefix('_').unwrap_or(var_name);
    let stem = short_reg_stem(base);
    let cache_name = format!("_c_{stem}");
    let slots_name = format!("_s_{stem}");
    let method_name = interface_method_accessor(var_name);
    let bind_method = ref_marker("bindMethodHandle");
    let mut registration = String::new();
    registration.push_str("DynWinRtType.registerInterface(\n");
    registration.push_str(&format!(
        "        \"{}\", IID_{})\n",
        iface.name, iface.name
    ));
    for method in &iface.methods {
        registration.push_str(&format!(
            "        .addMethod(\"{}\", {})\n",
            method.name,
            build_method_sig(context, method)
        ));
    }
    if registration.ends_with('\n') {
        registration.truncate(registration.len() - 1);
    }

    let decl_prefix = if exported { "export const" } else { "const" };
    let mut out = String::new();
    out.push_str(&format!("let {cache_name}, {slots_name};\n"));
    out.push_str(&format!(
        "{decl_prefix} {method_name} = (s) => ({slots_name} ??= [])[s] ??= {bind_method}(({cache_name} ??= {registration}).method(s), DynWinRtValue);\n"
    ));
    super::ir::ProjectedRegistration {
        accessor_name: method_name,
        shared_from_module: None,
        exported,
        inline_code: out,
    }
}

pub(crate) fn shared_interface_registration(iface_name: &str) -> super::ir::ProjectedRegistration {
    super::ir::ProjectedRegistration {
        accessor_name: interface_method_accessor(iface_name),
        shared_from_module: Some(iface_name.to_string()),
        exported: false,
        inline_code: String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vector_item_wrap_handles_guid_floats_and_structs() {
        let context = JavaScriptProjectionContext::default();
        assert_eq!(
            vector_item_wrap_expr(&context, "_k", &TypeMeta::Guid),
            "DynWinRtValue.guid(WinGuid.parse(_k))"
        );
        assert_eq!(
            vector_item_wrap_expr(&context, "_i", &TypeMeta::F32),
            "DynWinRtValue.f32(_i)"
        );
        assert_eq!(
            vector_item_wrap_expr(&context, "_i", &TypeMeta::F64),
            "DynWinRtValue.f64(_i)"
        );
        assert_eq!(
            vector_item_wrap_expr(
                &context,
                "_i",
                &TypeMeta::Struct {
                    namespace: "Windows.Storage.Search".into(),
                    name: "SortEntry".into(),
                    fields: vec![],
                }
            ),
            "((_s) => { try { return _s.toValue(); } finally { _s.release(); } })(_packSortEntry(_i))"
        );
    }

    #[test]
    fn vector_collection_input_always_releases_intermediate_handle_without_own_fn() {
        let context = JavaScriptProjectionContext::default();
        for (name, piid, elem) in [
            (
                "IVector`1",
                "913337e9-11a1-4345-a3a2-4e7f956e222d",
                TypeMeta::String,
            ),
            (
                "IVectorView`1",
                "bbe1fa4c-b0e3-4583-baef-1f1b2e483e56",
                TypeMeta::U32,
            ),
            (
                "IIterable`1",
                "faa585ea-6214-4217-afda-7f46de5869b3",
                TypeMeta::String,
            ),
        ] {
            let typ = TypeMeta::Parameterized {
                namespace: "Windows.Foundation.Collections".into(),
                name: name.into(),
                piid: piid.into(),
                args: vec![elem],
            };
            let unowned = wrap_arg(&context, "items", &typ);
            assert!(
                unowned.contains("Array.isArray(items) ? ((value) => { try { return value.cast("),
                "{name}: {unowned}"
            );
            assert!(
                unowned.contains("} finally { value.release(); } })(DynWinRtValue.createVector("),
                "{name}: {unowned}"
            );
            assert!(!unowned.contains("_own("), "{name}: {unowned}");

            let owned = wrap_owned_arg(&context, "items", &typ, "_own");
            assert!(
                owned
                    .contains("Array.isArray(items) ? _own(((value) => { try { return value.cast("),
                "{name}: {owned}"
            );
            assert!(
                owned.contains("} finally { value.release(); } })(DynWinRtValue.createVector("),
                "{name}: {owned}"
            );
            assert!(type_needs_owned_inputs(&typ), "{name}");
            assert!(type_needs_owned_identity_inputs(&typ), "{name}");
            assert!(
                type_needs_owned_inputs(&TypeMeta::Array(Box::new(typ))),
                "{name}"
            );
        }
    }
}
