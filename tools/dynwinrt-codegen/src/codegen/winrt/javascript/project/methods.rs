// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runtime class method projection.

use super::*;
use crate::codegen::winrt::javascript::JavaScriptProjectionContext;
use crate::codegen::winrt::javascript::nullability::{
    OutputPosition, OutputSite, apply_nullability, output_admits_null,
};
use crate::codegen::winrt::javascript::signature::ref_marker;

fn projected_method_outputs(method: &MethodMeta) -> Vec<(usize, &TypeMeta)> {
    let mut result_index = 0;
    let mut outputs = Vec::new();
    for param in &method.params {
        match param.direction {
            ParamDirection::Out | ParamDirection::OutFill => {
                outputs.push((result_index, &param.typ));
                result_index += 1;
            }
            ParamDirection::In => {}
        }
    }
    if !fill_array_uses_retval_count(method)
        && let Some(return_type) = method.return_type.as_ref()
    {
        outputs.push((result_index, return_type));
    }
    outputs
}

pub(super) fn projected_ts_return_type(
    context: &JavaScriptProjectionContext,
    typ: Option<&TypeMeta>,
    is_async: bool,
    known_types: &HashSet<String>,
    delegate_names: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
) -> String {
    projected_ts_return_type_at_site(
        context,
        typ,
        is_async,
        OutputSite::of(OutputPosition::Return),
        known_types,
        delegate_names,
        delegate_sigs,
    )
}

pub(super) fn projected_ts_return_type_at_site(
    context: &JavaScriptProjectionContext,
    typ: Option<&TypeMeta>,
    is_async: bool,
    site: OutputSite,
    known_types: &HashSet<String>,
    delegate_names: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
) -> String {
    match typ {
        Some(TypeMeta::AsyncOperation(inner)) => format!(
            "Promise<{}>",
            projected_ts_return_type_at_site(
                context,
                Some(inner),
                false,
                site.nested(OutputPosition::AsyncResult),
                known_types,
                delegate_names,
                delegate_sigs,
            )
        ),
        Some(TypeMeta::AsyncOperationWithProgress(result, _)) => {
            let inner = projected_ts_return_type_at_site(
                context,
                Some(result),
                false,
                site.nested(OutputPosition::AsyncResult),
                known_types,
                delegate_names,
                delegate_sigs,
            );
            format!(
                "Promise<{i}> & {{ progress(cb: (value: unknown) => void): Promise<{i}> & {{ progress: any; toPromise(): Promise<{i}>; cancel(): void; }}; toPromise(): Promise<{i}>; cancel(): void; }}",
                i = inner
            )
        }
        Some(TypeMeta::Array(inner))
            if is_projected_delegate_type(context, Some(inner), delegate_names) =>
        {
            if let Some(name) =
                supported_delegate_name(context, inner, delegate_names, delegate_sigs)
            {
                let callable = context.delegate_helper_name(&name, "delegate-callable", "Callable");
                format!("Array<{callable} | null>")
            } else {
                "Array<DynWinRtValue | null>".into()
            }
        }
        Some(inner) if is_projected_delegate_type(context, Some(inner), delegate_names) => {
            let projected = if let Some(name) =
                supported_delegate_name(context, inner, delegate_names, delegate_sigs)
            {
                let callable = context.delegate_helper_name(&name, "delegate-callable", "Callable");
                format!("{callable} | null")
            } else {
                "DynWinRtValue | null".into()
            };
            if is_async {
                format!("Promise<{projected}>")
            } else {
                projected
            }
        }
        Some(TypeMeta::AsyncAction) => "Promise<void>".to_string(),
        Some(TypeMeta::AsyncActionWithProgress(_)) => {
            ts_return_type_safe(context, typ, false, known_types)
        }
        Some(inner) => {
            let effective_site = if is_async {
                site.nested(OutputPosition::AsyncResult)
            } else {
                site
            };
            let nullable = output_admits_null(inner, effective_site, false);
            if is_async {
                let base = ts_return_type_safe(context, Some(inner), false, known_types);
                format!("Promise<{}>", apply_nullability(base, nullable))
            } else {
                let base = ts_return_type_safe(context, Some(inner), false, known_types);
                apply_nullability(base, nullable)
            }
        }
        None => ts_return_type_safe(context, None, is_async, known_types),
    }
}

pub(super) fn convert_projected_return(
    context: &JavaScriptProjectionContext,
    expr: &str,
    typ: Option<&TypeMeta>,
    known_types: &HashSet<String>,
    delegate_names: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
) -> String {
    match typ {
        Some(TypeMeta::Array(inner))
            if is_projected_delegate_type(context, Some(inner), delegate_names) =>
        {
            if let Some(name) =
                supported_delegate_name(context, inner, delegate_names, delegate_sigs)
            {
                let from_value =
                    ref_marker(&context.delegate_helper_name(&name, "delegate-wrap", "FromValue"));
                format!(
                    "{}({expr}, {from_value})",
                    ref_marker("projectOwnedDelegateArray"),
                )
            } else {
                format!("{expr}.asArray().toValues().map(v => v.isNull() ? null : v)")
            }
        }
        Some(inner) if is_projected_delegate_type(context, Some(inner), delegate_names) => {
            if let Some(name) =
                supported_delegate_name(context, inner, delegate_names, delegate_sigs)
            {
                let from_value =
                    ref_marker(&context.delegate_helper_name(&name, "delegate-wrap", "FromValue"));
                format!(
                    "{}({expr}, {from_value})",
                    ref_marker("projectOwnedDelegate"),
                )
            } else {
                format!("((v) => v.isNull() ? null : v)({expr})")
            }
        }
        _ => convert_return(context, expr, typ, false, known_types, &NO_DEFERRED),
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

fn fast_getter_methods(typ: Option<&TypeMeta>) -> Option<(&'static str, Option<&'static str>)> {
    match typ.map(TypeMeta::underlying_type) {
        Some(TypeMeta::String) => Some(("getString", Some("getStringOnIid"))),
        Some(TypeMeta::Bool) => Some(("getBool", Some("getBoolOnIid"))),
        Some(TypeMeta::I32) => Some(("getI32", Some("getI32OnIid"))),
        Some(TypeMeta::U32) => Some(("getU32", Some("getU32OnIid"))),
        Some(TypeMeta::I64) => Some(("getI64", None)),
        Some(TypeMeta::U64) => Some(("getU64", None)),
        Some(TypeMeta::F32) => Some(("getF32", None)),
        Some(TypeMeta::F64) => Some(("getF64", Some("getF64OnIid"))),
        Some(inner) if is_com_object_type(inner) => Some(("getObj", Some("getObjOnIid"))),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn fast_getter_expression(
    context: &JavaScriptProjectionContext,
    iface_var: &str,
    vtable_index: usize,
    obj_expr: &str,
    cast_iid: Option<&str>,
    typ: Option<&TypeMeta>,
    known_types: &HashSet<String>,
    delegate_names: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
) -> Option<(String, bool)> {
    let (method, on_iid_method) = fast_getter_methods(typ)?;
    let m_call = interface_method_call(iface_var, vtable_index);
    let (call_expr, consumed_cast) = match (cast_iid, on_iid_method) {
        (Some(iid), Some(on_iid)) => (format!("{m_call}.{on_iid}(this._obj, {iid})"), true),
        _ => (format!("{m_call}.{method}({obj_expr})"), false),
    };
    if method != "getObj" {
        return Some((call_expr, consumed_cast));
    }
    Some((
        convert_projected_return(
            context,
            &call_expr,
            typ,
            known_types,
            delegate_names,
            delegate_sigs,
        ),
        consumed_cast,
    ))
}

/// Build an invocation expression using P2 typed 0-in/1-in/2-in direct invoke fast paths
/// when the method has 0 out/out-fill parameters and exactly 1 return value.
/// Returns `(invoke_expr, fused_direct_return, consumed_cast)` where:
/// - `fused_direct_return` is `true` when `invoke_expr` already returns the final JS
///   primitive (`getString`, `getI32`, `invokeHstringToString`, `invokeObjToBool`, etc.)
///   and must NOT be passed through `convert_projected_return`.
/// - `consumed_cast` is `true` when `cast_iid` was fused into a `get*OnIid` call.
#[allow(clippy::too_many_arguments)]
fn build_single_output_invoke(
    context: &JavaScriptProjectionContext,
    iface_var: &str,
    method: &MethodMeta,
    obj_expr: &str,
    cast_iid: Option<&str>,
    in_params: &[&crate::meta::ParamMeta],
    args_expr: &str,
    needs_owned_inputs: bool,
    allow_fused_direct: bool,
) -> (String, bool, bool) {
    let m_call = interface_method_call(iface_var, method.vtable_index);
    let has_only_in_params = method
        .params
        .iter()
        .all(|p| p.direction == ParamDirection::In);
    if has_only_in_params && method.return_type.is_some() {
        let return_type = method.return_type.as_ref();
        match in_params {
            [] if allow_fused_direct => {
                if let Some((getter, on_iid)) = fast_getter_methods(return_type) {
                    let (call_expr, consumed_cast) = match (cast_iid, on_iid) {
                        (Some(iid), Some(on_iid_name)) => {
                            (format!("{m_call}.{on_iid_name}(this._obj, {iid})"), true)
                        }
                        _ => (format!("{m_call}.{getter}({obj_expr})"), false),
                    };
                    return (call_expr, getter != "getObj", consumed_cast);
                }
            }
            [p0] => {
                let p0_name = to_camel_case(&p0.name);
                match p0.typ.underlying_type() {
                    TypeMeta::String => {
                        if allow_fused_direct && matches!(return_type, Some(TypeMeta::String)) {
                            return (
                                format!("{m_call}.invokeHstringToString({obj_expr}, {p0_name})"),
                                true,
                                false,
                            );
                        }
                        return (
                            format!("{m_call}.invokeHstring({obj_expr}, {p0_name})"),
                            false,
                            false,
                        );
                    }
                    TypeMeta::I32 => {
                        return (
                            format!("{m_call}.invokeI32({obj_expr}, {p0_name})"),
                            false,
                            false,
                        );
                    }
                    TypeMeta::U32 => {
                        let norm = normalize_unsigned_flags(context, &p0_name, &p0.typ);
                        return (
                            format!("{m_call}.invokeU32({obj_expr}, {norm})"),
                            false,
                            false,
                        );
                    }
                    TypeMeta::F64 => {
                        return (
                            format!("{m_call}.invokeF64({obj_expr}, {p0_name})"),
                            false,
                            false,
                        );
                    }
                    TypeMeta::Bool => {
                        return (
                            format!("{m_call}.invokeBool({obj_expr}, {p0_name})"),
                            false,
                            false,
                        );
                    }
                    typ if is_com_object_type(typ) => {
                        let (call, fused) =
                            if allow_fused_direct && matches!(return_type, Some(TypeMeta::Bool)) {
                                (
                                    format!("{m_call}.invokeObjToBool({obj_expr}, {args_expr})"),
                                    true,
                                )
                            } else {
                                (
                                    format!("{m_call}.invokeObj({obj_expr}, {args_expr})"),
                                    false,
                                )
                            };
                        let wrapped = if needs_owned_inputs {
                            format!("{}((_own) => {call})", ref_marker("withOwnedInputs"))
                        } else {
                            call
                        };
                        return (wrapped, fused, false);
                    }
                    _ => {}
                }
            }
            [p0, p1]
                if matches!(p0.typ.underlying_type(), TypeMeta::String)
                    && matches!(p1.typ.underlying_type(), TypeMeta::String) =>
            {
                let p0_name = to_camel_case(&p0.name);
                let p1_name = to_camel_case(&p1.name);
                return (
                    format!("{m_call}.invoke2Hstring({obj_expr}, {p0_name}, {p1_name})"),
                    false,
                    false,
                );
            }
            _ => {}
        }
    }
    let raw_invoke = format!("{m_call}.invoke({obj_expr}, [{args_expr}])");
    let invoke_expr = if needs_owned_inputs {
        format!("{}((_own) => {raw_invoke})", ref_marker("withOwnedInputs"))
    } else {
        raw_invoke
    };
    (invoke_expr, false, false)
}

fn setter_line(
    context: &JavaScriptProjectionContext,
    iface_var: &str,
    vtable_index: usize,
    obj_expr: &str,
    typ: Option<&TypeMeta>,
    delegate_names: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
) -> String {
    let m_call = interface_method_call(iface_var, vtable_index);
    if let Some(name) =
        typ.and_then(|typ| supported_delegate_name(context, typ, delegate_names, delegate_sigs))
    {
        let create = ref_marker(&context.delegate_helper_name(&name, "delegate-create", "Create"));
        return format!(
            "{{ const delegate = value == null ? DynWinRtValue.nullValue() : {create}(value); try {{ {m_call}.setObj({obj_expr}, delegate); }} finally {{ delegate.release(); }} }}"
        );
    }
    if typ.is_some_and(type_needs_owned_inputs) {
        let with_owned = ref_marker("withOwnedInputs");
        let owned_typ = typ.expect("owned input typ");
        let wrapped = wrap_owned_arg(context, "value", owned_typ, "_own");
        if is_com_object_type(owned_typ) {
            return format!(
                "{with_owned}((_own) => {{ {m_call}.setObj({obj_expr}, {wrapped}); }});"
            );
        }
        return format!("{with_owned}((_own) => {{ {m_call}.invoke({obj_expr}, [{wrapped}]); }});");
    }
    let fast_value = typ
        .map(|typ| normalize_unsigned_flags(context, "value", typ))
        .unwrap_or_else(|| "value".into());
    if let Some(method) = match typ.map(TypeMeta::underlying_type) {
        Some(TypeMeta::String) => Some("setHstring"),
        Some(TypeMeta::Bool) => Some("setBool"),
        Some(TypeMeta::I32) => Some("setI32"),
        Some(TypeMeta::U32) => Some("setU32"),
        Some(TypeMeta::I64) => Some("setI64"),
        Some(TypeMeta::U64) => Some("setU64"),
        Some(TypeMeta::F32) => Some("setF32"),
        Some(TypeMeta::F64) => Some("setF64"),
        _ => None,
    } {
        return format!("{m_call}.{method}({obj_expr}, {fast_value});");
    }
    let wrapped = typ
        .map(|typ| wrap_arg(context, "value", typ))
        .unwrap_or_else(|| "value".into());
    if typ.is_some_and(is_com_object_type) {
        return format!("{m_call}.setObj({obj_expr}, {wrapped});");
    }
    format!("{m_call}.invoke({obj_expr}, [{wrapped}]);")
}

fn output_ts_type(
    context: &JavaScriptProjectionContext,
    typ: &TypeMeta,
    site: OutputSite,
    known_types: &HashSet<String>,
    delegate_names: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
) -> String {
    match typ {
        TypeMeta::Array(inner)
            if is_projected_delegate_type(context, Some(inner), delegate_names) =>
        {
            projected_ts_return_type_at_site(
                context,
                Some(typ),
                false,
                site,
                known_types,
                delegate_names,
                delegate_sigs,
            )
        }
        TypeMeta::Array(inner) => ts_array_element_type(context, inner, known_types),
        _ => projected_ts_return_type_at_site(
            context,
            Some(typ),
            false,
            site,
            known_types,
            delegate_names,
            delegate_sigs,
        ),
    }
}

fn convert_output(
    context: &JavaScriptProjectionContext,
    expr: &str,
    typ: &TypeMeta,
    known_types: &HashSet<String>,
    delegate_names: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
    deferred: &HashSet<String>,
) -> String {
    match typ {
        TypeMeta::Array(inner)
            if is_projected_delegate_type(context, Some(inner), delegate_names) =>
        {
            convert_projected_return(
                context,
                expr,
                Some(typ),
                known_types,
                delegate_names,
                delegate_sigs,
            )
        }
        TypeMeta::Array(inner) => convert_array_return(
            context,
            &format!("{}.asArray()", expr),
            inner,
            known_types,
            deferred,
        ),
        _ if is_projected_delegate_type(context, Some(typ), delegate_names) => {
            convert_projected_return(
                context,
                expr,
                Some(typ),
                known_types,
                delegate_names,
                delegate_sigs,
            )
        }
        _ => convert_return(context, expr, Some(typ), false, known_types, deferred),
    }
}

fn project_multi_output(
    context: &JavaScriptProjectionContext,
    method: &MethodMeta,
    invoke_expr: &str,
    known_types: &HashSet<String>,
    delegate_names: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
) -> (String, String) {
    let outputs = projected_method_outputs(method);
    let return_type = match outputs.as_slice() {
        [(idx, typ)] => output_ts_type(
            context,
            typ,
            OutputSite::for_method_output(method, OutputPosition::OutParam, *idx),
            known_types,
            delegate_names,
            delegate_sigs,
        ),
        _ => format!(
            "[{}]",
            outputs
                .iter()
                .map(|(idx, typ)| output_ts_type(
                    context,
                    typ,
                    OutputSite::for_method_output(method, OutputPosition::OutParam, *idx),
                    known_types,
                    delegate_names,
                    delegate_sigs,
                ))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };

    let converted = outputs
        .iter()
        .map(|(index, typ)| {
            if fill_array_uses_retval_count(method)
                && fill_array_output_index(method) == Some(*index)
            {
                let count_index = method_abi_output_count(method) - 1;
                if let TypeMeta::Array(inner) = typ
                    && let Some(name) =
                        supported_delegate_name(context, inner, delegate_names, delegate_sigs)
                {
                    let from_value = ref_marker(&context.delegate_helper_name(
                        &name,
                        "delegate-wrap",
                        "FromValue",
                    ));
                    return format!(
                        "{}(_r[{index}], {from_value}, _r[{count_index}].toNumber())",
                        ref_marker("projectOwnedDelegateArray"),
                    );
                }
                let converted = convert_output(
                    context,
                    &format!("_r[{}]", index),
                    typ,
                    known_types,
                    delegate_names,
                    delegate_sigs,
                    &NO_DEFERRED,
                );
                format!("{}.slice(0, _r[{}].toNumber())", converted, count_index)
            } else {
                convert_output(
                    context,
                    &format!("_r[{}]", index),
                    typ,
                    known_types,
                    delegate_names,
                    delegate_sigs,
                    &NO_DEFERRED,
                )
            }
        })
        .collect::<Vec<_>>();
    let result = if converted.len() == 1 {
        converted[0].clone()
    } else {
        format!("[{}]", converted.join(", "))
    };
    (
        return_type,
        format!(
            "(() => {{ const _r = {}; return {}; }})()",
            invoke_expr, result
        ),
    )
}

// ======================================================================
// Method projection helpers
// ======================================================================

pub(super) fn project_factory_method(
    context: &JavaScriptProjectionContext,
    class: &ClassMeta,
    iface: &InterfaceMeta,
    method: &MethodMeta,
    known_types: &HashSet<String>,
    delegate_names: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
) -> ProjectedMember {
    let in_params = get_in_params(method);
    let params = project_params(
        context,
        &in_params,
        known_types,
        delegate_names,
        delegate_sigs,
    );
    let mut argument_kinds = in_params
        .iter()
        .map(|param| js_argument_kind(context, &param.typ, known_types, delegate_names))
        .collect::<Vec<_>>();
    let needs_owned_inputs = params_need_owned_inputs(&in_params);
    let args_expr = if needs_owned_inputs {
        build_args_expr_owned(context, &in_params, "_own")
    } else {
        build_args_expr(context, &in_params)
    };
    let out_count = method
        .params
        .iter()
        .filter(|p| p.direction == ParamDirection::Out)
        .count()
        + usize::from(method.return_type.is_some());

    let is_async = method.return_type.as_ref().is_some_and(|rt| rt.is_async());
    let iface_var = format!("_{}", iface.name);
    let accessor = format!("{}.f_{}", class.name, iface.name);
    let target = InvokeTarget::StaticFactory(&accessor);
    let factory_call = target.obj_expr();

    let mut invoke_expr = if out_count > 1 {
        let m_call = interface_method_call(&iface_var, method.vtable_index);
        let raw_invoke = format!(
            "{m_call}.invokeAll({factory_call}, [{args}])[{result_index}]",
            args = args_expr,
            result_index = out_count - 1,
        );
        if needs_owned_inputs {
            format!("{}((_own) => {raw_invoke})", ref_marker("withOwnedInputs"))
        } else {
            raw_invoke
        }
    } else {
        build_single_output_invoke(
            context,
            &iface_var,
            method,
            factory_call,
            None,
            &in_params,
            &args_expr,
            needs_owned_inputs,
            false,
        )
        .0
    };
    invoke_expr = target.scoped(rewrite_delegate_args_in_expr(&invoke_expr, &params));

    let return_type;
    let async_kind;
    let sync_return_expr;
    let async_convert_v;

    let activation_site = OutputSite::for_method(method, OutputPosition::Activation);
    let class_meta_type = TypeMeta::RuntimeClass {
        namespace: class.namespace.clone(),
        name: class.name.clone(),
        default_interface: None,
    };
    let nullable_activation = output_admits_null(&class_meta_type, activation_site, false);
    let projected_class_return = apply_nullability(class.name.clone(), nullable_activation);
    let effective_return = if is_async {
        async_inner_type(method.return_type.as_ref())
    } else {
        method.return_type.as_ref()
    };
    let is_exact_sealed = class.is_sealed
        && class.default_interface.as_ref().is_some_and(|di| {
            !di.iid.is_empty()
                && matches!(
                    effective_return,
                    Some(TypeMeta::RuntimeClass {
                        namespace,
                        name,
                        default_interface: Some(ret_di),
                    }) if namespace == &class.namespace
                        && name == &class.name
                        && matches!(
                            ret_di.as_ref(),
                            TypeMeta::Interface { iid, .. } if iid.eq_ignore_ascii_case(&di.iid)
                        )
                )
        });
    let from_native = if is_exact_sealed {
        "_fromNativeExact"
    } else {
        "_fromNative"
    };

    if is_async {
        return_type = format!("Promise<{}>", projected_class_return);
        async_kind = AsyncKind::Operation(projected_class_return);
        sync_return_expr = None;
        async_convert_v = Some(if nullable_activation {
            format!("(_v.isNull() ? null : {}.{}(_v))", class.name, from_native)
        } else {
            format!("{}.{}(_v)", class.name, from_native)
        });
    } else {
        return_type = projected_class_return;
        async_kind = AsyncKind::None;
        sync_return_expr = Some(if nullable_activation {
            format!(
                "((v) => v.isNull() ? null : {}.{}(v))({})",
                class.name, from_native, invoke_expr
            )
        } else {
            format!("{}.{}({})", class.name, from_native, invoke_expr)
        });
        async_convert_v = None;
    }

    let mut ts_params = params;
    if is_async {
        ts_params.push(ProjectedParam {
            name: "signal".into(),
            ts_type: "AbortSignal".into(),
            optional: true,
            delegate_wrap: None,
        });
        argument_kinds.push(None);
    }

    let mut doc = build_method_doc(method, &in_params);
    if is_async {
        if let Some(ref mut d) = doc {
            d.params.push((
                "signal".into(),
                "Abort signal to cancel the underlying WinRT async operation.".into(),
            ));
        }
    }
    let delegate_wraps = collect_delegate_wraps(&ts_params);

    let js_name = to_camel_case(&method.name);
    let raw_js_name = to_camel_case(&method.raw_name);
    let overload_of = if js_name != raw_js_name {
        Some(raw_js_name)
    } else {
        None
    };

    ProjectedMember::Method(ProjectedMethod {
        name: js_name,
        doc,
        params: ts_params,
        argument_kinds,
        return_type,
        async_kind,
        is_static: true,
        invoke_expr,
        sync_return_expr,
        async_convert_v,
        progress_convert: None,
        is_void: false,
        array_return_expr: None,
        delegate_wraps,
        js_only: false,
        overload_of,
        target_cast_iid: None,
    })
}

pub(super) fn project_static_method(
    context: &JavaScriptProjectionContext,
    class: &ClassMeta,
    iface: &InterfaceMeta,
    method: &MethodMeta,
    known_types: &HashSet<String>,
    delegate_names: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
) -> Option<ProjectedMember> {
    let in_params = get_in_params(method);
    let return_type_meta = method.return_type.as_ref();
    let is_with_progress = return_type_meta.is_some_and(|rt| {
        matches!(
            rt,
            TypeMeta::AsyncOperationWithProgress(_, _) | TypeMeta::AsyncActionWithProgress(_)
        )
    });
    let is_async = return_type_meta.is_some_and(|rt| rt.is_async()) && !is_with_progress;
    let is_multi_output = method_abi_output_count(method) > 1;
    let has_array_out = method.params.iter().any(|p| {
        (p.direction == ParamDirection::Out || p.direction == ParamDirection::OutFill)
            && matches!(p.typ, TypeMeta::Array(_))
    });
    let has_return = method_abi_output_count(method) > 0;
    let array_out_elem =
        if has_array_out && (return_type_meta.is_none() || fill_array_uses_retval_count(method)) {
            method.params.iter().find_map(|p| {
                if p.direction == ParamDirection::Out || p.direction == ParamDirection::OutFill {
                    if let TypeMeta::Array(inner) = &p.typ {
                        Some(inner.as_ref())
                    } else {
                        None
                    }
                } else {
                    None
                }
            })
        } else {
            None
        };
    let single_out = if has_return && return_type_meta.is_none() && array_out_elem.is_none() {
        projected_method_outputs(method)
            .into_iter()
            .next()
            .map(|(_, typ)| typ)
    } else {
        None
    };

    let iface_var = format!("_{}", iface.name);
    let accessor = format!("{}.s_{}", class.name, iface.name);
    let target = InvokeTarget::StaticFactory(&accessor);
    let statics_call = target.obj_expr();
    let mut doc = build_method_doc(method, &in_params);

    // Static event add
    if method.is_event_add {
        return Some(project_event_add(
            context,
            &iface_var,
            target,
            method,
            known_types,
            delegate_names,
            Some(iface),
            delegate_sigs,
            doc,
            true,
        ));
    }

    // Static event remove
    if method.is_event_remove {
        return project_event_remove(&iface_var, target, method, Some(iface), doc, true);
    }

    // Static property getter (paired with setter on same static interface if present)
    if method.is_property_getter && in_params.is_empty() {
        return Some(project_property_getter(
            context,
            &iface_var,
            target,
            method,
            known_types,
            delegate_names,
            Some(iface),
            delegate_sigs,
            doc,
            true,
        ));
    }

    // Static property setter (skipped if paired with getter above, else write-only)
    if method.is_property_setter {
        return project_property_setter(
            context,
            &iface_var,
            target,
            method,
            &in_params,
            known_types,
            delegate_names,
            Some(iface),
            delegate_sigs,
            doc,
            true,
        );
    }

    let method_site = OutputSite::for_method(method, OutputPosition::Return);
    let mut ts_return = if let Some(elem) = array_out_elem {
        if let Some(name) = supported_delegate_name(context, elem, delegate_names, delegate_sigs) {
            let callable = context.delegate_helper_name(&name, "delegate-callable", "Callable");
            format!("Array<{callable} | null>")
        } else if is_projected_delegate_type(context, Some(elem), delegate_names) {
            "Array<DynWinRtValue | null>".into()
        } else {
            ts_array_element_type(context, elem, known_types)
        }
    } else if let Some(output) = single_out {
        output_ts_type(
            context,
            output,
            OutputSite::for_method_output(method, OutputPosition::OutParam, 0),
            known_types,
            delegate_names,
            delegate_sigs,
        )
    } else {
        projected_ts_return_type_at_site(
            context,
            return_type_meta,
            is_async,
            method_site,
            known_types,
            delegate_names,
            delegate_sigs,
        )
    };
    let params = project_params(
        context,
        &in_params,
        known_types,
        delegate_names,
        delegate_sigs,
    );
    let mut argument_kinds = in_params
        .iter()
        .map(|param| js_argument_kind(context, &param.typ, known_types, delegate_names))
        .collect::<Vec<_>>();
    let needs_owned_inputs = params_need_owned_inputs(&in_params);
    let args_expr = if needs_owned_inputs {
        build_args_expr_owned(context, &in_params, "_own")
    } else {
        build_args_expr(context, &in_params)
    };
    let allow_fused_direct = !is_with_progress
        && !is_async
        && !is_multi_output
        && array_out_elem.is_none()
        && single_out.is_none();
    let (mut invoke_expr, fused_direct) = if is_multi_output {
        let m_call = interface_method_call(&iface_var, method.vtable_index);
        let raw_invoke = format!("{m_call}.invokeAll({statics_call}, [{args_expr}])");
        let expr = if needs_owned_inputs {
            format!("{}((_own) => {raw_invoke})", ref_marker("withOwnedInputs"))
        } else {
            raw_invoke
        };
        (expr, false)
    } else {
        let (expr, fused, _) = build_single_output_invoke(
            context,
            &iface_var,
            method,
            statics_call,
            None,
            &in_params,
            &args_expr,
            needs_owned_inputs,
            allow_fused_direct,
        );
        (expr, fused)
    };
    invoke_expr = target.scoped(rewrite_delegate_args_in_expr(&invoke_expr, &params));

    let async_kind;
    let sync_return_expr;
    let async_convert_v;
    let array_return_expr;
    let mut progress_convert = None;

    if is_with_progress {
        let inner_type = match return_type_meta {
            Some(TypeMeta::AsyncOperationWithProgress(inner, _)) => Some(inner.as_ref()),
            _ => None,
        };
        let progress_type = match return_type_meta {
            Some(TypeMeta::AsyncOperationWithProgress(_, p)) => Some(p.as_ref()),
            Some(TypeMeta::AsyncActionWithProgress(p)) => Some(p.as_ref()),
            _ => None,
        };
        let progress_ts = progress_type
            .map(|p| {
                projected_ts_return_type_at_site(
                    context,
                    Some(p),
                    false,
                    method_site.nested(OutputPosition::AsyncProgress),
                    known_types,
                    delegate_names,
                    delegate_sigs,
                )
            })
            .unwrap_or_else(|| "unknown".to_string());
        // Build conversion expression for progress value
        let p_convert = convert_projected_return(
            context,
            "_p",
            progress_type,
            known_types,
            delegate_names,
            delegate_sigs,
        );
        if p_convert != "_p" {
            progress_convert = Some(p_convert);
        }
        let is_action = matches!(return_type_meta, Some(TypeMeta::AsyncActionWithProgress(_)));
        let inner_convert = convert_projected_return(
            context,
            "_v",
            inner_type,
            known_types,
            delegate_names,
            delegate_sigs,
        );
        if is_action {
            async_kind = AsyncKind::ActionWithProgress(progress_ts);
        } else {
            let inner_ts = projected_ts_return_type_at_site(
                context,
                inner_type,
                false,
                method_site.nested(OutputPosition::AsyncResult),
                known_types,
                delegate_names,
                delegate_sigs,
            );
            async_kind = AsyncKind::OperationWithProgress(inner_ts, progress_ts);
        }
        sync_return_expr = None;
        async_convert_v = Some(inner_convert);
        array_return_expr = None;
    } else if is_async {
        let inner_type = async_inner_type(return_type_meta);
        let is_action = matches!(return_type_meta, Some(TypeMeta::AsyncAction));
        if is_action {
            async_kind = AsyncKind::Action;
            async_convert_v = None;
        } else {
            let convert_v = convert_projected_return(
                context,
                "_v",
                inner_type,
                known_types,
                delegate_names,
                delegate_sigs,
            );
            let inner_ts = projected_ts_return_type_at_site(
                context,
                inner_type,
                false,
                method_site.nested(OutputPosition::AsyncResult),
                known_types,
                delegate_names,
                delegate_sigs,
            );
            async_kind = AsyncKind::Operation(inner_ts);
            async_convert_v = Some(convert_v);
        }
        sync_return_expr = None;
        array_return_expr = None;
    } else if is_multi_output {
        async_kind = AsyncKind::None;
        let (multi_return, multi_expr) = project_multi_output(
            context,
            method,
            &invoke_expr,
            known_types,
            delegate_names,
            delegate_sigs,
        );
        ts_return = multi_return;
        sync_return_expr = Some(multi_expr);
        async_convert_v = None;
        array_return_expr = None;
    } else if let Some(elem) = array_out_elem {
        async_kind = AsyncKind::None;
        let arr_expr = if fill_array_uses_retval_count(method) {
            format!(
                "_r[{}].asArray()",
                fill_array_output_index(method).expect("FillArray output index")
            )
        } else {
            format!("{}.asArray()", invoke_expr)
        };
        sync_return_expr = None;
        async_convert_v = None;
        array_return_expr = if let Some(name) =
            supported_delegate_name(context, elem, delegate_names, delegate_sigs)
        {
            let from_value =
                ref_marker(&context.delegate_helper_name(&name, "delegate-wrap", "FromValue"));
            if fill_array_uses_retval_count(method) {
                let fill_index = fill_array_output_index(method).expect("FillArray output index");
                Some(format!(
                    "(() => {{ const _r = {}; return {}(_r[{}], {}, _r[{}].toNumber()); }})()",
                    invoke_expr,
                    ref_marker("projectOwnedDelegateArray"),
                    fill_index,
                    from_value,
                    method_abi_output_count(method) - 1
                ))
            } else {
                Some(format!(
                    "{}({}, {})",
                    ref_marker("projectOwnedDelegateArray"),
                    invoke_expr,
                    from_value
                ))
            }
        } else {
            let converted = if is_projected_delegate_type(context, Some(elem), delegate_names) {
                format!("{}.toValues().map(v => v.isNull() ? null : v)", arr_expr)
            } else {
                convert_array_return(context, &arr_expr, elem, known_types, &NO_DEFERRED)
            };
            if fill_array_uses_retval_count(method) {
                Some(format!(
                    "(() => {{ const _r = {}; return {}.slice(0, _r[{}].toNumber()); }})()",
                    invoke_expr,
                    converted,
                    method_abi_output_count(method) - 1
                ))
            } else {
                Some(converted)
            }
        };
    } else if let Some(output) = single_out {
        async_kind = AsyncKind::None;
        sync_return_expr = Some(convert_output(
            context,
            &invoke_expr,
            output,
            known_types,
            delegate_names,
            delegate_sigs,
            &NO_DEFERRED,
        ));
        async_convert_v = None;
        array_return_expr = None;
    } else {
        async_kind = AsyncKind::None;
        sync_return_expr = if return_type_meta.is_some() {
            Some(if fused_direct {
                invoke_expr.clone()
            } else {
                convert_projected_return(
                    context,
                    &invoke_expr,
                    return_type_meta,
                    known_types,
                    delegate_names,
                    delegate_sigs,
                )
            })
        } else {
            None
        };
        async_convert_v = None;
        array_return_expr = None;
    }

    let mut ts_params = params;
    if is_async || is_with_progress {
        ts_params.push(ProjectedParam {
            name: "signal".into(),
            ts_type: "AbortSignal".into(),
            optional: true,
            delegate_wrap: None,
        });
        argument_kinds.push(None);
    }

    if is_async || is_with_progress {
        if let Some(ref mut d) = doc {
            d.params.push((
                "signal".into(),
                "Abort signal to cancel the underlying WinRT async operation.".into(),
            ));
        }
    }
    let delegate_wraps = collect_delegate_wraps(&ts_params);

    let js_name = to_camel_case(&method.name);
    let raw_js_name = to_camel_case(&method.raw_name);
    let overload_of = if js_name != raw_js_name {
        Some(raw_js_name)
    } else {
        None
    };

    Some(ProjectedMember::Method(ProjectedMethod {
        name: js_name,
        doc,
        params: ts_params,
        argument_kinds,
        return_type: ts_return,
        async_kind,
        is_static: true,
        invoke_expr,
        sync_return_expr,
        async_convert_v,
        progress_convert,
        is_void: !has_return && !is_async,
        array_return_expr,
        delegate_wraps,
        js_only: false,
        overload_of,
        target_cast_iid: None,
    }))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn project_instance_method(
    context: &JavaScriptProjectionContext,
    iface_var: &str,
    target: InvokeTarget<'_>,
    method: &MethodMeta,
    known_types: &HashSet<String>,
    delegate_type_names: &HashSet<String>,
    iface: Option<&InterfaceMeta>,
    delegate_sigs: &HashMap<String, String>,
) -> Option<ProjectedMember> {
    let obj_expr = target.obj_expr();
    let in_params = get_in_params(method);
    let return_type_meta = method.return_type.as_ref();
    let is_with_progress = return_type_meta.is_some_and(|rt| {
        matches!(
            rt,
            TypeMeta::AsyncOperationWithProgress(_, _) | TypeMeta::AsyncActionWithProgress(_)
        )
    });
    let is_async = return_type_meta.is_some_and(|rt| rt.is_async()) && !is_with_progress;
    let is_multi_output = method_abi_output_count(method) > 1;
    let has_array_out = method.params.iter().any(|p| {
        (p.direction == ParamDirection::Out || p.direction == ParamDirection::OutFill)
            && matches!(p.typ, TypeMeta::Array(_))
    });
    let has_return = method_abi_output_count(method) > 0;

    let mut doc = build_method_doc(method, &in_params);

    // Event add
    if method.is_event_add {
        return Some(project_event_add(
            context,
            iface_var,
            target,
            method,
            known_types,
            delegate_type_names,
            iface,
            delegate_sigs,
            doc,
            false,
        ));
    }

    // Event remove
    if method.is_event_remove {
        return project_event_remove(iface_var, target, method, iface, doc, false);
    }

    // Property getter
    if method.is_property_getter && in_params.is_empty() {
        return Some(project_property_getter(
            context,
            iface_var,
            target,
            method,
            known_types,
            delegate_type_names,
            iface,
            delegate_sigs,
            doc,
            false,
        ));
    }

    // Property setter (standalone — if paired with getter, handled above)
    if method.is_property_setter {
        return project_property_setter(
            context,
            iface_var,
            target,
            method,
            &in_params,
            known_types,
            delegate_type_names,
            iface,
            delegate_sigs,
            doc,
            false,
        );
    }

    // Normal method
    let params = project_params_for_method(
        context,
        iface,
        Some(method),
        &in_params,
        known_types,
        delegate_type_names,
        delegate_sigs,
    );
    let mut argument_kinds = in_params
        .iter()
        .enumerate()
        .map(|(idx, param)| {
            let kind = js_argument_kind(context, &param.typ, known_types, delegate_type_names);
            if is_identity_lookup_param(iface, method, idx)
                && let Some(JsArgumentKind::Buffer { wrapper, iid_expr }) = kind
            {
                wrapper
                    .map(|name| JsArgumentKind::NamedObject { name, iid_expr })
                    .or(Some(JsArgumentKind::Object))
            } else {
                kind
            }
        })
        .collect::<Vec<_>>();
    let array_out_elem =
        if has_array_out && (return_type_meta.is_none() || fill_array_uses_retval_count(method)) {
            method.params.iter().find_map(|p| {
                if p.direction == ParamDirection::Out || p.direction == ParamDirection::OutFill {
                    if let TypeMeta::Array(inner) = &p.typ {
                        Some(inner.as_ref())
                    } else {
                        None
                    }
                } else {
                    None
                }
            })
        } else {
            None
        };
    let single_out = if has_return && return_type_meta.is_none() && array_out_elem.is_none() {
        projected_method_outputs(method)
            .into_iter()
            .next()
            .map(|(_, typ)| typ)
    } else {
        None
    };

    let method_site = OutputSite::for_method(method, OutputPosition::Return);
    let mut ts_return = if let Some(elem) = array_out_elem {
        if let Some(name) =
            supported_delegate_name(context, elem, delegate_type_names, delegate_sigs)
        {
            let callable = context.delegate_helper_name(&name, "delegate-callable", "Callable");
            format!("Array<{callable} | null>")
        } else if is_projected_delegate_type(context, Some(elem), delegate_type_names) {
            "Array<DynWinRtValue | null>".into()
        } else {
            ts_array_element_type(context, elem, known_types)
        }
    } else if let Some(output) = single_out {
        output_ts_type(
            context,
            output,
            OutputSite::for_method_output(method, OutputPosition::OutParam, 0),
            known_types,
            delegate_type_names,
            delegate_sigs,
        )
    } else {
        projected_ts_return_type_at_site(
            context,
            return_type_meta,
            is_async,
            method_site,
            known_types,
            delegate_type_names,
            delegate_sigs,
        )
    };

    let needs_owned_inputs = params_need_owned_inputs_for_method(iface, method, &in_params);
    let args_expr = if needs_owned_inputs {
        build_args_expr_owned_for_method(context, iface, method, &in_params, "_own")
    } else {
        build_args_expr_for_method(context, iface, method, &in_params)
    };
    let allow_fused_direct = !is_with_progress
        && !is_async
        && !is_multi_output
        && array_out_elem.is_none()
        && single_out.is_none();
    let cast_iid = target.cast_iid();
    let (mut invoke_expr, fused_direct, consumed_cast) = if is_multi_output {
        let m_call = interface_method_call(iface_var, method.vtable_index);
        let raw_invoke = format!("{m_call}.invokeAll({obj_expr}, [{args_expr}])");
        let expr = if needs_owned_inputs {
            format!("{}((_own) => {raw_invoke})", ref_marker("withOwnedInputs"))
        } else {
            raw_invoke
        };
        (expr, false, false)
    } else {
        build_single_output_invoke(
            context,
            iface_var,
            method,
            obj_expr,
            cast_iid.as_deref(),
            &in_params,
            &args_expr,
            needs_owned_inputs,
            allow_fused_direct,
        )
    };
    invoke_expr = rewrite_delegate_args_in_expr(&invoke_expr, &params);

    let async_kind;
    let sync_return_expr;
    let async_convert_v;
    let array_return_expr;
    let mut progress_convert = None;

    if is_with_progress {
        let inner_type = match return_type_meta {
            Some(TypeMeta::AsyncOperationWithProgress(inner, _)) => Some(inner.as_ref()),
            _ => None,
        };
        let progress_type = match return_type_meta {
            Some(TypeMeta::AsyncOperationWithProgress(_, p)) => Some(p.as_ref()),
            Some(TypeMeta::AsyncActionWithProgress(p)) => Some(p.as_ref()),
            _ => None,
        };
        let progress_ts = progress_type
            .map(|p| {
                projected_ts_return_type_at_site(
                    context,
                    Some(p),
                    false,
                    method_site.nested(OutputPosition::AsyncProgress),
                    known_types,
                    delegate_type_names,
                    delegate_sigs,
                )
            })
            .unwrap_or_else(|| "unknown".to_string());
        let p_convert = convert_projected_return(
            context,
            "_p",
            progress_type,
            known_types,
            delegate_type_names,
            delegate_sigs,
        );
        if p_convert != "_p" {
            progress_convert = Some(p_convert);
        }
        let is_action = matches!(return_type_meta, Some(TypeMeta::AsyncActionWithProgress(_)));
        let inner_convert = convert_projected_return(
            context,
            "_v",
            inner_type,
            known_types,
            delegate_type_names,
            delegate_sigs,
        );
        if is_action {
            async_kind = AsyncKind::ActionWithProgress(progress_ts);
        } else {
            let inner_ts = projected_ts_return_type_at_site(
                context,
                inner_type,
                false,
                method_site.nested(OutputPosition::AsyncResult),
                known_types,
                delegate_type_names,
                delegate_sigs,
            );
            async_kind = AsyncKind::OperationWithProgress(inner_ts, progress_ts);
        }
        sync_return_expr = None;
        async_convert_v = Some(inner_convert);
        array_return_expr = None;
    } else if is_async {
        let inner_type = async_inner_type(return_type_meta);
        let is_action = matches!(return_type_meta, Some(TypeMeta::AsyncAction));
        if is_action {
            async_kind = AsyncKind::Action;
            async_convert_v = None;
        } else {
            let convert_v = convert_projected_return(
                context,
                "_v",
                inner_type,
                known_types,
                delegate_type_names,
                delegate_sigs,
            );
            let inner_ts = projected_ts_return_type_at_site(
                context,
                inner_type,
                false,
                method_site.nested(OutputPosition::AsyncResult),
                known_types,
                delegate_type_names,
                delegate_sigs,
            );
            async_kind = AsyncKind::Operation(inner_ts);
            async_convert_v = Some(convert_v);
        }
        sync_return_expr = None;
        array_return_expr = None;
    } else if is_multi_output && !fill_array_uses_retval_count(method) {
        async_kind = AsyncKind::None;
        let (multi_return, multi_expr) = project_multi_output(
            context,
            method,
            &invoke_expr,
            known_types,
            delegate_type_names,
            delegate_sigs,
        );
        ts_return = multi_return;
        sync_return_expr = Some(multi_expr);
        async_convert_v = None;
        array_return_expr = None;
    } else if let Some(elem) = array_out_elem {
        async_kind = AsyncKind::None;
        let arr_expr = if fill_array_uses_retval_count(method) {
            format!(
                "_r[{}].asArray()",
                fill_array_output_index(method).expect("FillArray output index")
            )
        } else {
            format!("{}.asArray()", invoke_expr)
        };
        sync_return_expr = None;
        async_convert_v = None;
        array_return_expr = if let Some(name) =
            supported_delegate_name(context, elem, delegate_type_names, delegate_sigs)
        {
            let from_value =
                ref_marker(&context.delegate_helper_name(&name, "delegate-wrap", "FromValue"));
            if fill_array_uses_retval_count(method) {
                let fill_index = fill_array_output_index(method).expect("FillArray output index");
                Some(format!(
                    "(() => {{ const _r = {}; return {}(_r[{}], {}, _r[{}].toNumber()); }})()",
                    invoke_expr,
                    ref_marker("projectOwnedDelegateArray"),
                    fill_index,
                    from_value,
                    method_abi_output_count(method) - 1
                ))
            } else {
                Some(format!(
                    "{}({}, {})",
                    ref_marker("projectOwnedDelegateArray"),
                    invoke_expr,
                    from_value
                ))
            }
        } else {
            let converted = if is_projected_delegate_type(context, Some(elem), delegate_type_names)
            {
                format!("{}.toValues().map(v => v.isNull() ? null : v)", arr_expr)
            } else {
                convert_array_return(context, &arr_expr, elem, known_types, &NO_DEFERRED)
            };
            if fill_array_uses_retval_count(method) {
                Some(format!(
                    "(() => {{ const _r = {}; return {}.slice(0, _r[{}].toNumber()); }})()",
                    invoke_expr,
                    converted,
                    method_abi_output_count(method) - 1
                ))
            } else {
                Some(converted)
            }
        };
    } else if let Some(output) = single_out {
        async_kind = AsyncKind::None;
        sync_return_expr = Some(convert_output(
            context,
            &invoke_expr,
            output,
            known_types,
            delegate_type_names,
            delegate_sigs,
            &NO_DEFERRED,
        ));
        async_convert_v = None;
        array_return_expr = None;
    } else {
        async_kind = AsyncKind::None;
        if has_return {
            sync_return_expr = Some(if fused_direct {
                invoke_expr.clone()
            } else {
                convert_projected_return(
                    context,
                    &invoke_expr,
                    return_type_meta,
                    known_types,
                    delegate_type_names,
                    delegate_sigs,
                )
            });
        } else {
            sync_return_expr = None;
        }
        async_convert_v = None;
        array_return_expr = None;
    }

    let is_void = !has_return && !is_async;

    let mut ts_params = params;
    if is_async || is_with_progress {
        ts_params.push(ProjectedParam {
            name: "signal".into(),
            ts_type: "AbortSignal".into(),
            optional: true,
            delegate_wrap: None,
        });
        argument_kinds.push(None);
        // Add @param signal doc
        if let Some(ref mut d) = doc {
            d.params.push((
                "signal".into(),
                "Abort signal to cancel the underlying WinRT async operation.".into(),
            ));
        }
    }

    let delegate_wraps = collect_delegate_wraps(&ts_params);

    let js_name = to_camel_case(&method.name);
    let raw_js_name = to_camel_case(&method.raw_name);
    let overload_of = if js_name != raw_js_name {
        Some(raw_js_name)
    } else {
        None
    };

    Some(ProjectedMember::Method(ProjectedMethod {
        name: js_name,
        doc,
        params: ts_params,
        argument_kinds,
        return_type: ts_return,
        async_kind,
        is_static: false,
        invoke_expr,
        sync_return_expr,
        async_convert_v,
        progress_convert,
        is_void,
        array_return_expr,
        delegate_wraps,
        js_only: false,
        overload_of,
        target_cast_iid: if consumed_cast { None } else { cast_iid },
    }))
}

#[allow(clippy::too_many_arguments)]
fn project_property_getter(
    context: &JavaScriptProjectionContext,
    iface_var: &str,
    target: InvokeTarget<'_>,
    method: &MethodMeta,
    known_types: &HashSet<String>,
    delegate_type_names: &HashSet<String>,
    iface: Option<&InterfaceMeta>,
    delegate_sigs: &HashMap<String, String>,
    doc: Option<DocInfo>,
    is_static: bool,
) -> ProjectedMember {
    let obj_expr = target.obj_expr();
    let cast_iid = target.cast_iid();
    let return_type_meta = method.return_type.as_ref();
    let prop_name = to_camel_case(method.name.strip_prefix("get_").unwrap_or(&method.name));
    let ts_return = projected_ts_return_type_at_site(
        context,
        return_type_meta,
        false,
        OutputSite::for_method(method, OutputPosition::Property),
        known_types,
        delegate_type_names,
        delegate_sigs,
    );
    let m_call = interface_method_call(iface_var, method.vtable_index);
    let invoke_expr = format!("{m_call}.invoke({obj_expr}, [])");
    let (converted, consumed_cast) = fast_getter_expression(
        context,
        iface_var,
        method.vtable_index,
        obj_expr,
        cast_iid.as_deref(),
        return_type_meta,
        known_types,
        delegate_type_names,
        delegate_sigs,
    )
    .unwrap_or_else(|| {
        (
            convert_projected_return(
                context,
                &invoke_expr,
                return_type_meta,
                known_types,
                delegate_type_names,
                delegate_sigs,
            ),
            false,
        )
    });

    let setter = find_setter_for_property(
        context,
        method,
        iface_var,
        obj_expr,
        iface.map(|i| i.methods.as_slice()),
        known_types,
        delegate_type_names,
        delegate_sigs,
        ts_return.ends_with("| null"),
    );
    let (setter_line, setter_ts_type) = match setter {
        Some((line, ts_type)) => (Some(line), ts_type),
        None => (None, None),
    };

    ProjectedMember::Property(ProjectedProperty {
        name: prop_name,
        ts_type: ts_return,
        setter_ts_type,
        readonly: setter_line.is_none(),
        is_static,
        doc,
        getter_expr: target.scoped(converted),
        setter_cast_iid: setter_line.as_ref().and_then(|_| cast_iid.clone()),
        setter_line: setter_line.map(|line| target.scoped_setter(line)),
        getter_cast_iid: if consumed_cast { None } else { cast_iid },
    })
}

#[allow(clippy::too_many_arguments)]
fn project_property_setter(
    context: &JavaScriptProjectionContext,
    iface_var: &str,
    target: InvokeTarget<'_>,
    method: &MethodMeta,
    in_params: &[&crate::meta::ParamMeta],
    known_types: &HashSet<String>,
    delegate_type_names: &HashSet<String>,
    iface: Option<&InterfaceMeta>,
    delegate_sigs: &HashMap<String, String>,
    doc: Option<DocInfo>,
    is_static: bool,
) -> Option<ProjectedMember> {
    let getter_name = format!(
        "get_{}",
        method.name.strip_prefix("put_").unwrap_or(&method.name)
    );
    let has_getter = iface.is_some_and(|iface| {
        iface
            .methods
            .iter()
            .any(|m| m.name == getter_name && m.is_property_getter)
    });
    if has_getter {
        return None;
    }

    let obj_expr = target.obj_expr();
    let prop_name = to_camel_case(method.name.strip_prefix("put_").unwrap_or(&method.name));
    let param_type = if let Some(name) = in_params
        .first()
        .and_then(|p| supported_delegate_name(context, &p.typ, delegate_type_names, delegate_sigs))
    {
        let callable = context.delegate_helper_name(&name, "delegate-callable", "Callable");
        format!("{name} | Omit<{callable}, never> | DynWinRtDelegate | DynWinRtValue | null")
    } else if in_params
        .first()
        .is_some_and(|p| is_projected_delegate_type(context, Some(&p.typ), delegate_type_names))
    {
        "DynWinRtValue | null".to_string()
    } else {
        in_params
            .first()
            .map(|p| {
                if property_setter_widens_input(&p.typ) || matches!(p.typ, TypeMeta::Array(_)) {
                    projected_param_type_dts(
                        context,
                        &p.typ,
                        known_types,
                        delegate_type_names,
                        delegate_sigs,
                    )
                } else {
                    ts_param_type_safe(context, &p.typ, known_types)
                }
            })
            .unwrap_or_else(|| "any".to_string())
    };
    let line = setter_line(
        context,
        iface_var,
        method.vtable_index,
        obj_expr,
        in_params.first().map(|param| &param.typ),
        delegate_type_names,
        delegate_sigs,
    );

    Some(ProjectedMember::Property(ProjectedProperty {
        name: prop_name,
        ts_type: param_type.clone(),
        setter_ts_type: Some(param_type),
        readonly: false,
        is_static,
        doc,
        getter_expr: String::new(),
        setter_line: Some(target.scoped_setter(line)),
        getter_cast_iid: None,
        setter_cast_iid: target.cast_iid(),
    }))
}

fn project_event_remove(
    iface_var: &str,
    target: InvokeTarget<'_>,
    method: &MethodMeta,
    iface: Option<&InterfaceMeta>,
    doc: Option<DocInfo>,
    is_static: bool,
) -> Option<ProjectedMember> {
    let suffix = method.name.strip_prefix("remove_").unwrap_or(&method.name);
    let add_name = format!("add_{suffix}");
    let has_add = iface.is_some_and(|iface| {
        iface
            .methods
            .iter()
            .any(|m| m.name == add_name && m.is_event_add)
    });
    if has_add {
        // Already paired with `add_{suffix}` which emits `on*`, `once*`, and `off*`.
        return None;
    }

    let event_name = to_camel_case(suffix);
    Some(ProjectedMember::Event(ProjectedEvent {
        subscribe_name: String::new(),
        unsubscribe_name: format!("off{}", capitalize(&event_name)),
        callback_type: String::new(),
        callable_type: None,
        is_static,
        doc,
        delegate_create: None,
        legacy_callback: None,
        add_iface_var: String::new(),
        add_vtable_index: 0,
        add_obj_expr: String::new(),
        remove_vtable_index: Some(method.vtable_index),
        remove_iface_var: iface_var.into(),
        remove_obj_expr: target.event_target().into(),
        cast_iid: target.cast_iid(),
    }))
}

#[allow(clippy::too_many_arguments)]
fn project_event_add(
    context: &JavaScriptProjectionContext,
    iface_var: &str,
    target: InvokeTarget<'_>,
    method: &MethodMeta,
    known_types: &HashSet<String>,
    delegate_type_names: &HashSet<String>,
    iface: Option<&InterfaceMeta>,
    delegate_sigs: &HashMap<String, String>,
    doc: Option<DocInfo>,
    is_static: bool,
) -> ProjectedMember {
    let obj_expr = target.event_target();
    let in_params = get_in_params(method);
    let event_name = to_camel_case(method.name.strip_prefix("add_").unwrap_or(&method.name));
    let cap = capitalize(&event_name);
    let delegate_first_param = in_params.first().map(|p| &p.typ);
    let delegate_name = delegate_first_param
        .and_then(|t| supported_delegate_name(context, t, delegate_type_names, delegate_sigs));
    let suffix = method.name.strip_prefix("add_").unwrap_or(&method.name);
    let remove_idx = iface.and_then(|iface| {
        let target = format!("remove_{}", suffix);
        iface
            .methods
            .iter()
            .find(|m| m.name == target)
            .map(|m| m.vtable_index)
    });

    let (callback_ts, sender_wrap, args_wrap) = match delegate_first_param {
        Some(TypeMeta::Parameterized { name, args, .. })
            if name.split('`').next() == Some("TypedEventHandler") && args.len() == 2 =>
        {
            let s_ts = ts_return_type_safe(context, Some(&args[0]), false, known_types);
            let a_ts = ts_return_type_safe(context, Some(&args[1]), false, known_types);
            // Map DynWinRtValue → unknown for event callback params (more TS-idiomatic)
            let s_ts_pub = if s_ts == "DynWinRtValue" {
                "unknown".to_string()
            } else {
                s_ts
            };
            let a_ts_pub = if a_ts == "DynWinRtValue" {
                "unknown".to_string()
            } else {
                a_ts
            };
            let s_wrap = convert_return(
                context,
                "__a0__",
                Some(&args[0]),
                false,
                known_types,
                &NO_DEFERRED,
            );
            let a_wrap = convert_return(
                context,
                "__a1__",
                Some(&args[1]),
                false,
                known_types,
                &NO_DEFERRED,
            );
            (
                format!("(sender: {}, args: {}) => void", s_ts_pub, a_ts_pub),
                Some(s_wrap),
                Some(a_wrap),
            )
        }
        Some(TypeMeta::Parameterized { name, args, .. })
            if name.split('`').next() == Some("EventHandler") && args.len() == 1 =>
        {
            let a_ts = ts_return_type_safe(context, Some(&args[0]), false, known_types);
            let a_ts_pub = if a_ts == "DynWinRtValue" {
                "unknown".to_string()
            } else {
                a_ts
            };
            let a_wrap = convert_return(
                context,
                "__a1__",
                Some(&args[0]),
                false,
                known_types,
                &NO_DEFERRED,
            );
            (
                format!("(sender: unknown, args: {}) => void", a_ts_pub),
                None,
                Some(a_wrap),
            )
        }
        _ => ("(...args: unknown[]) => void".to_string(), None, None),
    };

    let needs_wrap = sender_wrap.as_deref().is_some_and(|s| s != "__a0__")
        || args_wrap.as_deref().is_some_and(|s| s != "__a1__");

    let delegate_create = delegate_name
        .as_ref()
        .map(|name| ref_marker(&context.delegate_helper_name(name, "delegate-create", "Create")));
    let callable_type = delegate_name
        .as_ref()
        .map(|name| context.delegate_helper_name(name, "delegate-callable", "Callable"));
    // Existing on*/once* subscriptions projected only EventHandler and
    // TypedEventHandler inputs. In particular MapChanged delivered raw handles.
    let legacy_callback = delegate_name.as_ref().and_then(|name| {
        use crate::codegen::winrt::shared::implementation::{DelegateRuntime, delegate_runtime};
        let typ = delegate_first_param?;
        let invoke = &iface?
            .implementation_metadata
            .delegates
            .iter()
            .find(|d| d.typ == *typ)?
            .invoke;
        let runtime = delegate_runtime(invoke);
        (runtime != DelegateRuntime::Current).then(|| LegacyEventCallback {
            delegate_name: name.clone(),
            callback: if needs_wrap {
                format!(
                    "(__a0__, __a1__) => callback({}, {})",
                    sender_wrap.as_deref().unwrap_or("__a0__"),
                    args_wrap.as_deref().unwrap_or("__a1__")
                )
            } else {
                "callback".into()
            },
            runtime_guard: super::super::implementation::delegate_runtime_guard(
                runtime,
                &format!("'{name}'"),
            ),
        })
    });
    let callback_type = if legacy_callback.is_some() {
        callback_ts
    } else if let Some(dname) = delegate_name {
        let can_inline_sig = delegate_sigs.get(&dname).is_some_and(|sig| {
            is_supported_delegate_sig(sig)
                && !sig.contains("ImplementationDelegate")
                && iface
                    .and_then(|parent| {
                        let typ = delegate_first_param?;
                        parent
                            .implementation_metadata
                            .delegates
                            .iter()
                            .find(|d| d.typ == *typ)
                    })
                    .is_none_or(|d| {
                        d.invoke.params.iter().all(|p| {
                            !matches!(p.typ, TypeMeta::Struct { .. })
                                && !matches!(&p.typ, TypeMeta::Array(inner) if matches!(inner.as_ref(), TypeMeta::Struct { .. }))
                        }) && !matches!(d.invoke.return_type, Some(TypeMeta::Struct { .. }))
                    })
        });
        if can_inline_sig {
            delegate_sigs[&dname].clone()
        } else {
            dname
        }
    } else {
        callback_ts
    };
    ProjectedMember::Event(ProjectedEvent {
        subscribe_name: format!("on{}", cap),
        unsubscribe_name: format!("off{}", cap),
        callback_type,
        callable_type,
        is_static,
        doc,
        delegate_create,
        legacy_callback,
        add_iface_var: iface_var.into(),
        add_vtable_index: method.vtable_index,
        add_obj_expr: obj_expr.into(),
        remove_vtable_index: remove_idx,
        remove_iface_var: iface_var.into(),
        remove_obj_expr: obj_expr.into(),
        cast_iid: target.cast_iid(),
    })
}

fn property_setter_widens_input(typ: &TypeMeta) -> bool {
    matches!(typ, TypeMeta::Object)
        || ireference_inner_type(typ).is_some()
        || CollectionInput::from_type(typ).is_some()
        || type_contains_ibuffer_input(typ)
        || matches!(
            typ,
            TypeMeta::Array(inner)
                if matches!(inner.as_ref(), TypeMeta::Object)
                    || crate::codegen::winrt::javascript::method::scalar_typed_array_name(inner)
                        .is_some()
                    || ireference_inner_type(inner).is_some()
                    || CollectionInput::from_type(inner).is_some()
                    || type_contains_ibuffer_input(inner)
        )
}

#[allow(clippy::too_many_arguments)]
fn find_setter_for_property(
    context: &JavaScriptProjectionContext,
    getter: &MethodMeta,
    iface_var: &str,
    obj_expr: &str,
    iface_methods: Option<&[MethodMeta]>,
    known_types: &HashSet<String>,
    delegate_names: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
    getter_nullable: bool,
) -> Option<(String, Option<String>)> {
    let prop_suffix = getter.name.strip_prefix("get_")?;
    let setter_name = format!("put_{}", prop_suffix);
    let methods = iface_methods?;
    let setter = methods
        .iter()
        .find(|m| m.name == setter_name && m.is_property_setter)?;
    let setter_in_params = get_in_params(setter);
    let setter_ts_type = setter_in_params.first().and_then(|param| {
        if let Some(name) =
            supported_delegate_name(context, &param.typ, delegate_names, delegate_sigs)
        {
            let callable = context.delegate_helper_name(&name, "delegate-callable", "Callable");
            return Some(format!(
                "{name} | Omit<{callable}, never> | DynWinRtDelegate | DynWinRtValue | null"
            ));
        }
        if is_projected_delegate_type(context, Some(&param.typ), delegate_names) {
            return Some("DynWinRtValue | null".into());
        }
        let is_iref = ireference_inner_type(&param.typ).is_some();
        let is_collection = CollectionInput::from_type(&param.typ).is_some();
        let is_ibuffer = type_contains_ibuffer_input(&param.typ);
        let is_array = matches!(param.typ, TypeMeta::Array(_));
        property_setter_widens_input(&param.typ).then(|| {
            let base = projected_param_type_dts(
                context,
                &param.typ,
                known_types,
                delegate_names,
                delegate_sigs,
            );
            if is_ibuffer && !is_iref && !is_collection && !is_array {
                apply_nullability(base, getter_nullable)
            } else {
                base
            }
        })
    });
    Some((
        setter_line(
            context,
            iface_var,
            setter.vtable_index,
            obj_expr,
            setter_in_params.first().map(|param| &param.typ),
            delegate_names,
            delegate_sigs,
        ),
        setter_ts_type,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::ParamMeta;
    use std::sync::LazyLock;

    fn context() -> &'static JavaScriptProjectionContext {
        static CONTEXT: LazyLock<JavaScriptProjectionContext> = LazyLock::new(|| {
            crate::codegen::winrt::javascript::create_javascript_projection_context([])
                .expect("empty test projection context")
        });
        &CONTEXT
    }

    fn project_instance_method(
        iface_var: &str,
        obj_expr: &str,
        method: &MethodMeta,
        known_types: &HashSet<String>,
        delegate_type_names: &HashSet<String>,
        iface: Option<&InterfaceMeta>,
        delegate_sigs: &HashMap<String, String>,
    ) -> Option<ProjectedMember> {
        super::project_instance_method(
            context(),
            iface_var,
            InvokeTarget::Borrowed(obj_expr),
            method,
            known_types,
            delegate_type_names,
            iface,
            delegate_sigs,
        )
    }

    fn project_static_method(
        class: &ClassMeta,
        iface: &InterfaceMeta,
        method: &MethodMeta,
        known_types: &HashSet<String>,
        delegate_names: &HashSet<String>,
        delegate_sigs: &HashMap<String, String>,
    ) -> Option<ProjectedMember> {
        super::project_static_method(
            context(),
            class,
            iface,
            method,
            known_types,
            delegate_names,
            delegate_sigs,
        )
    }

    fn fill_array_with_boolean_result() -> MethodMeta {
        MethodMeta {
            name: "TryGetValues".into(),
            raw_name: "TryGetValues".into(),
            vtable_index: 6,
            params: vec![ParamMeta {
                name: "values".into(),
                typ: TypeMeta::Array(Box::new(TypeMeta::F32)),
                direction: ParamDirection::OutFill,
            }],
            return_type: Some(TypeMeta::Bool),
            ..Default::default()
        }
    }

    #[test]
    fn projects_non_counted_multi_outputs_for_instance_and_static_methods() {
        let method = fill_array_with_boolean_result();
        let delegate_sigs: HashMap<String, String> = HashMap::new();
        let instance = project_instance_method(
            "_IWidget",
            "this._obj",
            &method,
            &HashSet::new(),
            &HashSet::new(),
            None,
            &delegate_sigs,
        )
        .expect("instance method");
        let ProjectedMember::Method(instance) = instance else {
            panic!("expected method");
        };
        assert_eq!(instance.return_type, "[number[], boolean]");
        let instance_expr = instance.sync_return_expr.expect("instance return");
        assert!(instance_expr.contains(".invokeAll("));
        assert!(instance_expr.contains("_r[0].asArray().toF32Vec()"));
        assert!(instance_expr.contains("_r[1].toBool()"));

        let iface = InterfaceMeta {
            name: "IWidgetStatics".into(),
            methods: vec![method.clone()],
            ..Default::default()
        };
        let class = ClassMeta {
            name: "Widget".into(),
            ..Default::default()
        };
        let ProjectedMember::Method(static_method) = project_static_method(
            &class,
            &iface,
            &method,
            &HashSet::new(),
            &HashSet::new(),
            &delegate_sigs,
        )
        .expect("static method") else {
            panic!("expected static method");
        };
        assert_eq!(static_method.return_type, "[number[], boolean]");
        let static_expr = static_method.sync_return_expr.expect("static return");
        assert!(static_expr.contains(".invokeAll("));
        assert!(static_expr.contains("_r[0].asArray().toF32Vec()"));
        assert!(static_expr.contains("_r[1].toBool()"));
    }

    #[test]
    fn property_setters_widen_object_and_array_inputs_without_breaking_getters() {
        let iface = InterfaceMeta {
            name: "IContentHost".into(),
            methods: vec![
                MethodMeta {
                    name: "get_Content".into(),
                    raw_name: "get_Content".into(),
                    vtable_index: 6,
                    return_type: Some(TypeMeta::Object),
                    is_property_getter: true,
                    ..Default::default()
                },
                MethodMeta {
                    name: "put_Content".into(),
                    raw_name: "put_Content".into(),
                    vtable_index: 7,
                    params: vec![ParamMeta {
                        name: "value".into(),
                        typ: TypeMeta::Object,
                        direction: ParamDirection::In,
                    }],
                    is_property_setter: true,
                    ..Default::default()
                },
                MethodMeta {
                    name: "get_Items".into(),
                    raw_name: "get_Items".into(),
                    vtable_index: 8,
                    return_type: Some(TypeMeta::Array(Box::new(TypeMeta::Object))),
                    is_property_getter: true,
                    ..Default::default()
                },
                MethodMeta {
                    name: "put_Items".into(),
                    raw_name: "put_Items".into(),
                    vtable_index: 9,
                    params: vec![ParamMeta {
                        name: "value".into(),
                        typ: TypeMeta::Array(Box::new(TypeMeta::Object)),
                        direction: ParamDirection::In,
                    }],
                    is_property_setter: true,
                    ..Default::default()
                },
                MethodMeta {
                    name: "get_Bytes".into(),
                    raw_name: "get_Bytes".into(),
                    vtable_index: 10,
                    return_type: Some(TypeMeta::Array(Box::new(TypeMeta::U8))),
                    is_property_getter: true,
                    ..Default::default()
                },
                MethodMeta {
                    name: "put_Bytes".into(),
                    raw_name: "put_Bytes".into(),
                    vtable_index: 11,
                    params: vec![ParamMeta {
                        name: "value".into(),
                        typ: TypeMeta::Array(Box::new(TypeMeta::U8)),
                        direction: ParamDirection::In,
                    }],
                    is_property_setter: true,
                    ..Default::default()
                },
                MethodMeta {
                    name: "put_WriteOnlyItems".into(),
                    raw_name: "put_WriteOnlyItems".into(),
                    vtable_index: 12,
                    params: vec![ParamMeta {
                        name: "value".into(),
                        typ: TypeMeta::Array(Box::new(TypeMeta::Object)),
                        direction: ParamDirection::In,
                    }],
                    is_property_setter: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let delegate_sigs = HashMap::new();
        let known = HashSet::new();
        let delegates = HashSet::new();

        let ProjectedMember::Property(content) = project_instance_method(
            "_IContentHost",
            "this._obj",
            &iface.methods[0],
            &known,
            &delegates,
            Some(&iface),
            &delegate_sigs,
        )
        .expect("content property") else {
            panic!("expected property");
        };
        assert_eq!(content.ts_type, "WinRtObject | DynWinRtValue | null");
        assert_eq!(content.setter_ts_type.as_deref(), Some("WinRtAutoBoxable"));

        let ProjectedMember::Property(items) = project_instance_method(
            "_IContentHost",
            "this._obj",
            &iface.methods[2],
            &known,
            &delegates,
            Some(&iface),
            &delegate_sigs,
        )
        .expect("items property") else {
            panic!("expected property");
        };
        assert_eq!(items.ts_type, "Array<WinRtObject | DynWinRtValue | null>");
        assert_eq!(items.setter_ts_type.as_deref(), Some("WinRtAutoBoxable[]"));

        let ProjectedMember::Property(bytes) = project_instance_method(
            "_IContentHost",
            "this._obj",
            &iface.methods[4],
            &known,
            &delegates,
            Some(&iface),
            &delegate_sigs,
        )
        .expect("bytes property") else {
            panic!("expected property");
        };
        assert_eq!(bytes.ts_type, "Buffer");
        assert_eq!(
            bytes.setter_ts_type.as_deref(),
            Some("Uint8Array | number[]")
        );

        let ProjectedMember::Property(write_only) = project_instance_method(
            "_IContentHost",
            "this._obj",
            &iface.methods[6],
            &known,
            &delegates,
            Some(&iface),
            &delegate_sigs,
        )
        .expect("write-only items property") else {
            panic!("expected property");
        };
        assert_eq!(
            write_only.setter_ts_type.as_deref(),
            Some("WinRtAutoBoxable[]")
        );
    }
}
