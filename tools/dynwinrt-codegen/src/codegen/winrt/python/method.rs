// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::meta::{ClassMeta, InterfaceMeta, MethodMeta};
use crate::types::TypeMeta;

use crate::codegen::winrt::shared::imports::{
    fill_array_output_index, fill_array_uses_retval_count, get_in_params,
};
use crate::codegen::winrt::shared::returns_property_value_box;

use super::collections::{CollectionInputContract, non_null_json_input};
use super::delegates::{
    py_delegate_input_arg, py_event_handler_arg, py_runtime_delegate_callable_type,
    py_runtime_delegate_param_type,
};
use super::member_plan::{Candidate, LegacyPreservation, MethodGroup};
use super::naming::{PythonProjectionContext, PythonSupportSymbol, PythonSymbol, to_snake_case};
use super::nullability::AnnotationSurface;
use super::shared::py_deprecated_decorator;
use super::signature::{
    LegacyPreservationPredicate, SlotAccessor, py_convert_return, py_has_permissive_guard,
    py_interface_cast_guard, py_type_guard, py_wrap_arg, py_wrap_async,
    py_wrap_collection_input_for_receiver, type_needs_object_temps,
};
use super::type_helpers::{
    method_pydoc, py_factory_return_type, py_method_abi_output_count, py_method_outputs,
    py_method_return_type, py_property_type, py_runtime_method_param_list,
    py_runtime_method_param_list_for_receiver,
};

fn is_delegate_type(typ: &TypeMeta, context: &PythonProjectionContext) -> bool {
    context.is_known_delegate(typ)
}

pub(crate) fn py_wrap_composed_arg(
    name: &str,
    typ: &TypeMeta,
    context: &PythonProjectionContext,
) -> String {
    if let Some(delegate) = py_delegate_input_arg(name, typ, context) {
        return delegate;
    }
    py_wrap_arg(name, typ, context)
}

fn py_wrap_method_arg(name: &str, typ: &TypeMeta, context: &PythonProjectionContext) -> String {
    if matches!(typ, TypeMeta::Struct { name, .. } if name != "HResult") {
        return format!(
            "{}({name})",
            context.struct_symbol(typ, PythonSymbol::StructArgument)
        );
    }
    py_wrap_composed_arg(name, typ, context)
}

fn py_build_method_args_expr(
    method: &MethodMeta,
    context: &PythonProjectionContext,
    receiver: Option<&str>,
    input_contract: CollectionInputContract,
) -> String {
    method
        .params
        .iter()
        .enumerate()
        .filter(|(_, param)| {
            matches!(
                param.direction,
                crate::meta::ParamDirection::In | crate::meta::ParamDirection::OutFill
            )
        })
        .map(|(index, param)| {
            let name = to_snake_case(&param.name);
            let role = method
                .collection_inputs
                .iter()
                .find_map(|(parameter, role)| (*parameter == index).then_some(*role));
            let wrapped = match role {
                Some(role) => {
                    py_wrap_collection_input_for_receiver(&name, &param.typ, role, context, input_contract)
                }
                None => py_wrap_method_arg(&name, &param.typ, context),
            };
            if let (Some(receiver), Some(role)) = (receiver, role)
                && let Some(contract) = non_null_json_input(role, &param.typ)
            {
                format!(
                    "{receiver}._validate_non_null_collection_input({wrapped}, WinGUID.parse('{}'), '{}')",
                    contract.class_iid, contract.class_name
                )
            } else {
                wrapped
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn py_method_type_guard(
    name: &str,
    typ: &TypeMeta,
    context: &PythonProjectionContext,
) -> String {
    if is_delegate_type(typ, context) {
        return format!(
            "(callable({name}) or isinstance({name}, DynWinRtDelegate) or \
             isinstance(getattr({name}, '_obj', {name}), DynWinRTValue))"
        );
    }
    py_type_guard(name, typ, context)
}

/// Dispatch guard for one bound argument of an overload candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParamGuard {
    /// Exact guard used by the first dispatch pass.
    pub(crate) strict: String,
    /// Broader guard for a second pass that runs only after every candidate's
    /// strict guards failed. `None` keeps the strict guard.
    pub(crate) permissive: Option<String>,
}

/// Guards for one overload parameter.
///
/// Generated runtime-class wrappers do not inherit interface wrappers, so the
/// strict `isinstance` guard of a known interface parameter rejects runtime
/// class instances and raw `DynWinRTValue`s that implement the interface. Its
/// permissive guard also accepts anything that supports the interface through
/// QueryInterface.
pub(crate) fn param_guard(
    name: &str,
    typ: &TypeMeta,
    context: &PythonProjectionContext,
) -> ParamGuard {
    ParamGuard {
        strict: py_method_type_guard(name, typ, context),
        permissive: py_has_permissive_guard(typ, context)
            .then(|| py_interface_cast_guard(name, typ, context))
            .flatten(),
    }
}

/// One candidate of a generated `*args, **kwargs` overload dispatcher.
pub(crate) struct DispatchCandidate<'a> {
    pub(crate) legacy_preservation: Option<&'a LegacyPreservation>,
    /// Python-visible input parameters, in call order.
    pub(crate) params: Vec<&'a crate::meta::ParamMeta>,
    pub(crate) guards: Option<Vec<ParamGuard>>,
    /// Statements run when the candidate matches, relative to its `if` block.
    pub(crate) body: Vec<String>,
}

pub(crate) struct LegacyDispatch<'a> {
    pub(crate) params: Vec<&'a crate::meta::ParamMeta>,
    pub(crate) target: String,
    pub(crate) public_name: String,
}

/// Emit argument binding and guards for an overload dispatcher.
///
/// The first pass tries every candidate, in order, with its strict guards.
/// Candidates with permissive guards are retried in a second pass that runs
/// only after the first pass matched nothing, so a permissive guard can never
/// change which overload an already-matching call reaches. New candidates
/// exclude values known to remain accepted by the old guard-free conversion;
/// those reach the exact final legacy candidate instead.
pub(crate) fn emit_dispatch(
    out: &mut String,
    indent: &str,
    candidates: &[DispatchCandidate<'_>],
    legacy: Option<&LegacyDispatch<'_>>,
    context: &PythonProjectionContext,
) {
    let guards = candidates
        .iter()
        .map(|candidate| {
            candidate.guards.clone().unwrap_or_else(|| {
                candidate
                    .params
                    .iter()
                    .enumerate()
                    .map(|(index, param)| {
                        param_guard(&format!("_bound[{index}]"), &param.typ, context)
                    })
                    .collect()
            })
        })
        .collect::<Vec<_>>();
    let needs_legacy_bound = candidates.iter().any(|candidate| {
        candidate
            .legacy_preservation
            .as_ref()
            .is_some_and(|plan| plan.strict.is_some() || plan.permissive.is_some())
    });
    if needs_legacy_bound {
        let legacy = legacy.expect("legacy conversion shadows require a legacy candidate");
        out.push_str(&format!(
            "{indent}_legacy_bound = _dynwinrt_bind_overload({}, args, kwargs)\n",
            dispatch_parameter_names(&legacy.params),
        ));
    }
    let preservation_expression = |predicates: &[LegacyPreservationPredicate]| {
        std::iter::once("_legacy_bound is not None".to_string())
            .chain(predicates.iter().map(|predicate| match predicate {
                LegacyPreservationPredicate::IntBaseRange {
                    index,
                    minimum,
                    maximum,
                } => format!(
                    "{minimum} <= int.__index__(_legacy_bound[{index}]) <= {maximum}"
                ),
                LegacyPreservationPredicate::RealToIntRange {
                    index,
                    minimum,
                    maximum,
                } => format!(
                    "({minimum} <= int.__index__(_legacy_bound[{index}]) <= {maximum} if isinstance(_legacy_bound[{index}], int) else type(_legacy_bound[{index}]) is not float)"
                ),
                LegacyPreservationPredicate::ExactIntConversionRangeOrSubclass {
                    index,
                    exact_types,
                    minimum,
                    maximum,
                } => format!(
                    "(type(_legacy_bound[{index}]) not in {exact_types} or {}(_legacy_bound[{index}], {minimum}, {maximum}))",
                    context.support_symbol_reference(PythonSupportSymbol::LegacyIntGuard)
                ),
                LegacyPreservationPredicate::BuiltinSubclass { index, exact_types } => {
                    format!("type(_legacy_bound[{index}]) not in {exact_types}")
                }
                LegacyPreservationPredicate::Char16OrStringSubclass { index } => format!(
                    "(type(_legacy_bound[{index}]) is not str or (len(_legacy_bound[{index}]) == 1 and ord(_legacy_bound[{index}]) <= 65535))"
                ),
                LegacyPreservationPredicate::CanCast { index, iid } => {
                    format!(
                        "{}(_legacy_bound[{index}], {})",
                        context.support_symbol_reference(PythonSupportSymbol::CanCast),
                        context.argument_iid_reference(iid)
                    )
                }
                LegacyPreservationPredicate::DynWinRTValue { index } => {
                    format!(
                        "isinstance(getattr(_legacy_bound[{index}], '_obj', _legacy_bound[{index}]), DynWinRTValue)"
                    )
                }
                LegacyPreservationPredicate::CallableOrDynWinRTValue { index } => {
                    format!(
                        "(callable(_legacy_bound[{index}]) or isinstance(getattr(_legacy_bound[{index}], '_obj', _legacy_bound[{index}]), DynWinRTValue))"
                    )
                }
            }))
            .collect::<Vec<_>>()
            .join(" and ")
    };
    for (candidate, guards) in candidates.iter().zip(&guards) {
        let mut strict = guards
            .iter()
            .map(|guard| guard.strict.clone())
            .collect::<Vec<_>>();
        if let Some(predicates) = candidate
            .legacy_preservation
            .and_then(|plan| plan.strict.as_deref())
        {
            strict.insert(0, format!("not ({})", preservation_expression(predicates)));
        }
        emit_dispatch_candidate(out, indent, candidate, &strict);
    }
    for (candidate, guards) in candidates.iter().zip(&guards) {
        if guards.iter().any(|guard| guard.permissive.is_some()) {
            let mut permissive = guards
                .iter()
                .map(|guard| guard.permissive.as_ref().unwrap_or(&guard.strict).clone())
                .collect::<Vec<_>>();
            if let Some(predicates) = candidate
                .legacy_preservation
                .and_then(|plan| plan.permissive.as_deref())
            {
                permissive.insert(0, format!("not ({})", preservation_expression(predicates)));
            }
            emit_dispatch_candidate(out, indent, candidate, &permissive);
        }
    }
    if let Some(legacy) = legacy {
        out.push_str(&format!(
            "{indent}return {}({}, {}, args, kwargs, '{}')\n",
            context.support_symbol_reference(PythonSupportSymbol::LegacyCall),
            legacy.target,
            dispatch_parameter_names(&legacy.params),
            legacy.public_name,
        ));
    }
}

fn dispatch_parameter_names(params: &[&crate::meta::ParamMeta]) -> String {
    let names = params
        .iter()
        .map(|param| format!("'{}'", to_snake_case(&param.name)))
        .collect::<Vec<_>>()
        .join(", ");
    if names.is_empty() {
        "()".to_string()
    } else {
        format!("({names},)")
    }
}

fn emit_dispatch_candidate(
    out: &mut String,
    indent: &str,
    candidate: &DispatchCandidate<'_>,
    guards: &[String],
) {
    let parameter_names = dispatch_parameter_names(&candidate.params);
    out.push_str(&format!(
        "{indent}_bound = _dynwinrt_bind_overload({parameter_names}, args, kwargs)\n"
    ));
    let condition = std::iter::once("_bound is not None")
        .chain(guards.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" and ");
    out.push_str(&format!("{indent}if {condition}:\n"));
    for line in &candidate.body {
        out.push_str(&format!("{indent}    {line}\n"));
    }
}

fn nullable_method_projection(
    method: &MethodMeta,
    typ: &TypeMeta,
    context: &PythonProjectionContext,
    value: &str,
) -> Option<String> {
    super::signature::nullable_projection(typ, context, value, || {
        if let Some(owner) = &context.local_class
            && *owner == context.identity_for_type(typ)
        {
            let name = context.declaration_name(owner);
            // A bare class reference must not bind to a Python parameter or temporary.
            if !matches!(
                name.as_str(),
                "self" | "cls" | "_value" | "_results" | "_temps" | "_args"
            ) && !method.params.iter().any(|p| to_snake_case(&p.name) == name)
            {
                return name;
            }
        }
        format!("{}()", super::signature::return_type_resolver(context, typ))
    })
}

fn convert_method_output(expr: &str, typ: &TypeMeta, context: &PythonProjectionContext) -> String {
    py_convert_return(expr, Some(typ), typ.is_async(), context)
}

pub(crate) fn method_needs_object_temps(
    method: &MethodMeta,
    input_contract: CollectionInputContract,
) -> bool {
    method.params.iter().enumerate().any(|(index, param)| {
        matches!(
            param.direction,
            crate::meta::ParamDirection::In | crate::meta::ParamDirection::OutFill
        ) && (type_needs_object_temps(&param.typ)
            || method.collection_inputs.iter().any(|(parameter, role)| {
                *parameter == index && input_contract.string_key(&param.typ, *role)
            }))
    })
}

fn emit_with_temps_if_needed(
    out: &mut String,
    needs_temps: bool,
    context: &PythonProjectionContext,
    emit: impl FnOnce(&mut String, &str),
) {
    if needs_temps {
        out.push_str("        _temps: list[DynWinRTValue] = []\n");
        out.push_str("        try:\n");
        emit(out, "            ");
        out.push_str("        finally:\n");
        out.push_str(&format!(
            "            {}(_temps)\n",
            context.support_symbol_reference(PythonSupportSymbol::ReleaseTemps)
        ));
    } else {
        emit(out, "        ");
    }
}

fn is_com_object_type(typ: &TypeMeta) -> bool {
    matches!(
        typ,
        TypeMeta::Object
            | TypeMeta::Interface { .. }
            | TypeMeta::RuntimeClass { .. }
            | TypeMeta::Delegate { .. }
            | TypeMeta::Parameterized { .. }
    )
}

fn fast_getter_methods(typ: &TypeMeta) -> Option<(&'static str, Option<&'static str>)> {
    match typ.underlying_type() {
        TypeMeta::String => Some(("get_string", Some("get_string_on_iid"))),
        TypeMeta::Bool => Some(("get_bool", Some("get_bool_on_iid"))),
        TypeMeta::I32 => Some(("get_i32", Some("get_i32_on_iid"))),
        TypeMeta::U32 => Some(("get_u32", Some("get_u32_on_iid"))),
        TypeMeta::I64 => Some(("get_i64", None)),
        TypeMeta::U64 => Some(("get_u64", None)),
        TypeMeta::F32 => Some(("get_f32", None)),
        TypeMeta::F64 => Some(("get_f64", Some("get_f64_on_iid"))),
        inner if is_com_object_type(inner) => Some(("get_obj", Some("get_obj_on_iid"))),
        _ => None,
    }
}

fn fast_scalar_setter_method(typ: &TypeMeta) -> Option<&'static str> {
    match typ.underlying_type() {
        TypeMeta::String => Some("set_hstring"),
        TypeMeta::Bool => Some("set_bool"),
        TypeMeta::I32 => Some("set_i32"),
        TypeMeta::U32 => Some("set_u32"),
        TypeMeta::I64 => Some("set_i64"),
        TypeMeta::U64 => Some("set_u64"),
        TypeMeta::F32 => Some("set_f32"),
        TypeMeta::F64 => Some("set_f64"),
        _ => None,
    }
}

fn wrap_fast_getter_direct_result(
    call_expr: String,
    return_type: &TypeMeta,
    context: &PythonProjectionContext,
) -> String {
    if matches!(return_type, TypeMeta::Enum { .. }) && context.is_known_type(return_type) {
        format!(
            "_dynwinrt_enum('{}', '{}', {call_expr})",
            context.implementation_module_for_type(return_type),
            context.projected_name_for_type(return_type),
        )
    } else {
        call_expr
    }
}

struct BuiltCall {
    expr: String,
    /// True when `expr` already evaluates to the final Python return value
    /// (e.g., `get_string`, `get_i32`, `invoke_hstring_to_str`, `invoke_obj_to_bool`,
    /// or `_dynwinrt_enum(..., get_i32(...))`) and must NOT be passed through
    /// `convert_method_output`.
    direct_return: bool,
}

#[allow(clippy::too_many_arguments)]
fn build_method_call(
    method_accessor: &SlotAccessor,
    method: &MethodMeta,
    receiver: Option<&str>,
    args_expr: &str,
    cast_iid_expr: Option<&str>,
    context: &PythonProjectionContext,
    allow_direct_return: bool,
) -> BuiltCall {
    let obj_expr = receiver.unwrap_or_default();
    let prefix = receiver.map(|obj| format!("{obj}, ")).unwrap_or_default();
    let slot_call = method_accessor.call(method.vtable_index);
    let multi = py_method_abi_output_count(method) > 1;
    let has_only_in_params = method
        .params
        .iter()
        .all(|p| p.direction == crate::meta::ParamDirection::In);

    if has_only_in_params {
        if let Some(return_type) = method.return_type.as_ref() {
            match method.params.as_slice() {
                [] => {
                    if let Some((getter, on_iid)) = fast_getter_methods(return_type) {
                        if let Some(iid_expr) = cast_iid_expr {
                            if let Some(on_iid_name) = on_iid {
                                let raw = format!("{slot_call}.{on_iid_name}({prefix}{iid_expr})");
                                if getter != "get_obj" && allow_direct_return {
                                    return BuiltCall {
                                        expr: wrap_fast_getter_direct_result(
                                            raw,
                                            return_type,
                                            context,
                                        ),
                                        direct_return: true,
                                    };
                                }
                                if getter == "get_obj" {
                                    return BuiltCall {
                                        expr: raw,
                                        direct_return: false,
                                    };
                                }
                            }
                        } else {
                            if getter == "get_obj"
                                && allow_direct_return
                                && let Some(project) = nullable_method_projection(
                                    method,
                                    return_type,
                                    context,
                                    "_value",
                                )
                            {
                                let get = format!("{slot_call}.get_obj_or_none({obj_expr})");
                                return BuiltCall {
                                    expr: if project == "_value" {
                                        get
                                    } else {
                                        format!("None if (_value := {get}) is None else {project}")
                                    },
                                    direct_return: true,
                                };
                            }
                            let raw = format!("{slot_call}.{getter}({obj_expr})");
                            if getter != "get_obj" && allow_direct_return {
                                return BuiltCall {
                                    expr: wrap_fast_getter_direct_result(raw, return_type, context),
                                    direct_return: true,
                                };
                            }
                            if getter == "get_obj" {
                                return BuiltCall {
                                    expr: raw,
                                    direct_return: false,
                                };
                            }
                        }
                    }
                }
                [p0] if cast_iid_expr.is_none() => {
                    let p0_name = to_snake_case(&p0.name);
                    let has_collection_role = method
                        .collection_inputs
                        .iter()
                        .any(|(parameter, _)| *parameter == 0);
                    if !has_collection_role {
                        match p0.typ.underlying_type() {
                            TypeMeta::String => {
                                if allow_direct_return && matches!(return_type, TypeMeta::String) {
                                    return BuiltCall {
                                        expr: format!(
                                            "{slot_call}.invoke_hstring_to_str({prefix}{p0_name})"
                                        ),
                                        direct_return: true,
                                    };
                                }
                                return BuiltCall {
                                    expr: format!("{slot_call}.invoke_hstring({prefix}{p0_name})"),
                                    direct_return: false,
                                };
                            }
                            TypeMeta::I32 => {
                                let arg = if matches!(p0.typ, TypeMeta::Enum { .. }) {
                                    format!("int({p0_name})")
                                } else {
                                    p0_name
                                };
                                return BuiltCall {
                                    expr: format!("{slot_call}.invoke_i32({prefix}{arg})"),
                                    direct_return: false,
                                };
                            }
                            TypeMeta::U32 => {
                                let arg = if matches!(p0.typ, TypeMeta::Enum { .. }) {
                                    format!("int({p0_name})")
                                } else {
                                    p0_name
                                };
                                return BuiltCall {
                                    expr: format!("{slot_call}.invoke_u32({prefix}{arg})"),
                                    direct_return: false,
                                };
                            }
                            TypeMeta::F64 => {
                                return BuiltCall {
                                    expr: format!("{slot_call}.invoke_f64({prefix}{p0_name})"),
                                    direct_return: false,
                                };
                            }
                            TypeMeta::Bool => {
                                return BuiltCall {
                                    expr: format!("{slot_call}.invoke_bool({prefix}{p0_name})"),
                                    direct_return: false,
                                };
                            }
                            _ => {}
                        }
                    }
                    if is_com_object_type(&p0.typ) {
                        if allow_direct_return && matches!(return_type, TypeMeta::Bool) {
                            return BuiltCall {
                                expr: format!(
                                    "{slot_call}.invoke_obj_to_bool({prefix}{args_expr})"
                                ),
                                direct_return: true,
                            };
                        }
                        return BuiltCall {
                            expr: format!("{slot_call}.invoke_obj({prefix}{args_expr})"),
                            direct_return: false,
                        };
                    }
                }
                [p0, p1]
                    if cast_iid_expr.is_none()
                        && matches!(p0.typ.underlying_type(), TypeMeta::String)
                        && matches!(p1.typ.underlying_type(), TypeMeta::String)
                        && method.collection_inputs.is_empty() =>
                {
                    let p0_name = to_snake_case(&p0.name);
                    let p1_name = to_snake_case(&p1.name);
                    return BuiltCall {
                        expr: format!("{slot_call}.invoke_2_hstring({prefix}{p0_name}, {p1_name})"),
                        direct_return: false,
                    };
                }
                _ => {}
            }
        } else if cast_iid_expr.is_none()
            && let [p0] = method.params.as_slice()
        {
            let p0_name = to_snake_case(&p0.name);
            let has_collection_role = method
                .collection_inputs
                .iter()
                .any(|(parameter, _)| *parameter == 0);
            if !has_collection_role && let Some(setter) = fast_scalar_setter_method(&p0.typ) {
                let arg = if matches!(p0.typ, TypeMeta::Enum { .. }) {
                    format!("int({p0_name})")
                } else {
                    p0_name
                };
                return BuiltCall {
                    expr: format!("{slot_call}.{setter}({prefix}{arg})"),
                    direct_return: false,
                };
            }
            if is_com_object_type(&p0.typ) {
                return BuiltCall {
                    expr: format!("{slot_call}.set_obj({prefix}{args_expr})"),
                    direct_return: false,
                };
            }
        }
    }

    let expr = if let Some(iid_expr) = cast_iid_expr {
        let invoke_iid = context.support_symbol_reference(PythonSupportSymbol::InvokeIid);
        if multi {
            format!("{invoke_iid}({prefix}{iid_expr}, {slot_call}, [{args_expr}], invoke_all=True)")
        } else {
            format!("{invoke_iid}({prefix}{iid_expr}, {slot_call}, [{args_expr}])")
        }
    } else {
        let invoke = if multi { "invoke_all" } else { "invoke" };
        format!("{slot_call}.{invoke}({prefix}[{args_expr}])")
    };
    BuiltCall {
        expr,
        direct_return: false,
    }
}

fn emit_method_result_with_indent(
    out: &mut String,
    indent: &str,
    call: &BuiltCall,
    method: &MethodMeta,
    context: &PythonProjectionContext,
) {
    let outputs = py_method_outputs(method);
    if outputs.is_empty() {
        out.push_str(&format!("{indent}{}\n", call.expr));
        return;
    }

    if call.direct_return {
        out.push_str(&format!("{indent}return {}\n", call.expr));
        return;
    }

    if py_method_abi_output_count(method) == 1 {
        if let Some(project) = nullable_method_projection(method, outputs[0].1, context, "_value") {
            out.push_str(&format!(
                "{indent}_value = {}\n{indent}return None if _value.is_null() else {project}\n",
                call.expr
            ));
            return;
        }
        let converted = convert_method_output(&call.expr, outputs[0].1, context);
        out.push_str(&format!("{indent}return {converted}\n"));
        return;
    }

    out.push_str(&format!("{indent}_results = {}\n", call.expr));
    let converted = outputs
        .iter()
        .map(|(index, typ)| {
            if fill_array_uses_retval_count(method)
                && fill_array_output_index(method) == Some(*index)
            {
                let count_index = py_method_abi_output_count(method) - 1;
                if let TypeMeta::Array(inner) = typ
                    && context.is_callable_delegate(inner)
                {
                    let identity = context.identity_for_type(inner);
                    return format!(
                        "_dynwinrt_wrap_delegates('{}', '{}', _results[{}].as_array().to_values(), _results[{}].to_number())",
                        context.implementation_module(&identity),
                        context.delegate_helper_for_identity(
                            &identity,
                            "delegate-wrap",
                            "FromValue"
                        ),
                        index,
                        count_index
                    );
                }
                let converted = convert_method_output(&format!("_results[{}]", index), typ, context);
                format!("{}[:_results[{}].to_number()]", converted, count_index)
            } else {
                let item = format!("_results[{index}]");
                if let Some(project) = nullable_method_projection(method, typ, context, &item) {
                    format!("None if {item}.is_null() else {project}")
                } else {
                    convert_method_output(&item, typ, context)
                }
            }
        })
        .collect::<Vec<_>>();
    if converted.len() == 1 {
        out.push_str(&format!("{indent}return {}\n", converted[0]));
    } else {
        out.push_str(&format!("{indent}return ({})\n", converted.join(", ")));
    }
}

fn is_exact_sealed_factory(
    class: &ClassMeta,
    method: &MethodMeta,
    context: &PythonProjectionContext,
) -> bool {
    if !class.is_sealed
        || class.is_composable()
        || !super::has_native_projector(class)
        || super::collections::stock_json_class_contract(class).is_some()
    {
        return false;
    }
    let class_id = crate::types::TypeIdentity::named(
        crate::types::TypeIdentityKind::Class,
        class.namespace.clone(),
        class.name.clone(),
    );
    if context.is_unsealed_class_identity(&class_id) {
        return false;
    }
    let Some(default_iface) = class.default_interface.as_ref() else {
        return false;
    };
    if default_iface.iid.is_empty() {
        return false;
    }
    let effective_return = match method.return_type.as_ref() {
        Some(TypeMeta::AsyncOperation(inner))
        | Some(TypeMeta::AsyncOperationWithProgress(inner, _)) => Some(inner.as_ref()),
        other => other,
    };
    matches!(
        effective_return,
        Some(TypeMeta::RuntimeClass {
            namespace,
            name,
            default_interface: Some(di),
        }) if namespace == &class.namespace
            && name == &class.name
            && matches!(
                di.as_ref(),
                TypeMeta::Interface { iid, .. } if iid.eq_ignore_ascii_case(&default_iface.iid)
            )
    )
}

pub(crate) fn is_composition_factory(class: &ClassMeta, iface: &InterfaceMeta) -> bool {
    use crate::meta::ConstructorKind;
    class.constructors.iter().any(|ctor| {
        matches!(
            ctor.kind,
            ConstructorKind::PublicComposition | ConstructorKind::ProtectedComposition
        ) && ctor.factory_interface.as_ref().is_some_and(|factory| {
            factory.name == iface.name && factory.namespace == iface.namespace
        })
    })
}

fn pick_factory_local(in_params: &[&crate::meta::ParamMeta]) -> &'static str {
    if in_params
        .iter()
        .any(|p| to_snake_case(&p.name) == "_factory")
    {
        "_dynwinrt_factory"
    } else {
        "_factory"
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DeprecationMode {
    Direct,
    Delegated,
    Suppressed,
}

fn format_method_deprecation(
    context: &PythonProjectionContext,
    method: &MethodMeta,
    mode: DeprecationMode,
) -> String {
    match mode {
        DeprecationMode::Direct => {
            py_deprecated_decorator(context, "    ", method.deprecated.as_deref(), None)
        }
        DeprecationMode::Delegated => {
            py_deprecated_decorator(context, "    ", method.deprecated.as_deref(), Some(2))
        }
        DeprecationMode::Suppressed => String::new(),
    }
}

fn group_uniform_deprecation<'a>(group: &MethodGroup<'a>) -> Option<&'a str> {
    let first = group.candidates.first()?.method.deprecated.as_deref()?;
    group
        .candidates
        .iter()
        .all(|candidate| candidate.method.deprecated.as_deref() == Some(first))
        .then_some(first)
}

// ======================================================================
// Method generation — Python call pattern
fn generate_factory_method_invoke_named(
    class: &ClassMeta,
    iface: &InterfaceMeta,
    method: &MethodMeta,
    context: &PythonProjectionContext,
    name_override: Option<&str>,
    deprecation: DeprecationMode,
) -> String {
    let in_params = get_in_params(method);
    let py_params = py_runtime_method_param_list(method, context);

    let return_py_type = py_factory_return_type(
        &context.class_name(class),
        method,
        AnnotationSurface::Runtime,
        context,
    );

    let mut out = String::new();
    let method_name = name_override
        .map(str::to_string)
        .unwrap_or_else(|| to_snake_case(&method.name));

    out.push_str("    @staticmethod\n");
    out.push_str(&format_method_deprecation(context, method, deprecation));
    if py_params.is_empty() {
        out.push_str(&format!(
            "    def {}() -> {}:\n",
            method_name, return_py_type
        ));
    } else {
        out.push_str(&format!(
            "    def {}({}) -> {}:\n",
            method_name, py_params, return_py_type
        ));
    }
    if context.emit_runtime_xml_docs() {
        out.push_str(&method_pydoc(method, &in_params));
    }

    let args_expr =
        py_build_method_args_expr(method, context, None, CollectionInputContract::General);
    let iface_symbol = context.reference_name(&iface.type_identity());
    let factory_var = pick_factory_local(&in_params);
    let composed = is_composition_factory(class, iface);
    let factory_call = format!("{}._get_f_{iface_symbol}()", context.class_name(class));
    let method_accessor = SlotAccessor::for_local(iface, &context.registration_symbol(iface));
    let call = build_method_call(
        &method_accessor,
        method,
        composed.then_some(factory_var),
        &args_expr,
        None,
        context,
        false,
    );
    let exact_sealed = is_exact_sealed_factory(class, method, context);
    let collection_uses_separate_obj =
        super::collections::class_interface(class).is_some_and(|collection_iface| {
            !class
                .default_interface
                .as_ref()
                .is_some_and(|default_iface| {
                    default_iface.type_identity() == collection_iface.type_identity()
                })
        });
    let is_closable = class
        .required_interfaces
        .iter()
        .any(|ri| ri.iid == "30d5a829-7fa4-4026-83bb-d75bae4ea99e");
    let from_method = if exact_sealed {
        "_from_native_exact"
    } else {
        "_from_native"
    };
    let needs_temps = method_needs_object_temps(method, CollectionInputContract::General);
    emit_with_temps_if_needed(&mut out, needs_temps, context, |out, indent| {
        let inner_indent = if composed {
            out.push_str(&format!(
                "{indent}{factory_var} = {factory_call}\n{indent}try:\n"
            ));
            format!("{indent}    ")
        } else {
            indent.to_owned()
        };
        let result_expr = if py_method_abi_output_count(method) > 1 {
            out.push_str(&format!("{inner_indent}_results = {}\n", call.expr));
            format!("_results[{}]", py_method_abi_output_count(method) - 1)
        } else {
            call.expr.clone()
        };
        let result_expr =
            if let Some(async_type) = method.return_type.as_ref().filter(|typ| typ.is_async()) {
                let result_converter = match async_type {
                    TypeMeta::AsyncOperation(_) | TypeMeta::AsyncOperationWithProgress(_, _) => {
                        Some(format!(
                            "lambda value: {}.{from_method}(value)",
                            context.class_name(class)
                        ))
                    }
                    _ => None,
                };
                py_wrap_async(&result_expr, async_type, result_converter, context)
            } else if exact_sealed && !collection_uses_separate_obj {
                let exact_wrap = context.support_symbol_reference(PythonSupportSymbol::ExactWrap);
                if is_closable {
                    format!(
                        "{exact_wrap}({}, {}, closable=True, full_name='{}')",
                        context.class_name(class),
                        result_expr,
                        class.full_name,
                    )
                } else {
                    format!(
                        "{exact_wrap}({}, {}, full_name='{}')",
                        context.class_name(class),
                        result_expr,
                        class.full_name,
                    )
                }
            } else {
                format!(
                    "{}.{from_method}({})",
                    context.class_name(class),
                    result_expr
                )
            };
        out.push_str(&format!("{inner_indent}return {result_expr}\n"));
        if composed {
            out.push_str(&format!(
                "{indent}finally:\n{inner_indent}{factory_var}.release()\n"
            ));
        }
    });
    out
}

pub(crate) fn generate_static_method_invoke(
    class: &ClassMeta,
    iface: &InterfaceMeta,
    method: &MethodMeta,
    context: &PythonProjectionContext,
) -> String {
    generate_static_method_invoke_named(
        class,
        iface,
        method,
        context,
        None,
        DeprecationMode::Direct,
    )
}

fn generate_static_method_invoke_named(
    _class: &ClassMeta,
    iface: &InterfaceMeta,
    method: &MethodMeta,
    context: &PythonProjectionContext,
    name_override: Option<&str>,
    deprecation: DeprecationMode,
) -> String {
    let in_params = get_in_params(method);
    let py_params = py_runtime_method_param_list(method, context);

    let py_return = py_method_return_type(method, AnnotationSurface::Runtime, context);

    let mut out = String::new();
    let method_accessor = SlotAccessor::for_local(iface, &context.registration_symbol(iface));

    // Static property getter
    if method.is_property_getter && in_params.is_empty() {
        let prop_name = to_snake_case(method.name.strip_prefix("get_").unwrap_or(&method.name));
        // Python doesn't have static properties directly; use classmethod
        out.push_str("    @classmethod\n");
        out.push_str(&format_method_deprecation(context, method, deprecation));
        out.push_str(&format!(
            "    def get_{}(cls) -> {}:\n",
            prop_name, py_return
        ));
        if context.emit_runtime_xml_docs() {
            out.push_str(&method_pydoc(method, &in_params));
        }
        let call = build_method_call(&method_accessor, method, None, "", None, context, true);
        emit_method_result_with_indent(&mut out, "        ", &call, method, context);
    } else {
        out.push_str("    @staticmethod\n");
        out.push_str(&format_method_deprecation(context, method, deprecation));
        let method_name = name_override
            .map(str::to_string)
            .unwrap_or_else(|| to_snake_case(&method.name));
        if py_params.is_empty() {
            out.push_str(&format!("    def {}() -> {}:\n", method_name, py_return));
        } else {
            out.push_str(&format!(
                "    def {}({}) -> {}:\n",
                method_name, py_params, py_return
            ));
        }
        if context.emit_runtime_xml_docs() {
            out.push_str(&method_pydoc(method, &in_params));
        }
        let args_expr =
            py_build_method_args_expr(method, context, None, CollectionInputContract::General);
        let call = build_method_call(
            &method_accessor,
            method,
            None,
            &args_expr,
            None,
            context,
            true,
        );
        let needs_temps = method_needs_object_temps(method, CollectionInputContract::General);
        emit_with_temps_if_needed(&mut out, needs_temps, context, |out, indent| {
            if !call.direct_return && returns_property_value_box(iface, method) {
                // The native invocation already registers the returned value with the scope.
                out.push_str(&format!(
                    "{indent}_value = {}\n{indent}return None if _value.is_null() else _value\n",
                    call.expr
                ));
            } else {
                emit_method_result_with_indent(out, indent, &call, method, context);
            }
        });
    }
    out
}

pub(crate) struct InstanceOverload<'a> {
    pub(crate) method_accessor: SlotAccessor,
    pub(crate) obj_expr: String,
    pub(crate) cast_iid_expr: Option<String>,
    pub(crate) method: &'a MethodMeta,
    pub(crate) sibling_methods: Option<&'a [MethodMeta]>,
    pub(crate) property_has_getter: bool,
    pub(crate) input_contract: CollectionInputContract,
}

/// Render an instance accessor (property or event method).
pub(crate) fn generate_instance_accessor(
    overload: &InstanceOverload<'_>,
    context: &PythonProjectionContext,
) -> String {
    generate_method_body(
        &overload.method_accessor,
        &overload.obj_expr,
        overload.cast_iid_expr.as_deref(),
        overload.method,
        context,
        None,
        overload.sibling_methods,
        overload.property_has_getter,
        overload.input_contract,
    )
}

/// Render a planned instance method group; `overload` supplies each candidate's
/// interface binding.
pub(crate) fn generate_instance_method_group<'a>(
    group: &MethodGroup<'a>,
    overload: impl Fn(&Candidate<'a>) -> InstanceOverload<'a>,
    context: &PythonProjectionContext,
) -> String {
    generate_instance_method_group_with_alias_mode(group, overload, context, false)
}

pub(crate) fn generate_instance_method_group_with_alias_mode<'a>(
    group: &MethodGroup<'a>,
    overload: impl Fn(&Candidate<'a>) -> InstanceOverload<'a>,
    context: &PythonProjectionContext,
    suppress_dispatcher_deprecation: bool,
) -> String {
    let overloads = group
        .candidates
        .iter()
        .map(|candidate| {
            (
                overload(candidate),
                candidate.attribute.as_str(),
                candidate.define,
            )
        })
        .collect::<Vec<_>>();
    let mut out = String::new();
    let public_name = &group.name;
    let uniform_dep = if overloads.len() > 1 && !suppress_dispatcher_deprecation {
        group_uniform_deprecation(group)
    } else {
        None
    };
    let candidate_dep = if overloads.len() == 1 {
        DeprecationMode::Direct
    } else if uniform_dep.is_some() {
        DeprecationMode::Suppressed
    } else {
        DeprecationMode::Delegated
    };
    for (overload, attribute, define) in &overloads {
        if *define {
            out.push_str(&generate_method_body_with_deprecation(
                &overload.method_accessor,
                &overload.obj_expr,
                overload.cast_iid_expr.as_deref(),
                overload.method,
                context,
                Some(attribute),
                overload.sibling_methods,
                overload.property_has_getter,
                overload.input_contract,
                candidate_dep,
            ));
        }
        if overloads.len() == 1 {
            if *attribute != public_name {
                out.push_str(&format!("\n    {public_name} = {attribute}\n"));
            }
            return out;
        }
        if *define {
            out.push('\n');
        }
    }

    out.push_str(&py_deprecated_decorator(context, "    ", uniform_dep, None));
    out.push_str(&format!("    def {public_name}(self, *args, **kwargs):\n"));
    if context.emit_runtime_xml_docs() {
        let public_params = get_in_params(group.candidates[0].method);
        out.push_str(&method_pydoc(group.candidates[0].method, &public_params));
    }
    let candidates = overloads
        .iter()
        .zip(&group.candidates)
        .map(|((overload, attribute, _), candidate)| {
            let guards = overload
                .method
                .params
                .iter()
                .enumerate()
                .filter(|(_, param)| {
                    matches!(
                        param.direction,
                        crate::meta::ParamDirection::In | crate::meta::ParamDirection::OutFill
                    )
                })
                .enumerate()
                .map(|(input_index, (index, param))| {
                    let name = format!("_bound[{input_index}]");
                    let mut guard = param_guard(&name, &param.typ, context);
                    if overload
                        .method
                        .collection_inputs
                        .iter()
                        .any(|(parameter, role)| {
                            *parameter == index
                                && overload.input_contract.string_key(&param.typ, *role)
                        })
                    {
                        guard.strict = format!("(isinstance({name}, str) or {})", guard.strict);
                    }
                    guard
                })
                .collect();
            DispatchCandidate {
                legacy_preservation: candidate.legacy_preservation.as_ref(),
                params: get_in_params(overload.method),
                guards: Some(guards),
                body: vec![format!("return self.{attribute}(*_bound)")],
            }
        })
        .collect::<Vec<_>>();
    let legacy = group
        .legacy_fallback
        .as_ref()
        .map(|fallback| LegacyDispatch {
            params: get_in_params(fallback.method),
            target: format!("self.{}", fallback.attribute),
            public_name: public_name.clone(),
        });
    emit_dispatch(&mut out, "        ", &candidates, legacy.as_ref(), context);
    if legacy.is_none() {
        out.push_str(&format!(
            "        raise TypeError(\"No matching overload for {public_name}\")\n"
        ));
    }
    out
}

#[derive(Clone, Copy)]
pub(crate) enum StaticOverloadKind {
    Factory,
    Static,
}

pub(crate) struct StaticOverload<'a> {
    pub(crate) class: &'a ClassMeta,
    pub(crate) iface: &'a InterfaceMeta,
    pub(crate) method: &'a MethodMeta,
    pub(crate) kind: StaticOverloadKind,
}

/// Render a static accessor (property or event method).
pub(crate) fn generate_static_accessor(
    overload: &StaticOverload<'_>,
    context: &PythonProjectionContext,
) -> String {
    match overload.kind {
        StaticOverloadKind::Factory => generate_factory_method_invoke_named(
            overload.class,
            overload.iface,
            overload.method,
            context,
            None,
            DeprecationMode::Direct,
        ),
        StaticOverloadKind::Static => {
            generate_static_method_invoke(overload.class, overload.iface, overload.method, context)
        }
    }
}

/// Render a planned static or factory method group; `overload` supplies each
/// candidate's class binding.
pub(crate) fn generate_static_method_group<'a>(
    group: &MethodGroup<'a>,
    overload: impl Fn(&Candidate<'a>) -> StaticOverload<'a>,
    context: &PythonProjectionContext,
) -> String {
    generate_static_method_group_with_alias_mode(group, overload, context, false)
}

pub(crate) fn generate_static_method_group_with_alias_mode<'a>(
    group: &MethodGroup<'a>,
    overload: impl Fn(&Candidate<'a>) -> StaticOverload<'a>,
    context: &PythonProjectionContext,
    suppress_dispatcher_deprecation: bool,
) -> String {
    let overloads = group
        .candidates
        .iter()
        .map(|candidate| {
            (
                overload(candidate),
                candidate.attribute.as_str(),
                candidate.define,
            )
        })
        .collect::<Vec<_>>();
    let mut out = String::new();
    let public_name = &group.name;
    let uniform_dep = if overloads.len() > 1 && !suppress_dispatcher_deprecation {
        group_uniform_deprecation(group)
    } else {
        None
    };
    let candidate_dep = if overloads.len() == 1 {
        DeprecationMode::Direct
    } else if uniform_dep.is_some() {
        DeprecationMode::Suppressed
    } else {
        DeprecationMode::Delegated
    };
    for (overload, attribute, define) in &overloads {
        if *define {
            out.push_str(&match overload.kind {
                StaticOverloadKind::Factory => generate_factory_method_invoke_named(
                    overload.class,
                    overload.iface,
                    overload.method,
                    context,
                    Some(attribute),
                    candidate_dep,
                ),
                StaticOverloadKind::Static => generate_static_method_invoke_named(
                    overload.class,
                    overload.iface,
                    overload.method,
                    context,
                    Some(attribute),
                    candidate_dep,
                ),
            });
        }
        if overloads.len() == 1 {
            if *attribute != public_name {
                out.push_str(&format!("\n    {public_name} = {attribute}\n"));
            }
            return out;
        }
        if *define {
            out.push('\n');
        }
    }

    out.push_str("    @staticmethod\n");
    out.push_str(&py_deprecated_decorator(context, "    ", uniform_dep, None));
    out.push_str(&format!("    def {public_name}(*args, **kwargs):\n"));
    if context.emit_runtime_xml_docs() {
        let public_params = get_in_params(group.candidates[0].method);
        out.push_str(&method_pydoc(group.candidates[0].method, &public_params));
    }
    let candidates = overloads
        .iter()
        .zip(&group.candidates)
        .map(|((overload, attribute, _), candidate)| DispatchCandidate {
            legacy_preservation: candidate.legacy_preservation.as_ref(),
            params: get_in_params(overload.method),
            guards: None,
            body: vec![format!(
                "return {}.{attribute}(*_bound)",
                context.class_name(overload.class)
            )],
        })
        .collect::<Vec<_>>();
    let legacy = group
        .legacy_fallback
        .as_ref()
        .map(|fallback| LegacyDispatch {
            params: get_in_params(fallback.method),
            target: format!(
                "{}.{}",
                context.class_name(overloads[0].0.class),
                fallback.attribute
            ),
            public_name: public_name.clone(),
        });
    emit_dispatch(&mut out, "        ", &candidates, legacy.as_ref(), context);
    if legacy.is_none() {
        out.push_str(&format!(
            "        raise TypeError(\"No matching overload for {public_name}\")\n"
        ));
    }
    out
}

pub(crate) fn generate_method_body(
    method_accessor: &SlotAccessor,
    obj_expr: &str,
    cast_iid_expr: Option<&str>,
    method: &MethodMeta,
    context: &PythonProjectionContext,
    name_override: Option<&str>,
    sibling_methods: Option<&[MethodMeta]>,
    property_has_getter: bool,
    input_contract: CollectionInputContract,
) -> String {
    generate_method_body_with_deprecation(
        method_accessor,
        obj_expr,
        cast_iid_expr,
        method,
        context,
        name_override,
        sibling_methods,
        property_has_getter,
        input_contract,
        DeprecationMode::Direct,
    )
}

#[allow(clippy::too_many_arguments)]
fn generate_method_body_with_deprecation(
    method_accessor: &SlotAccessor,
    obj_expr: &str,
    cast_iid_expr: Option<&str>,
    method: &MethodMeta,
    context: &PythonProjectionContext,
    name_override: Option<&str>,
    sibling_methods: Option<&[MethodMeta]>,
    property_has_getter: bool,
    input_contract: CollectionInputContract,
    deprecation: DeprecationMode,
) -> String {
    let in_params = get_in_params(method);
    let return_type = method.return_type.as_ref();
    let slot_call = method_accessor.call(method.vtable_index);

    let mut out = String::new();
    let dep = format_method_deprecation(context, method, deprecation);

    // Event add: preserve the established token-returning API. When a
    // matching remove method is available, also emit subscribe_<event> and
    // once_<event> helpers that return idempotent unsubscribe callables.
    if method.is_event_add {
        let suffix = method.name.strip_prefix("add_").unwrap_or(&method.name);
        let event_name = to_snake_case(suffix);
        let delegate_typ = in_params.first().map(|p| &p.typ);
        // Find matching remove_<Suffix> in the same interface to know its vtable index.
        let remove_target = format!("remove_{}", suffix);
        let remove_idx = sibling_methods.and_then(|methods| {
            methods
                .iter()
                .find(|m| m.name == remove_target)
                .map(|m| m.vtable_index)
        });

        // on_/subscribe_ accept Python callables, whose arguments are projected,
        // and native delegates, which are registered unchanged.
        let input_signature = py_runtime_delegate_param_type();
        let callable_signature = py_runtime_delegate_callable_type();

        out.push_str(&dep);
        out.push_str(&format!(
            "    def on_{}(self, callback: {}):\n",
            event_name, input_signature,
        ));
        if context.emit_runtime_xml_docs() {
            out.push_str(&method_pydoc(method, &in_params));
        }
        let handler_arg = py_event_handler_arg("callback", delegate_typ, context);
        let invoke_expr = if let Some(iid_expr) = cast_iid_expr {
            format!(
                "{}({obj_expr}, {iid_expr}, {slot_call}, [{handler_arg}])",
                context.support_symbol_reference(PythonSupportSymbol::InvokeIid),
            )
        } else {
            format!("{slot_call}.invoke_obj({obj_expr}, {handler_arg})")
        };
        out.push_str(&format!("        return {invoke_expr}\n"));

        // subscribe_<event>: ergonomic, idempotent cancellation while keeping
        // on_<event>/off_<event> source compatibility.
        if remove_idx.is_some() {
            out.push('\n');
            out.push_str(&dep);
            out.push_str(&format!(
                "    def subscribe_{}(self, callback: {}):\n",
                event_name, input_signature,
            ));
            out.push_str(&format!(
                "        return _dynwinrt_subscribe_event(self.on_{event_name}, self.off_{event_name}, callback)\n"
            ));

            // once_<event>: clear the active flag before callback invocation
            // so same-thread reentrant delivery cannot invoke it twice.
            out.push('\n');
            out.push_str(&dep);
            out.push_str(&format!(
                "    def once_{}(self, callback: {}):\n",
                event_name, callable_signature,
            ));
            out.push_str(&format!(
                "        return _dynwinrt_once_event(self.subscribe_{event_name}, callback, '{event_name}')\n"
            ));
        }
        return out;
    }
    // Event remove
    if method.is_event_remove {
        let event_name = to_snake_case(method.name.strip_prefix("remove_").unwrap_or(&method.name));
        out.push_str(&dep);
        out.push_str(&format!(
            "    def off_{}(self, token: 'DynWinRTValue'):\n",
            event_name
        ));
        if context.emit_runtime_xml_docs() {
            out.push_str(&method_pydoc(method, &in_params));
        }
        let invoke_expr = if let Some(iid_expr) = cast_iid_expr {
            format!(
                "{}({obj_expr}, {iid_expr}, {slot_call}, [token])",
                context.support_symbol_reference(PythonSupportSymbol::InvokeIid),
            )
        } else {
            format!("{slot_call}.invoke({obj_expr}, [token])")
        };
        out.push_str(&format!("        {invoke_expr}\n"));
        return out;
    }

    if method.is_property_getter && in_params.is_empty() {
        let prop_name = to_snake_case(method.name.strip_prefix("get_").unwrap_or(&method.name));
        let py_return = return_type
            .map(|typ| py_property_type(method, typ, AnnotationSurface::Runtime, context))
            .unwrap_or_else(|| "None".to_string());
        out.push_str("    @_property\n");
        out.push_str(&dep);
        out.push_str(&format!("    def {}(self) -> {}:\n", prop_name, py_return));
        if context.emit_runtime_xml_docs() {
            out.push_str(&method_pydoc(method, &in_params));
        }
        let call = build_method_call(
            method_accessor,
            method,
            Some(obj_expr),
            "",
            cast_iid_expr,
            context,
            true,
        );
        emit_method_result_with_indent(&mut out, "        ", &call, method, context);
    } else if method.is_property_setter {
        let prop_name = to_snake_case(method.name.strip_prefix("put_").unwrap_or(&method.name));
        let param_type = in_params
            .first()
            .map(|p| {
                if is_delegate_type(&p.typ, context) {
                    py_runtime_delegate_param_type().to_string()
                } else {
                    super::type_helpers::py_param_type_safe(&p.typ, context)
                }
            })
            .unwrap_or_else(|| "object".to_string());
        if property_has_getter {
            out.push_str(&format!("    @{}.setter\n", prop_name));
            out.push_str(&dep);
            out.push_str(&format!(
                "    def {}(self, value: {}):\n",
                prop_name, param_type
            ));
        } else {
            out.push_str(&dep);
            out.push_str(&format!(
                "    def set_{}(self, value: {}):\n",
                prop_name, param_type
            ));
        }
        if context.emit_runtime_xml_docs() {
            out.push_str(&method_pydoc(method, &in_params));
        }
        let call_expr = if let Some(iid_expr) = cast_iid_expr {
            let arg = in_params
                .first()
                .map(|p| py_wrap_method_arg("value", &p.typ, context))
                .unwrap_or_else(|| "value".to_string());
            format!(
                "{}({obj_expr}, {iid_expr}, {slot_call}, [{arg}])",
                context.support_symbol_reference(PythonSupportSymbol::InvokeIid),
            )
        } else if let Some(p0) = in_params.first()
            && method.params.len() == 1
            && method.params[0].direction == crate::meta::ParamDirection::In
            && method.return_type.is_none()
        {
            if let Some(setter) = fast_scalar_setter_method(&p0.typ) {
                let arg = if matches!(p0.typ, TypeMeta::Enum { .. }) {
                    "int(value)"
                } else {
                    "value"
                };
                format!("{slot_call}.{setter}({obj_expr}, {arg})")
            } else if is_com_object_type(&p0.typ) {
                let arg = py_wrap_method_arg("value", &p0.typ, context);
                format!("{slot_call}.set_obj({obj_expr}, {arg})")
            } else {
                let arg = py_wrap_method_arg("value", &p0.typ, context);
                format!("{slot_call}.invoke({obj_expr}, [{arg}])")
            }
        } else {
            let arg = in_params
                .first()
                .map(|p| py_wrap_method_arg("value", &p.typ, context))
                .unwrap_or_else(|| "value".to_string());
            format!("{slot_call}.invoke({obj_expr}, [{arg}])")
        };
        let needs_temps = method_needs_object_temps(method, input_contract);
        emit_with_temps_if_needed(&mut out, needs_temps, context, |out, indent| {
            out.push_str(&format!("{indent}{call_expr}\n"));
        });
    } else {
        let py_params = py_runtime_method_param_list_for_receiver(method, context, input_contract);
        let py_return = py_method_return_type(method, AnnotationSurface::Runtime, context);
        let method_name = name_override
            .map(|s| s.to_string())
            .unwrap_or_else(|| to_snake_case(&method.name));

        let self_and_params = if py_params.is_empty() {
            "self".to_string()
        } else {
            format!("self, {}", py_params)
        };
        out.push_str(&dep);
        out.push_str(&format!(
            "    def {}({}) -> {}:\n",
            method_name, self_and_params, py_return
        ));
        if context.emit_runtime_xml_docs() {
            out.push_str(&method_pydoc(method, &in_params));
        }

        let args_expr = py_build_method_args_expr(method, context, Some(obj_expr), input_contract);
        let call = build_method_call(
            method_accessor,
            method,
            Some(obj_expr),
            &args_expr,
            cast_iid_expr,
            context,
            true,
        );
        let needs_temps = method_needs_object_temps(method, input_contract);
        emit_with_temps_if_needed(&mut out, needs_temps, context, |out, indent| {
            emit_method_result_with_indent(out, indent, &call, method, context);
        });
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codegen::winrt::python::member_plan::{
        ClassMemberPlan, PlannedMember, class_instance_interfaces,
    };
    use crate::meta::{ParamDirection, ParamMeta};
    use crate::types::{TypeIdentity, TypeIdentityKind};
    use std::process::Command;

    fn overloaded_method(name: &str, vtable_index: usize, typ: TypeMeta) -> MethodMeta {
        MethodMeta {
            name: name.into(),
            raw_name: name.into(),
            vtable_index,
            params: vec![ParamMeta {
                name: "value".into(),
                typ,
                direction: ParamDirection::In,
            }],
            ..Default::default()
        }
    }

    fn interface(name: &str, methods: &[&MethodMeta]) -> InterfaceMeta {
        InterfaceMeta {
            name: name.into(),
            namespace: "Contoso".into(),
            methods: methods.iter().map(|method| (*method).clone()).collect(),
            ..Default::default()
        }
    }

    /// Plan `interfaces` as the instance members of a class and render the first
    /// method group.
    fn instance_group_on(
        interfaces: &[(&str, &[&MethodMeta])],
        context: &PythonProjectionContext,
    ) -> String {
        let class = ClassMeta {
            name: "Reader".into(),
            required_interfaces: interfaces
                .iter()
                .map(|(name, methods)| interface(name, methods))
                .collect(),
            ..Default::default()
        };
        let plan = ClassMemberPlan::new(&class, context);
        let members = class_instance_interfaces(&class)
            .flat_map(|iface| iface.methods.iter().map(move |method| (iface, method)));
        let Some(PlannedMember::Group(group)) = plan.instance.members(members).into_iter().next()
        else {
            panic!("expected a method group");
        };
        generate_instance_method_group(
            group,
            |candidate| InstanceOverload {
                method_accessor: SlotAccessor::Callable(format!("_m_{}", candidate.interface.name)),
                obj_expr: "self._obj".into(),
                cast_iid_expr: None,
                method: candidate.method,
                sibling_methods: None,
                property_has_getter: true,
                input_contract: CollectionInputContract::General,
            },
            context,
        )
    }

    fn instance_group(methods: &[&MethodMeta], context: &PythonProjectionContext) -> String {
        instance_group_on(&[("IReader", methods)], context)
    }

    #[test]
    fn resource_key_contract_reaches_native_overload_groups_without_replacing_lookup() {
        let mut class = crate::meta::parse_class(
            r"C:\Program Files (x86)\Windows Kits\10\UnionMetadata\10.0.26100.0\Windows.winmd",
            "Windows.UI.Xaml",
            "ResourceDictionary",
        )
        .unwrap()
        .expect("stock ResourceDictionary metadata");
        let native = overloaded_method("Lookup2", 6, TypeMeta::I32);
        class
            .required_interfaces
            .push(interface("INative", &[&native]));
        let source = super::super::generator::generate_class(
            &PythonProjectionContext::default(),
            &class,
            &Default::default(),
        );
        assert_eq!(source.matches("def lookup(").count(), 1, "{source}");
        assert!(source.contains("isinstance(_bound[0], str) or"), "{source}");
        assert!(source.contains("\n    lookup2 = lookup\n"), "{source}");
        assert!(
            source.contains("_dynwinrt_property_type.String"),
            "{source}"
        );
    }

    /// Plan `methods` as the statics of `class_name` and render the first method group.
    fn static_group(
        class_name: &str,
        methods: &[&MethodMeta],
        context: &PythonProjectionContext,
    ) -> String {
        let class = ClassMeta {
            name: class_name.into(),
            static_interfaces: vec![interface("IFactoryStatics", methods)],
            ..Default::default()
        };
        let plan = ClassMemberPlan::new(&class, context);
        let members = class
            .static_interfaces
            .iter()
            .flat_map(|iface| iface.methods.iter().map(move |method| (iface, method)));
        let Some(PlannedMember::Group(group)) = plan.statics.members(members).into_iter().next()
        else {
            panic!("expected a method group");
        };
        generate_static_method_group(
            group,
            |candidate| StaticOverload {
                class: &class,
                iface: candidate.interface,
                method: candidate.method,
                kind: StaticOverloadKind::Static,
            },
            context,
        )
    }

    #[test]
    fn overloads_with_the_same_vtable_slot_get_unique_private_names() {
        let first = overloaded_method("Register", 6, TypeMeta::String);
        let second = overloaded_method("Register", 6, TypeMeta::I32);

        let code = instance_group_on(
            &[("IFirst", &[&first]), ("ISecond", &[&second])],
            &PythonProjectionContext::default(),
        );
        assert_eq!(code.matches("def _register_6_").count(), 2, "{code}");
        assert!(code.contains("self._register_6_0(*_bound)"), "{code}");
        assert!(code.contains("self._register_6_1(*_bound)"), "{code}");
    }

    #[test]
    fn shared_single_candidate_uses_a_private_implementation() {
        let method = overloaded_method("Choose", 6, TypeMeta::String);
        let interface = interface("IChooser", &[&method]);
        let group = MethodGroup {
            name: "choose".into(),
            candidates: vec![Candidate {
                interface: &interface,
                method: &method,
                attribute: "_choose_6".into(),
                define: true,
                legacy_preservation: None,
            }],
            legacy_fallback: None,
        };

        let code = generate_instance_method_group(
            &group,
            |candidate| InstanceOverload {
                method_accessor: SlotAccessor::Callable("_m_IChooser".into()),
                obj_expr: "self._obj".into(),
                cast_iid_expr: None,
                method: candidate.method,
                sibling_methods: None,
                property_has_getter: true,
                input_contract: CollectionInputContract::General,
            },
            &PythonProjectionContext::default(),
        );

        assert!(code.contains("def _choose_6(self, value: str)"), "{code}");
        assert!(code.contains("\n    choose = _choose_6\n"), "{code}");
        assert!(!code.contains("def choose(self, value: str)"), "{code}");
    }

    fn enum_type(name: &str, is_flags: bool) -> TypeMeta {
        TypeMeta::Enum {
            namespace: "Contoso".into(),
            name: name.into(),
            underlying: Box::new(TypeMeta::I32),
            members: Vec::new(),
            is_flags,
            doc: None,
            deprecated: None,
        }
    }

    fn assert_contains_in_order(text: &str, first: &str, second: &str) {
        let first_index = text
            .find(first)
            .unwrap_or_else(|| panic!("missing `{first}` in:\n{text}"));
        let second_index = text
            .find(second)
            .unwrap_or_else(|| panic!("missing `{second}` in:\n{text}"));
        assert!(first_index < second_index, "{text}");
    }

    fn extract_generated_block(code: &str, marker: &str) -> String {
        code.find(marker)
            .map(|index| code[index..].to_string())
            .unwrap_or_else(|| panic!("missing `{marker}` in:\n{code}"))
    }

    fn run_python(script: &str) -> String {
        fn invoke(
            program: &str,
            args: &[&str],
            script: &str,
        ) -> std::io::Result<std::process::Output> {
            let mut command = Command::new(program);
            for arg in args {
                command.arg(arg);
            }
            command.arg(script).output()
        }

        let output = invoke("python", &["-c"], script).or_else(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                invoke("py", &["-3", "-c"], script)
            } else {
                Err(error)
            }
        });
        let output = output.unwrap_or_else(|error| panic!("failed to launch Python: {error}"));
        assert!(
            output.status.success(),
            "python script failed\nstdout:\n{}\nstderr:\n{}\nscript:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
            script
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    #[test]
    fn static_delegate_return_stays_raw() {
        let method = MethodMeta {
            name: "GetHandler".into(),
            raw_name: "GetHandler".into(),
            vtable_index: 6,
            return_type: Some(TypeMeta::Interface {
                namespace: "Contoso".into(),
                name: "Handler".into(),
                iid: "11111111-1111-1111-1111-111111111111".into(),
            }),
            ..Default::default()
        };
        let iface = InterfaceMeta {
            name: "IWidgetStatics".into(),
            methods: vec![method.clone()],
            ..Default::default()
        };
        let class = ClassMeta {
            name: "Widget".into(),
            ..Default::default()
        };
        let delegate_identity = method
            .return_type
            .as_ref()
            .unwrap()
            .type_identity()
            .with_kind(TypeIdentityKind::Delegate);
        let context = PythonProjectionContext::standalone([delegate_identity]).unwrap();
        let code = generate_static_method_invoke(&class, &iface, &method, &context);

        assert!(
            code.contains("def get_handler() -> DynWinRTValue | None:"),
            "{code}"
        );
        assert!(code.contains(".get_obj_or_none()"), "{code}");
        assert!(!code.contains("_dynwinrt_symbol('handler', 'Handler')"));
    }

    #[test]
    fn async_operation_returns_typed_awaitable_without_waiting() {
        let method = MethodMeta {
            name: "LoadAsync".into(),
            raw_name: "LoadAsync".into(),
            vtable_index: 6,
            return_type: Some(TypeMeta::AsyncOperation(Box::new(TypeMeta::U32))),
            ..Default::default()
        };

        let code = generate_method_body(
            &SlotAccessor::Callable("_m_IReader".into()),
            "self._obj",
            None,
            &method,
            &PythonProjectionContext::default(),
            None,
            None,
            true,
            CollectionInputContract::General,
        );

        assert!(code.contains("def load_async(self) -> WinRTCoroutine[int]:"));
        assert!(code.contains("return _dynwinrt_track_projected(_DynWinRTAsync("));
        assert!(code.contains("'WinRTAsync')"));
        assert!(code.contains("lambda value: value.to_u32()"));
        assert!(!code.contains(".wait()"));
    }

    #[test]
    fn async_operation_with_progress_converts_result_and_progress() {
        let method = MethodMeta {
            name: "WriteAsync".into(),
            raw_name: "WriteAsync".into(),
            vtable_index: 6,
            params: vec![ParamMeta {
                name: "buffer".into(),
                typ: TypeMeta::Object,
                direction: crate::meta::ParamDirection::In,
            }],
            return_type: Some(TypeMeta::AsyncOperationWithProgress(
                Box::new(TypeMeta::U32),
                Box::new(TypeMeta::U64),
            )),
            ..Default::default()
        };

        let code = generate_method_body(
            &SlotAccessor::Callable("_m_IOutputStream".into()),
            "self._obj",
            None,
            &method,
            &PythonProjectionContext::default(),
            None,
            None,
            true,
            CollectionInputContract::General,
        );

        assert!(code.contains(
            "def write_async(self, buffer: _DynWinRTObjectInput) -> WinRTCoroutineWithProgress[int, int]:"
        ));
        assert!(code.contains("return _dynwinrt_track_projected(_DynWinRTAsyncWithProgress("));
        assert!(code.contains("'WinRTAsyncWithProgress')"));
        assert!(code.contains("lambda value: value.to_u32()"));
        assert!(code.contains("lambda value: value.to_u64()"));
        assert!(!code.contains(".wait()"));
    }

    #[test]
    fn instance_overloads_merge_numeric_suffixes() {
        let first = MethodMeta {
            name: "Read".into(),
            raw_name: "Read".into(),
            vtable_index: 6,
            params: vec![ParamMeta {
                name: "value".into(),
                typ: TypeMeta::String,
                direction: crate::meta::ParamDirection::In,
            }],
            ..Default::default()
        };
        let second = MethodMeta {
            name: "Read2".into(),
            raw_name: "Read2".into(),
            vtable_index: 7,
            params: vec![ParamMeta {
                name: "value".into(),
                typ: TypeMeta::I32,
                direction: crate::meta::ParamDirection::In,
            }],
            ..Default::default()
        };
        let code = instance_group(&[&first, &second], &PythonProjectionContext::default());
        assert!(code.contains("def _read_6(self, value: str)"));
        assert!(code.contains("def _read_7(self, value: int)"));
        assert!(code.contains("def read(self, *args, **kwargs)"));
        assert!(code.contains("isinstance(_bound[0], str)"));
        assert!(code.contains(
            "isinstance(_bound[0], int) and not isinstance(_bound[0], bool) and not isinstance(_bound[0], __import__('enum').Enum)"
        ));
    }

    #[test]
    fn delegate_overload_accepts_callable_value_and_native_delegate() {
        let callback = MethodMeta {
            name: "Run".into(),
            raw_name: "Run".into(),
            vtable_index: 6,
            params: vec![ParamMeta {
                name: "handler".into(),
                typ: TypeMeta::Delegate {
                    namespace: "Contoso".into(),
                    name: "WorkItemHandler".into(),
                    iid: "11111111-1111-1111-1111-111111111111".into(),
                },
                direction: crate::meta::ParamDirection::In,
            }],
            ..Default::default()
        };
        let text = MethodMeta {
            name: "Run2".into(),
            raw_name: "Run2".into(),
            vtable_index: 7,
            params: vec![ParamMeta {
                name: "value".into(),
                typ: TypeMeta::String,
                direction: crate::meta::ParamDirection::In,
            }],
            ..Default::default()
        };
        let context =
            PythonProjectionContext::standalone([callback.params[0].typ.type_identity()]).unwrap();
        let code = instance_group_on(&[("IRunner", &[&callback, &text])], &context);
        assert!(code.contains("callable(_bound[0])"));
        assert!(code.contains("isinstance(_bound[0], DynWinRtDelegate)"));
        assert!(code.contains("_dynwinrt_delegate(handler,"));
        assert!(code.contains("'work_item_handler', 'IID_WorkItemHandler'"));
        assert!(code.contains("'work_item_handler', 'WorkItemHandler_PARAM_TYPES'"));

        let public = extract_generated_block(&code, "    def run(self, *args, **kwargs):");
        let script = format!(
            r#"
def _dynwinrt_bind_overload(names, args, kwargs):
    if kwargs or len(args) != len(names):
        return None
    return args

class DynWinRTValue:
    pass

class DynWinRtDelegate:
    pass

class Runner:
    def _run_6(self, handler):
        return "delegate"
    def _run_7(self, value):
        return "text"
{public}

print(Runner().run(DynWinRtDelegate()))
"#
        );
        assert_eq!(run_python(&script), "delegate");
    }

    #[test]
    fn event_helpers_preserve_tokens_and_are_idempotent() {
        let handler_type = TypeMeta::Parameterized {
            namespace: "Windows.Foundation".into(),
            name: "TypedEventHandler`2".into(),
            piid: "11111111-1111-1111-1111-111111111111".into(),
            args: vec![
                TypeMeta::RuntimeClass {
                    namespace: "Contoso".into(),
                    name: "Widget".into(),
                    default_interface: None,
                },
                TypeMeta::Object,
            ],
        };
        let context = PythonProjectionContext::standalone([
            handler_type
                .type_identity()
                .with_kind(TypeIdentityKind::Delegate),
            TypeIdentity::named(TypeIdentityKind::Class, "Contoso", "Widget"),
        ])
        .unwrap();
        let add = MethodMeta {
            name: "add_Changed".into(),
            raw_name: "add_Changed".into(),
            vtable_index: 6,
            params: vec![ParamMeta {
                name: "handler".into(),
                typ: handler_type,
                direction: crate::meta::ParamDirection::In,
            }],
            is_event_add: true,
            ..Default::default()
        };
        let remove = MethodMeta {
            name: "remove_Changed".into(),
            raw_name: "remove_Changed".into(),
            vtable_index: 7,
            params: vec![ParamMeta {
                name: "token".into(),
                typ: TypeMeta::I64,
                direction: crate::meta::ParamDirection::In,
            }],
            is_event_remove: true,
            ..Default::default()
        };
        let siblings = vec![add.clone(), remove];
        let code = generate_method_body(
            &SlotAccessor::Callable("_m_IWidget".into()),
            "self._obj",
            None,
            &add,
            &context,
            None,
            Some(&siblings),
            true,
            CollectionInputContract::General,
        );

        assert!(code.contains("def on_changed(self, callback:"));
        assert!(
            code.contains(
                "return _m_IWidget(6).invoke_obj(self._obj, _dynwinrt_delegate(callback, "
            )
        );
        assert!(code.contains("def subscribe_changed(self, callback:"));
        assert!(code.contains(
            "return _dynwinrt_subscribe_event(self.on_changed, self.off_changed, callback)"
        ));
        assert!(code.contains("def once_changed(self, callback:"));
        assert!(
            code.contains(
                "return _dynwinrt_once_event(self.subscribe_changed, callback, 'changed')"
            )
        );
    }

    #[test]
    fn fixed_event_delegate_uses_generated_iid_and_parameter_types() {
        let add = MethodMeta {
            name: "add_Click".into(),
            raw_name: "add_Click".into(),
            vtable_index: 6,
            params: vec![ParamMeta {
                name: "handler".into(),
                typ: TypeMeta::Interface {
                    namespace: "Contoso".into(),
                    name: "RoutedEventHandler".into(),
                    iid: "11111111-1111-1111-1111-111111111111".into(),
                },
                direction: crate::meta::ParamDirection::In,
            }],
            is_event_add: true,
            ..Default::default()
        };
        let delegate_identity = add.params[0]
            .typ
            .type_identity()
            .with_kind(TypeIdentityKind::Delegate);
        let context = PythonProjectionContext::standalone([delegate_identity]).unwrap();
        let code = generate_method_body(
            &SlotAccessor::Callable("_m_IButton".into()),
            "self._obj",
            None,
            &add,
            &context,
            None,
            Some(std::slice::from_ref(&add)),
            true,
            CollectionInputContract::General,
        );

        assert!(code.contains("'routed_event_handler', 'IID_RoutedEventHandler'"));
        assert!(code.contains("'routed_event_handler', 'RoutedEventHandler_PARAM_TYPES'"));
        assert!(!code.contains("DynWinRTType.object().iid()"));
    }

    #[test]
    fn static_overloads_generate_one_dispatcher() {
        let first = MethodMeta {
            name: "Create".into(),
            raw_name: "Create".into(),
            vtable_index: 6,
            ..Default::default()
        };
        let second = MethodMeta {
            name: "Create2".into(),
            raw_name: "Create2".into(),
            vtable_index: 7,
            params: vec![ParamMeta {
                name: "value".into(),
                typ: TypeMeta::String,
                direction: crate::meta::ParamDirection::In,
            }],
            ..Default::default()
        };
        let code = static_group(
            "Factory",
            &[&first, &second],
            &PythonProjectionContext::default(),
        );
        assert!(code.contains("def _create_6()"));
        assert!(code.contains("def _create_7(value: str)"));
        assert!(code.contains("def create(*args, **kwargs)"));
    }

    #[test]
    fn python_numeric_overload_instance_dispatch_is_declaration_order_independent() {
        let wide = overloaded_method("Read2", 7, TypeMeta::I32);
        let narrow = overloaded_method("Read", 6, TypeMeta::I8);

        let forward = instance_group(&[&wide, &narrow], &PythonProjectionContext::default());
        let reverse = instance_group(&[&narrow, &wide], &PythonProjectionContext::default());

        assert_eq!(forward, reverse);
        assert_contains_in_order(
            &forward,
            "-128 <= _bound[0] <= 127",
            "-2147483648 <= _bound[0] <= 2147483647",
        );
    }

    #[test]
    fn python_numeric_overload_dispatch_separates_bool_char16_ranges_and_float() {
        let float = overloaded_method("Pick6", 11, TypeMeta::F64);
        let unsigned = overloaded_method("Pick5", 10, TypeMeta::U8);
        let string = overloaded_method("Pick4", 9, TypeMeta::String);
        let char16 = overloaded_method("Pick3", 8, TypeMeta::Char16);
        let boolean = overloaded_method("Pick2", 7, TypeMeta::Bool);
        let signed = overloaded_method("Pick", 6, TypeMeta::I8);
        let code = instance_group(
            &[&float, &unsigned, &string, &char16, &boolean, &signed],
            &PythonProjectionContext::default(),
        );

        assert_contains_in_order(
            &code,
            "if _bound is not None and isinstance(_bound[0], bool):",
            "if _bound is not None and isinstance(_bound[0], int) and not isinstance(_bound[0], bool) and not isinstance(_bound[0], __import__('enum').Enum) and -128 <= _bound[0] <= 127:",
        );
        assert_contains_in_order(
            &code,
            "if _bound is not None and isinstance(_bound[0], str) and len(_bound[0]) == 1 and ord(_bound[0]) <= 65535:",
            "if _bound is not None and isinstance(_bound[0], str):",
        );
        assert_contains_in_order(
            &code,
            "if _bound is not None and isinstance(_bound[0], int) and not isinstance(_bound[0], bool) and not isinstance(_bound[0], __import__('enum').Enum) and -128 <= _bound[0] <= 127:",
            "if _bound is not None and isinstance(_bound[0], int) and not isinstance(_bound[0], bool) and not isinstance(_bound[0], __import__('enum').Enum) and 0 <= _bound[0] <= 255:",
        );
        assert_contains_in_order(
            &code,
            "if _bound is not None and isinstance(_bound[0], int) and not isinstance(_bound[0], bool) and not isinstance(_bound[0], __import__('enum').Enum) and 0 <= _bound[0] <= 255:",
            "if _bound is not None and isinstance(_bound[0], (int, float)) and not isinstance(_bound[0], bool) and not isinstance(_bound[0], __import__('enum').Enum):",
        );
        assert!(code.contains("raise TypeError(\"No matching overload for pick\")"));
        assert!(
            !code.contains(
                "if _bound is not None and isinstance(_bound[0], int) and not isinstance(_bound[0], bool) and not isinstance(_bound[0], __import__('enum').Enum):"
            ),
            "{code}"
        );
    }

    #[test]
    fn python_numeric_overload_static_dispatch_is_declaration_order_independent() {
        let integer = overloaded_method("Create", 6, TypeMeta::I16);
        let float = overloaded_method("Create2", 7, TypeMeta::F64);

        let forward = static_group(
            "Factory",
            &[&float, &integer],
            &PythonProjectionContext::default(),
        );
        let reverse = static_group(
            "Factory",
            &[&integer, &float],
            &PythonProjectionContext::default(),
        );

        assert_eq!(forward, reverse);
        assert_contains_in_order(
            &forward,
            "-32768 <= _bound[0] <= 32767",
            "isinstance(_bound[0], (int, float)) and not isinstance(_bound[0], bool) and not isinstance(_bound[0], __import__('enum').Enum)",
        );
    }

    #[test]
    fn python_known_int_enum_instance_overload_prefers_enum_over_i8_in_both_orders() {
        let integer = overloaded_method("Read", 6, TypeMeta::I8);
        let enumeration = overloaded_method("Read2", 7, enum_type("Mode", false));
        let context =
            PythonProjectionContext::standalone([enum_type("Mode", false).type_identity()])
                .unwrap();

        let forward = instance_group(&[&integer, &enumeration], &context);
        let reverse = instance_group(&[&enumeration, &integer], &context);

        let forward_dispatcher =
            extract_generated_block(&forward, "    def read(self, *args, **kwargs):\n");
        let reverse_dispatcher =
            extract_generated_block(&reverse, "    def read(self, *args, **kwargs):\n");
        let script = format!(
            r#"from enum import IntEnum
import json

class DynWinRTValue:
    pass

def _dynwinrt_bind_overload(parameter_names, args, kwargs):
    if kwargs:
        if args:
            return None
        if len(kwargs) != len(parameter_names) or any(name not in kwargs for name in parameter_names):
            return None
        return tuple(kwargs[name] for name in parameter_names)
    return args if len(args) == len(parameter_names) else None

def _dynwinrt_symbol(module, name):
    return globals()[name]

class Mode(IntEnum):
    VALUE = 1

class OtherMode(IntEnum):
    VALUE = 1

class ReaderForward:
    def _read_6(self, value):
        return "i8"

    def _read_7(self, value):
        return "enum"

{forward_dispatcher}

class ReaderReverse:
    def _read_6(self, value):
        return "i8"

    def _read_7(self, value):
        return "enum"

{reverse_dispatcher}

def exercise(reader_type):
    reader = reader_type()
    results = [reader.read(Mode.VALUE), reader.read(7)]
    try:
        reader.read(OtherMode.VALUE)
    except TypeError as error:
        results.append(type(error).__name__)
    else:
        results.append("unexpected")
    return results

print(json.dumps([exercise(ReaderForward), exercise(ReaderReverse)]))
"#
        );

        assert_eq!(
            run_python(&script),
            r#"[["enum", "i8", "TypeError"], ["enum", "i8", "TypeError"]]"#
        );
    }

    #[test]
    fn python_known_int_flag_static_overload_prefers_enum_over_i32_in_both_orders() {
        let integer = overloaded_method("Create", 6, TypeMeta::I32);
        let flags = overloaded_method("Create2", 7, enum_type("Options", true));
        let context =
            PythonProjectionContext::standalone([enum_type("Options", true).type_identity()])
                .unwrap();
        let forward = static_group("FactoryForward", &[&integer, &flags], &context);
        let reverse = static_group("FactoryReverse", &[&flags, &integer], &context);

        let forward_dispatcher = extract_generated_block(
            &forward,
            "    @staticmethod\n    def create(*args, **kwargs):\n",
        );
        let reverse_dispatcher = extract_generated_block(
            &reverse,
            "    @staticmethod\n    def create(*args, **kwargs):\n",
        );
        let script = format!(
            r#"from enum import IntFlag
import json

class DynWinRTValue:
    pass

def _dynwinrt_bind_overload(parameter_names, args, kwargs):
    if kwargs:
        if args:
            return None
        if len(kwargs) != len(parameter_names) or any(name not in kwargs for name in parameter_names):
            return None
        return tuple(kwargs[name] for name in parameter_names)
    return args if len(args) == len(parameter_names) else None

def _dynwinrt_symbol(module, name):
    return globals()[name]

class Options(IntFlag):
    A = 1
    B = 2

class OtherOptions(IntFlag):
    A = 1

class FactoryForward:
    @staticmethod
    def _create_6(value):
        return "i32"

    @staticmethod
    def _create_7(value):
        return "enum"

{forward_dispatcher}

class FactoryReverse:
    @staticmethod
    def _create_6(value):
        return "i32"

    @staticmethod
    def _create_7(value):
        return "enum"

{reverse_dispatcher}

def exercise(factory_type):
    results = [factory_type.create(Options.A | Options.B), factory_type.create(42)]
    try:
        factory_type.create(OtherOptions.A)
    except TypeError as error:
        results.append(type(error).__name__)
    else:
        results.append("unexpected")
    return results

print(json.dumps([exercise(FactoryForward), exercise(FactoryReverse)]))
"#
        );

        assert_eq!(
            run_python(&script),
            r#"[["enum", "i32", "TypeError"], ["enum", "i32", "TypeError"]]"#
        );
    }

    fn interface_type(name: &str, iid: &str) -> TypeMeta {
        TypeMeta::Interface {
            namespace: "Contoso".into(),
            name: name.into(),
            iid: iid.into(),
        }
    }

    fn widget_type() -> TypeMeta {
        TypeMeta::RuntimeClass {
            namespace: "Contoso".into(),
            name: "Widget".into(),
            default_interface: Some(Box::new(interface_type(
                "IWidget",
                "22222222-2222-2222-2222-222222222222",
            ))),
        }
    }

    #[test]
    fn interface_overloads_accept_query_interface_only_after_exact_guards_fail() {
        let foo = interface_type("IFoo", "11111111-1111-1111-1111-111111111111");
        let by_interface = overloaded_method("Write", 6, foo.clone());
        let by_class = overloaded_method("Write2", 7, widget_type());
        let by_text = overloaded_method("Write3", 8, TypeMeta::String);
        let context = PythonProjectionContext::standalone([
            foo.type_identity(),
            widget_type().type_identity(),
        ])
        .unwrap();

        let code = instance_group(&[&by_text, &by_class, &by_interface], &context);
        let exact_interface = "if _bound is not None and isinstance(_bound[0], _dynwinrt_symbol('contoso__i_foo', 'IFoo')):";
        let relaxed_interface = "if _bound is not None and (isinstance(_bound[0], _dynwinrt_symbol('contoso__i_foo', 'IFoo')) or _dynwinrt_can_cast(_bound[0], IID_ARG_Contoso_IFoo)):";
        assert_eq!(code.matches(exact_interface).count(), 1, "{code}");
        assert_eq!(code.matches(relaxed_interface).count(), 1, "{code}");
        assert_eq!(
            code.matches("_dynwinrt_can_cast(_bound[0], IID_ARG_Contoso_Widget)")
                .count(),
            1,
            "only interface candidates are retried: {code}"
        );
        for first_pass in [
            "isinstance(_bound[0], str):",
            exact_interface,
            "_dynwinrt_can_cast(_bound[0], IID_ARG_Contoso_Widget):",
        ] {
            assert_contains_in_order(&code, first_pass, relaxed_interface);
        }

        let dispatcher = extract_generated_block(&code, "    def write(self, *args, **kwargs):\n");
        let script = format!(
            r#"import json

class DynWinRTValue:
    def __init__(self, *interfaces):
        self.interfaces = set(interfaces)

    def cast(self, iid):
        if iid not in self.interfaces:
            raise OSError('E_NOINTERFACE')
        return DynWinRTValue(*self.interfaces)

    def release(self):
        pass

IID_ARG_Contoso_IFoo = 'IFoo'
IID_ARG_Contoso_Widget = 'IWidget'

def _dynwinrt_bind_overload(parameter_names, args, kwargs):
    if len(args) > len(parameter_names):
        return None
    bound = list(args)
    for name in parameter_names[len(args):]:
        if name not in kwargs:
            return None
        bound.append(kwargs[name])
    if len(kwargs) != len(parameter_names) - len(args):
        return None
    return tuple(bound)

def _dynwinrt_can_cast(value, iid):
    raw = getattr(value, '_obj', value)
    if not isinstance(raw, DynWinRTValue):
        return False
    try:
        projected = raw.cast(iid)
    except OSError:
        return False
    projected.release()
    return True

def _dynwinrt_symbol(module, name):
    return globals()[name]

class IFoo:
    def __init__(self, obj):
        self._obj = obj

class Widget:
    def __init__(self, obj):
        self._obj = obj

class PythonFoo(IFoo):
    def __init__(self):
        pass

class Writer:
    def _write_6(self, value):
        return "interface"

    def _write_7(self, value):
        return "runtime class"

    def _write_8(self, value):
        return "text"

{dispatcher}

writer = Writer()
results = [
    writer.write(Widget(DynWinRTValue('IWidget', 'IFoo'))),
    writer.write(IFoo(DynWinRTValue('IFoo'))),
    writer.write(PythonFoo()),
    writer.write(Widget(DynWinRTValue('IFoo'))),
    writer.write(DynWinRTValue('IFoo')),
    writer.write(value=DynWinRTValue('IFoo')),
    writer.write('text'),
]
for rejected in (DynWinRTValue(), object(), None):
    try:
        writer.write(rejected)
    except TypeError:
        results.append("TypeError")
    else:
        results.append("unexpected")
print(json.dumps(results))
"#
        );

        assert_eq!(
            run_python(&script),
            r#"["runtime class", "interface", "interface", "interface", "interface", "interface", "text", "TypeError", "TypeError", "TypeError"]"#
        );
    }

    #[test]
    fn static_interface_overloads_retry_with_query_interface() {
        let foo = interface_type("IFoo", "11111111-1111-1111-1111-111111111111");
        let by_interface = overloaded_method("Create", 6, foo.clone());
        let by_text = overloaded_method("Create2", 7, TypeMeta::String);
        let context = PythonProjectionContext::standalone([foo.type_identity()]).unwrap();

        let code = static_group("Factory", &[&by_interface, &by_text], &context);

        assert_contains_in_order(
            &code,
            "if _bound is not None and isinstance(_bound[0], str):",
            "if _bound is not None and (isinstance(_bound[0], _dynwinrt_symbol('contoso__i_foo', 'IFoo')) or _dynwinrt_can_cast(_bound[0], IID_ARG_Contoso_IFoo)):\n            return Factory._create_6(*_bound)\n",
        );
    }

    #[test]
    fn param_guards_are_permissive_only_for_known_interfaces() {
        let foo = interface_type("IFoo", "11111111-1111-1111-1111-111111111111");
        let handler = interface_type("Handler", "33333333-3333-3333-3333-333333333333");
        let context = PythonProjectionContext::standalone([
            foo.type_identity(),
            widget_type().type_identity(),
            handler
                .type_identity()
                .with_kind(TypeIdentityKind::Delegate),
        ])
        .unwrap();

        let guard = param_guard("value", &foo, &context);
        assert_eq!(
            guard.strict,
            "isinstance(value, _dynwinrt_symbol('contoso__i_foo', 'IFoo'))"
        );
        assert_eq!(
            guard.permissive.as_deref(),
            Some(
                "(isinstance(value, _dynwinrt_symbol('contoso__i_foo', 'IFoo')) or _dynwinrt_can_cast(value, IID_ARG_Contoso_IFoo))"
            )
        );
        for strict_only in [
            widget_type(),
            handler,
            TypeMeta::String,
            TypeMeta::Object,
            interface_type(
                "IUnknownToProjection",
                "44444444-4444-4444-4444-444444444444",
            ),
        ] {
            assert_eq!(
                param_guard("value", &strict_only, &context).permissive,
                None,
                "{strict_only:?}"
            );
        }
    }
}
