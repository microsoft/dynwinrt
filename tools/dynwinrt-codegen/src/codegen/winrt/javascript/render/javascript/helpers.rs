// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Member, overload, and asynchronous JavaScript emitters.

use crate::codegen::winrt::javascript::ir::*;
use crate::codegen::winrt::javascript::signature::{lifetime_marker, ref_marker};

// ======================================================================
// Async & method body scaffolding
// ======================================================================

pub(super) fn emit_method_body(out: &mut String, method: &ProjectedMethod) {
    emit_delegate_wraps(out, method);

    match &method.async_kind {
        AsyncKind::None => {
            if let Some(ref iid) = method.target_cast_iid {
                let with_cast = lifetime_marker("withTemporaryCast");
                if let Some(ref arr_expr) = method.array_return_expr {
                    out.push_str(&format!(
                        "        return {with_cast}(this._obj, {iid}, __target => {arr_expr});\n"
                    ));
                } else if method.is_void {
                    out.push_str(&format!(
                        "        {with_cast}(this._obj, {iid}, __target => {{ {}; }});\n",
                        method.invoke_expr
                    ));
                } else if let Some(ref ret) = method.sync_return_expr {
                    out.push_str(&format!(
                        "        return {with_cast}(this._obj, {iid}, __target => {ret});\n"
                    ));
                }
            } else if let Some(ref arr_expr) = method.array_return_expr {
                out.push_str(&format!("        return {arr_expr};\n"));
            } else if method.is_void {
                out.push_str(&format!("        {};\n", method.invoke_expr));
            } else if let Some(ref ret) = method.sync_return_expr {
                out.push_str(&format!("        return {ret};\n"));
            }
        }
        AsyncKind::Action => {
            emit_abortable_async_body(
                out,
                &method.invoke_expr,
                "",
                true,
                method.target_cast_iid.as_deref(),
            );
        }
        AsyncKind::Operation(_) => {
            let convert = method.async_convert_v.as_deref().unwrap_or("_v");
            emit_abortable_async_body(
                out,
                &method.invoke_expr,
                convert,
                false,
                method.target_cast_iid.as_deref(),
            );
        }
        AsyncKind::ActionWithProgress(_) => {
            let convert = method.async_convert_v.as_deref().unwrap_or("undefined");
            emit_with_progress_body(
                out,
                &method.invoke_expr,
                convert,
                true,
                method.progress_convert.as_deref(),
                method.target_cast_iid.as_deref(),
            );
        }
        AsyncKind::OperationWithProgress(_, _) => {
            let convert = method.async_convert_v.as_deref().unwrap_or("_v");
            emit_with_progress_body(
                out,
                &method.invoke_expr,
                convert,
                false,
                method.progress_convert.as_deref(),
                method.target_cast_iid.as_deref(),
            );
        }
    }

    emit_delegate_releases(out, method);
}

fn start_op_expr(invoke_expr: &str, target_cast_iid: Option<&str>) -> String {
    if let Some(iid) = target_cast_iid {
        let with_cast = lifetime_marker("withTemporaryCast");
        format!("() => {with_cast}(this._obj, {iid}, __target => {invoke_expr})")
    } else {
        format!("() => {invoke_expr}")
    }
}

pub(super) fn emit_abortable_async_body(
    out: &mut String,
    invoke_expr: &str,
    convert_v_expr: &str,
    is_action: bool,
    target_cast_iid: Option<&str>,
) {
    let helper = lifetime_marker("awaitAbortableAsync");
    let start_op = start_op_expr(invoke_expr, target_cast_iid);
    if is_action {
        out.push_str(&format!("        await {helper}(signal, {start_op});\n"));
    } else {
        out.push_str(&format!(
            "        return await {helper}(signal, {start_op}, _v => {convert_v_expr});\n"
        ));
    }
}

pub(super) fn emit_with_progress_body(
    out: &mut String,
    invoke_expr: &str,
    inner_convert: &str,
    is_action: bool,
    progress_convert: Option<&str>,
    target_cast_iid: Option<&str>,
) {
    let helper = lifetime_marker("createProgressAsync");
    let start_op = start_op_expr(invoke_expr, target_cast_iid);
    let result_arg = if is_action {
        "undefined".to_string()
    } else {
        format!("_v => {inner_convert}")
    };
    if let Some(p_conv) = progress_convert {
        out.push_str(&format!(
            "        return {helper}(signal, {start_op}, {result_arg}, _p => {p_conv});\n"
        ));
    } else if !is_action {
        out.push_str(&format!(
            "        return {helper}(signal, {start_op}, {result_arg});\n"
        ));
    } else {
        out.push_str(&format!("        return {helper}(signal, {start_op});\n"));
    }
}

// ======================================================================
// Helpers
// ======================================================================

pub(super) fn render_jsdoc(doc: &DocInfo, indent: &str) -> String {
    let doc_text = crate::codegen::winrt::shared::docs::DocText {
        summary: doc.summary.as_deref(),
        deprecated: doc.deprecated.as_deref(),
        returns: doc.returns.as_deref(),
        params: doc
            .params
            .iter()
            .map(|(n, d)| (n.as_str(), d.as_str()))
            .collect(),
    };
    crate::codegen::winrt::javascript::docs::format_jsdoc(&doc_text, indent)
}

pub(super) fn inject_js_helpers(code: String, needs_unwrap: bool, flags_helper: &str) -> String {
    let add_unwrap = needs_unwrap && code.contains("_unwrap(");
    let add_can_cast = code.contains("_canCast(");
    let add_flags = !flags_helper.is_empty() && code.contains(&format!("{flags_helper}("));
    if !add_unwrap && !add_can_cast && !add_flags {
        return code;
    }
    let mut last_import_end: Option<usize> = None;
    let mut cursor = 0usize;
    for line in code.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("import ") || trimmed.starts_with("import{") {
            last_import_end = Some(cursor + line.len());
        }
        cursor += line.len();
    }
    let insert_at = last_import_end.unwrap_or_else(|| code.find('\n').map_or(0, |pos| pos + 1));
    let flags_code = if add_flags {
        format!(
            "const {flags_helper} = (value) => {{\n\
    if (typeof value !== 'number' || value % 1 !== 0 || value < -2147483648 || value > 4294967295) {{\n\
        throw new TypeError('UInt32 flags value must be an integer from -2147483648 through 4294967295');\n\
    }}\n\
    return value < 0 ? value + 4294967296 : value;\n\
}};\n"
        )
    } else {
        String::new()
    };
    const CAN_CAST_HELPER: &str = "const _canCast = (x, iid) => {\n\
    const raw = x?._obj ?? x;\n\
    if (raw == null || typeof raw.cast !== 'function' || (typeof raw.isNull === 'function' && raw.isNull())) return false;\n\
    try { const v = raw.cast(iid); if (typeof v?.release === 'function') v.release(); return true; } catch { return false; }\n\
};\n";
    const UNWRAP_HELPER: &str = "const _unwrap = (x) => x?._obj ?? x;\n";

    // Preserve exact insertion order from sequential inject_unwrap ->
    // inject_can_cast -> inject_unsigned_flags at `last_import_end`:
    // flags first, then _canCast, then _unwrap.
    let extra_len = flags_code.len()
        + usize::from(add_can_cast) * CAN_CAST_HELPER.len()
        + usize::from(add_unwrap) * UNWRAP_HELPER.len();
    let mut out = String::with_capacity(code.len() + extra_len);
    out.push_str(&code[..insert_at]);
    if add_flags {
        out.push_str(&flags_code);
    }
    if add_can_cast {
        out.push_str(CAN_CAST_HELPER);
    }
    if add_unwrap {
        out.push_str(UNWRAP_HELPER);
    }
    out.push_str(&code[insert_at..]);
    out
}

pub(super) fn inject_unsigned_flags(code: String, name: &str) -> String {
    inject_js_helpers(code, false, name)
}

pub(super) fn emit_delegate_wraps(out: &mut String, method: &ProjectedMethod) {
    for (param_name, _) in &method.delegate_wraps {
        let wrap = method
            .params
            .iter()
            .find(|parameter| &parameter.name == param_name)
            .and_then(|parameter| parameter.delegate_wrap.as_ref())
            .expect("projected delegate argument must specify its creation helper");
        out.push_str(&format!(
            "        const _{param_name}_d = {}({param_name});\n        try {{\n",
            wrap.create_function,
        ));
    }
}

pub(super) fn emit_delegate_releases(out: &mut String, method: &ProjectedMethod) {
    for (param_name, _) in method.delegate_wraps.iter().rev() {
        out.push_str(&format!(
            "        }} finally {{ _{param_name}_d.release(); }}\n"
        ));
    }
}

fn kind_specificity(kind: Option<&JsArgumentKind>) -> usize {
    match kind {
        Some(JsArgumentKind::ByteArray | JsArgumentKind::TypedArray(_)) => 40,
        Some(JsArgumentKind::Struct(fields)) => 30 + fields.len().min(9),
        Some(
            JsArgumentKind::Array(_)
            | JsArgumentKind::NamedObject { .. }
            | JsArgumentKind::Buffer { .. }
            | JsArgumentKind::Map { .. }
            | JsArgumentKind::IterableMap { .. }
            | JsArgumentKind::Vector { .. }
            | JsArgumentKind::Delegate,
        ) => 30,
        Some(JsArgumentKind::Reference { inner, .. }) => kind_specificity(Some(inner)),
        Some(
            JsArgumentKind::String
            | JsArgumentKind::Number
            | JsArgumentKind::BigInt { .. }
            | JsArgumentKind::Boolean
            | JsArgumentKind::Object,
        ) => 20,
        Some(JsArgumentKind::BoxableObject) => 15,
        None => 10,
    }
}

fn is_object_like_kind(kind: Option<&JsArgumentKind>) -> bool {
    matches!(
        kind,
        Some(
            JsArgumentKind::ByteArray
                | JsArgumentKind::TypedArray(_)
                | JsArgumentKind::Array(_)
                | JsArgumentKind::NamedObject { .. }
                | JsArgumentKind::Buffer { .. }
                | JsArgumentKind::Map { .. }
                | JsArgumentKind::IterableMap { .. }
                | JsArgumentKind::Vector { .. }
                | JsArgumentKind::Reference { .. }
                | JsArgumentKind::Struct(_)
                | JsArgumentKind::Delegate
                | JsArgumentKind::Object
                | JsArgumentKind::BoxableObject
        )
    )
}

fn kind_accepts_null(kind: Option<&JsArgumentKind>) -> bool {
    matches!(
        kind,
        None | Some(
            JsArgumentKind::NamedObject { .. }
                | JsArgumentKind::Buffer { .. }
                | JsArgumentKind::Map { .. }
                | JsArgumentKind::IterableMap { .. }
                | JsArgumentKind::Vector { .. }
                | JsArgumentKind::Reference { .. }
                | JsArgumentKind::Object
                | JsArgumentKind::BoxableObject
        )
    )
}

fn kind_qi_iid(kind: Option<&JsArgumentKind>) -> Option<&str> {
    match kind {
        Some(
            JsArgumentKind::NamedObject { iid_expr, .. }
            | JsArgumentKind::Buffer { iid_expr, .. }
            | JsArgumentKind::Map { iid_expr, .. }
            | JsArgumentKind::IterableMap { iid_expr, .. }
            | JsArgumentKind::Vector { iid_expr, .. }
            | JsArgumentKind::Reference { iid_expr, .. },
        ) => iid_expr.as_deref(),
        _ => None,
    }
}

pub(crate) fn array_element_predicate(element: JsArrayElementKind) -> Option<&'static str> {
    match element {
        JsArrayElementKind::String => Some("typeof _e === 'string'"),
        JsArrayElementKind::Guid => Some("(typeof _e === 'string' || _e instanceof WinGuid)"),
        JsArrayElementKind::Boolean => Some("typeof _e === 'boolean'"),
        JsArrayElementKind::Number => Some("typeof _e === 'number'"),
        JsArrayElementKind::BigInt => {
            Some("(typeof _e === 'bigint' || (typeof _e === 'number' && Number.isSafeInteger(_e)))")
        }
        JsArrayElementKind::Struct => Some(
            "(_e !== null && typeof _e === 'object' && !Array.isArray(_e) && !ArrayBuffer.isView(_e) && !(_e instanceof Date) && !(_e instanceof WinGuid))",
        ),
        JsArrayElementKind::Reference => Some(
            "(_e === null || (typeof _e === 'object' && !Array.isArray(_e) && !ArrayBuffer.isView(_e) && !(_e instanceof Date) && !(_e instanceof WinGuid)))",
        ),
        JsArrayElementKind::Any => None,
    }
}

pub(crate) fn array_match_condition(arg: &str, element: JsArrayElementKind) -> String {
    match array_element_predicate(element) {
        Some(pred) => {
            format!("(Array.isArray({arg}) && Array.prototype.every.call({arg}, _e => {pred}))")
        }
        None => format!("Array.isArray({arg})"),
    }
}

fn argument_kind_condition(
    index: usize,
    kind: &JsArgumentKind,
    peer_kinds: &[Option<&JsArgumentKind>],
    allow_qi_probe: bool,
) -> Option<String> {
    let arg = format!("args[{index}]");
    match kind {
        JsArgumentKind::String => Some(format!("typeof {arg} === 'string'")),
        JsArgumentKind::Number => Some(format!("typeof {arg} === 'number'")),
        JsArgumentKind::Boolean => Some(format!("typeof {arg} === 'boolean'")),
        JsArgumentKind::BigInt { unsigned } => {
            let competes_with_number = peer_kinds.iter().any(|peer| match peer {
                Some(JsArgumentKind::Number) => true,
                Some(JsArgumentKind::Reference { inner, .. }) => {
                    matches!(inner.as_ref(), JsArgumentKind::Number)
                }
                _ => false,
            });
            if competes_with_number {
                Some(format!("typeof {arg} === 'bigint'"))
            } else if *unsigned {
                Some(format!(
                    "(typeof {arg} === 'bigint' || (typeof {arg} === 'number' && Number.isSafeInteger({arg}) && {arg} >= 0))"
                ))
            } else {
                Some(format!(
                    "(typeof {arg} === 'bigint' || (typeof {arg} === 'number' && Number.isSafeInteger({arg})))"
                ))
            }
        }
        JsArgumentKind::ByteArray => {
            let is_typed = lifetime_marker("isTypedArray");
            let competes_with_array = peer_kinds.iter().any(|peer| {
                matches!(
                    peer,
                    Some(
                        JsArgumentKind::TypedArray(_)
                            | JsArgumentKind::Array(_)
                            | JsArgumentKind::Vector { .. }
                            | JsArgumentKind::IterableMap { .. }
                    )
                )
            });
            let competes_with_boxable = peer_kinds
                .iter()
                .any(|peer| matches!(peer, Some(JsArgumentKind::BoxableObject)));
            if competes_with_array {
                Some(format!("{is_typed}({arg}, 'Uint8Array')"))
            } else if competes_with_boxable {
                let arr_cond = array_match_condition(&arg, JsArrayElementKind::Number);
                Some(format!(
                    "({is_typed}({arg}, 'Uint8Array') || {arr_cond} || {arg} instanceof DynWinRtArray)"
                ))
            } else {
                Some(format!(
                    "({is_typed}({arg}, 'Uint8Array') || Array.isArray({arg}) || {arg} instanceof DynWinRtArray)"
                ))
            }
        }
        JsArgumentKind::TypedArray(typed_array) => {
            let is_typed = lifetime_marker("isTypedArray");
            let competes_with_array = peer_kinds.iter().any(|peer| {
                matches!(
                    peer,
                    Some(
                        JsArgumentKind::ByteArray
                            | JsArgumentKind::TypedArray(_)
                            | JsArgumentKind::Array(_)
                            | JsArgumentKind::Vector { .. }
                            | JsArgumentKind::IterableMap { .. }
                    )
                )
            });
            let competes_with_boxable = peer_kinds
                .iter()
                .any(|peer| matches!(peer, Some(JsArgumentKind::BoxableObject)));
            if competes_with_array {
                Some(format!("{is_typed}({arg}, '{typed_array}')"))
            } else if competes_with_boxable {
                let elem_kind = match *typed_array {
                    "BigInt64Array" | "BigUint64Array" => JsArrayElementKind::BigInt,
                    _ => JsArrayElementKind::Number,
                };
                let arr_cond = array_match_condition(&arg, elem_kind);
                Some(format!(
                    "({is_typed}({arg}, '{typed_array}') || {arr_cond} || {arg} instanceof DynWinRtArray)"
                ))
            } else {
                Some(format!(
                    "({is_typed}({arg}, '{typed_array}') || Array.isArray({arg}) || {arg} instanceof DynWinRtArray)"
                ))
            }
        }
        JsArgumentKind::Array(element) => {
            let competes_with_boxable = peer_kinds
                .iter()
                .any(|peer| matches!(peer, Some(JsArgumentKind::BoxableObject)));
            let arr_cond = if competes_with_boxable {
                array_match_condition(&arg, *element)
            } else {
                format!("Array.isArray({arg})")
            };
            Some(format!("({arr_cond} || {arg} instanceof DynWinRtArray)"))
        }
        JsArgumentKind::Delegate => Some(format!(
            "(typeof {arg} === 'function' || {arg} instanceof DynWinRtDelegate)"
        )),
        JsArgumentKind::Map { wrapper, iid_expr } => {
            let competes_with_object = peer_kinds.iter().any(|peer| is_object_like_kind(*peer));
            if competes_with_object {
                let mut parts = vec![format!("{arg} instanceof Map")];
                if let Some(name) = wrapper {
                    parts.push(format!("{arg} instanceof {}", ref_marker(name)));
                }
                if allow_qi_probe && let Some(iid) = iid_expr {
                    parts.push(format!("_canCast({arg}, {iid})"));
                }
                Some(if parts.len() == 1 {
                    parts.pop().unwrap()
                } else {
                    format!("({})", parts.join(" || "))
                })
            } else {
                match wrapper {
                    Some(name) => Some(format!(
                        "({arg} === null || {arg} instanceof Map || {arg} instanceof {} || {arg} instanceof DynWinRtValue)",
                        ref_marker(name)
                    )),
                    None => Some(format!(
                        "({arg} === null || {arg} instanceof Map || {arg} instanceof DynWinRtValue)"
                    )),
                }
            }
        }
        JsArgumentKind::IterableMap { wrapper, iid_expr } => {
            let competes_with_object = peer_kinds.iter().any(|peer| is_object_like_kind(*peer));
            if competes_with_object {
                let mut parts = vec![
                    format!("{arg} instanceof Map"),
                    format!("Array.isArray({arg})"),
                ];
                if let Some(name) = wrapper {
                    parts.push(format!("{arg} instanceof {}", ref_marker(name)));
                }
                if allow_qi_probe && let Some(iid) = iid_expr {
                    parts.push(format!("_canCast({arg}, {iid})"));
                }
                Some(format!("({})", parts.join(" || ")))
            } else {
                match wrapper {
                    Some(name) => Some(format!(
                        "({arg} === null || {arg} instanceof Map || Array.isArray({arg}) || {arg} instanceof {} || {arg} instanceof DynWinRtValue)",
                        ref_marker(name)
                    )),
                    None => Some(format!(
                        "({arg} === null || {arg} instanceof Map || Array.isArray({arg}) || {arg} instanceof DynWinRtValue)"
                    )),
                }
            }
        }
        JsArgumentKind::Vector {
            wrapper,
            iid_expr,
            element,
        } => {
            let competes_with_object = peer_kinds.iter().any(|peer| is_object_like_kind(*peer));
            let competes_with_boxable = peer_kinds
                .iter()
                .any(|peer| matches!(peer, Some(JsArgumentKind::BoxableObject)));
            let arr_cond = if competes_with_boxable {
                array_match_condition(&arg, *element)
            } else {
                format!("Array.isArray({arg})")
            };
            if competes_with_object {
                let mut parts = vec![arr_cond];
                if let Some(name) = wrapper {
                    parts.push(format!("{arg} instanceof {}", ref_marker(name)));
                }
                if allow_qi_probe && let Some(iid) = iid_expr {
                    parts.push(format!("_canCast({arg}, {iid})"));
                }
                Some(if parts.len() == 1 {
                    parts.pop().unwrap()
                } else {
                    format!("({})", parts.join(" || "))
                })
            } else {
                match wrapper {
                    Some(name) => Some(format!(
                        "({arg} === null || {arr_cond} || {arg} instanceof {} || {arg} instanceof DynWinRtValue)",
                        ref_marker(name)
                    )),
                    None => Some(format!(
                        "({arg} === null || {arr_cond} || {arg} instanceof DynWinRtValue)"
                    )),
                }
            }
        }
        JsArgumentKind::Reference {
            inner,
            wrapper,
            iid_expr,
        } => {
            let inner_peers: Vec<Option<&JsArgumentKind>> = peer_kinds
                .iter()
                .map(|peer| match peer {
                    Some(JsArgumentKind::Reference {
                        inner: peer_inner, ..
                    }) => Some(peer_inner.as_ref()),
                    other => *other,
                })
                .collect();
            let has_same_inner_peer = inner_peers
                .iter()
                .any(|peer_inner| !kind_distinguishes(Some(inner.as_ref()), *peer_inner));
            let mut parts = Vec::new();
            if !has_same_inner_peer
                && let Some(inner_cond) =
                    argument_kind_condition(index, inner, &inner_peers, allow_qi_probe)
            {
                parts.push(inner_cond);
            }
            if !peer_kinds.iter().any(|peer| kind_accepts_null(*peer)) {
                parts.push(format!("{arg} === null"));
            }
            if let Some(name) = wrapper {
                parts.push(format!("{arg} instanceof {}", ref_marker(name)));
            }
            let competes_with_object = peer_kinds.iter().any(|peer| is_object_like_kind(*peer));
            if !competes_with_object {
                parts.push(format!("{arg} instanceof DynWinRtValue"));
            } else if allow_qi_probe && let Some(iid) = iid_expr {
                parts.push(format!("_canCast({arg}, {iid})"));
            }
            if parts.is_empty() {
                None
            } else if parts.len() == 1 {
                Some(parts.pop().unwrap())
            } else {
                Some(format!("({})", parts.join(" || ")))
            }
        }
        JsArgumentKind::NamedObject { name, iid_expr } => {
            let competes_with_object = peer_kinds.iter().any(|peer| is_object_like_kind(*peer));
            if competes_with_object {
                let exact = format!("{arg} instanceof {}", ref_marker(name));
                if allow_qi_probe && let Some(iid) = iid_expr {
                    Some(format!("({exact} || _canCast({arg}, {iid}))"))
                } else {
                    Some(exact)
                }
            } else {
                Some(format!(
                    "({arg} === null || typeof {arg} === 'object' || typeof {arg} === 'function')"
                ))
            }
        }
        JsArgumentKind::Buffer { wrapper, iid_expr } => {
            let is_typed = lifetime_marker("isTypedArray");
            let competes_with_byte_array = peer_kinds.iter().any(|peer| match peer {
                Some(JsArgumentKind::ByteArray) => true,
                Some(JsArgumentKind::Reference { inner, .. }) => {
                    matches!(inner.as_ref(), JsArgumentKind::ByteArray)
                }
                _ => false,
            });
            let competes_with_object = peer_kinds.iter().any(|peer| is_object_like_kind(*peer));
            if competes_with_object {
                let mut parts = Vec::new();
                if !competes_with_byte_array {
                    parts.push(format!("{is_typed}({arg}, 'Uint8Array')"));
                }
                if let Some(name) = wrapper {
                    parts.push(format!("{arg} instanceof {}", ref_marker(name)));
                }
                if allow_qi_probe && let Some(iid) = iid_expr {
                    parts.push(format!("_canCast({arg}, {iid})"));
                }
                if parts.is_empty() {
                    None
                } else if parts.len() == 1 {
                    Some(parts.pop().unwrap())
                } else {
                    Some(format!("({})", parts.join(" || ")))
                }
            } else {
                Some(format!(
                    "({arg} === null || typeof {arg} === 'object' || typeof {arg} === 'function')"
                ))
            }
        }
        JsArgumentKind::Struct(fields) => {
            let has_non_struct_object_peer = peer_kinds.iter().any(|peer| {
                is_object_like_kind(*peer) && !matches!(peer, Some(JsArgumentKind::Struct(_)))
            });
            let wrapper_exclusion = if has_non_struct_object_peer {
                format!(
                    " && !('_obj' in {arg}) && !Array.isArray({arg}) && !ArrayBuffer.isView({arg}) && !({arg} instanceof Map)"
                )
            } else {
                String::new()
            };
            let peer_structs: Vec<&[String]> = peer_kinds
                .iter()
                .filter_map(|peer| match peer {
                    Some(JsArgumentKind::Struct(other_fields)) => Some(other_fields.as_slice()),
                    _ => None,
                })
                .collect();
            if !peer_structs.is_empty() {
                let unique: Vec<&String> = fields
                    .iter()
                    .filter(|field| peer_structs.iter().all(|other| !other.contains(field)))
                    .collect();
                if unique.is_empty() {
                    return None;
                }
                let checks = unique
                    .iter()
                    .map(|field| format!("'{field}' in {arg}"))
                    .collect::<Vec<_>>()
                    .join(" && ");
                Some(format!(
                    "(typeof {arg} === 'object' && {arg} !== null{wrapper_exclusion} && {checks})"
                ))
            } else if has_non_struct_object_peer {
                let field_check = if fields.is_empty() {
                    String::new()
                } else {
                    format!(
                        " && {}",
                        fields
                            .iter()
                            .map(|field| format!("'{field}' in {arg}"))
                            .collect::<Vec<_>>()
                            .join(" && ")
                    )
                };
                Some(format!(
                    "(typeof {arg} === 'object' && {arg} !== null{wrapper_exclusion}{field_check})"
                ))
            } else {
                Some(format!("(typeof {arg} === 'object' && {arg} !== null)"))
            }
        }
        JsArgumentKind::Object => {
            if peer_kinds.iter().any(|peer| is_object_like_kind(*peer)) {
                None
            } else {
                Some(format!(
                    "({arg} === null || typeof {arg} === 'object' || typeof {arg} === 'function')"
                ))
            }
        }
        JsArgumentKind::BoxableObject => {
            let all_numeric_peers = !peer_kinds.is_empty()
                && peer_kinds.iter().all(|peer| {
                    matches!(
                        peer,
                        Some(JsArgumentKind::Number | JsArgumentKind::BigInt { .. })
                    )
                });
            if all_numeric_peers {
                Some(format!(
                    "(typeof {arg} !== 'number' && typeof {arg} !== 'bigint')"
                ))
            } else {
                None
            }
        }
    }
}

pub(crate) fn kind_distinguishes(
    current: Option<&JsArgumentKind>,
    peer: Option<&JsArgumentKind>,
) -> bool {
    match (current, peer) {
        (None, None) => false,
        (Some(a), Some(b)) if a == b => false,
        (Some(JsArgumentKind::BigInt { .. }), Some(JsArgumentKind::BigInt { .. })) => false,
        (
            Some(JsArgumentKind::Reference {
                inner: a,
                wrapper: wa,
                iid_expr: ia,
            }),
            Some(JsArgumentKind::Reference {
                inner: b,
                wrapper: wb,
                iid_expr: ib,
            }),
        ) => {
            kind_distinguishes(Some(a), Some(b))
                || (wa.is_some() && wa != wb)
                || (ia.is_some() && ia != ib)
        }
        (Some(JsArgumentKind::Array(_)), Some(JsArgumentKind::Array(_))) => false,
        (
            Some(JsArgumentKind::BoxableObject),
            Some(JsArgumentKind::Number | JsArgumentKind::BigInt { .. }),
        ) => true,
        (Some(JsArgumentKind::BoxableObject), _) => false,
        (Some(JsArgumentKind::Object), other) if is_object_like_kind(other) => false,
        (Some(JsArgumentKind::Struct(fields)), Some(JsArgumentKind::Struct(other))) => {
            fields.iter().any(|field| !other.contains(field))
        }
        (Some(_), _) => true,
        (None, Some(other)) => !matches!(
            other,
            JsArgumentKind::Object | JsArgumentKind::BoxableObject
        ),
    }
}

enum DispatchTarget<'a> {
    InternalMethod(String),
    RequiredInterface(&'a str),
}

struct DispatchCandidate<'a> {
    method: &'a ProjectedMethod,
    target: DispatchTarget<'a>,
    original_index: usize,
    required_count: usize,
}

impl<'a> DispatchCandidate<'a> {
    fn kind_at(&self, index: usize) -> Option<&'a JsArgumentKind> {
        self.method
            .argument_kinds
            .get(index)
            .and_then(|kind| kind.as_ref())
    }

    fn specificity(&self) -> usize {
        (0..self.required_count)
            .map(|index| kind_specificity(self.kind_at(index)))
            .sum()
    }
}

pub(crate) fn is_lossy_distinction(
    current: Option<&JsArgumentKind>,
    peer: Option<&JsArgumentKind>,
) -> bool {
    fn unwrap_ref(k: Option<&JsArgumentKind>) -> Option<&JsArgumentKind> {
        match k {
            Some(JsArgumentKind::Reference { inner, .. }) => Some(inner.as_ref()),
            other => other,
        }
    }
    if (matches!(current, Some(JsArgumentKind::Reference { .. }))
        || matches!(peer, Some(JsArgumentKind::Reference { .. })))
        && !kind_distinguishes(unwrap_ref(current), unwrap_ref(peer))
    {
        return true;
    }
    let pair_overlaps = |a: Option<&JsArgumentKind>, b: Option<&JsArgumentKind>| {
        matches!(
            (unwrap_ref(a), unwrap_ref(b)),
            (
                Some(JsArgumentKind::ByteArray | JsArgumentKind::TypedArray(_)),
                Some(
                    JsArgumentKind::ByteArray
                        | JsArgumentKind::TypedArray(_)
                        | JsArgumentKind::Array(_)
                        | JsArgumentKind::Vector { .. }
                        | JsArgumentKind::IterableMap { .. }
                )
            ) | (
                Some(JsArgumentKind::ByteArray),
                Some(JsArgumentKind::Buffer { .. })
            ) | (
                Some(JsArgumentKind::IterableMap { .. }),
                Some(
                    JsArgumentKind::Map { .. }
                        | JsArgumentKind::Vector { .. }
                        | JsArgumentKind::Array(_)
                )
            ) | (
                Some(JsArgumentKind::BigInt { .. }),
                Some(JsArgumentKind::Number)
            )
        )
    };
    pair_overlaps(current, peer) || pair_overlaps(peer, current)
}

fn broad_fallback_condition(
    candidate: &DispatchCandidate<'_>,
    earlier_peers: &[&DispatchCandidate<'_>],
    suffix_peers: &[&DispatchCandidate<'_>],
    exact_cond: Option<&str>,
) -> Option<String> {
    let mut effective_suffix: Vec<&DispatchCandidate<'_>> = suffix_peers.to_vec();
    for peer in earlier_peers {
        let shadows_buffer_with_byte_array = (0..candidate.required_count).any(|idx| {
            matches!(candidate.kind_at(idx), Some(JsArgumentKind::Buffer { .. }))
                && matches!(peer.kind_at(idx), Some(JsArgumentKind::ByteArray))
        });
        if shadows_buffer_with_byte_array {
            effective_suffix.push(*peer);
        }
    }
    let (suffix_cond, _) = same_arity_condition(candidate, &effective_suffix, false)?;
    if suffix_cond.is_empty() || exact_cond == Some(suffix_cond.as_str()) {
        return None;
    }
    let mut clauses = vec![suffix_cond];
    for param_index in 0..candidate.required_count {
        let current = candidate.kind_at(param_index);
        if is_object_like_kind(current)
            && !matches!(current, Some(JsArgumentKind::Reference { .. }))
        {
            continue;
        }
        let conflicting: Vec<Option<&JsArgumentKind>> = earlier_peers
            .iter()
            .map(|peer| peer.kind_at(param_index))
            .filter(|peer_kind| kind_distinguishes(current, *peer_kind))
            .collect();
        if conflicting.is_empty() {
            continue;
        }
        if let Some(kind) = current {
            let cond = match kind {
                JsArgumentKind::Reference { .. } => {
                    argument_kind_condition(param_index, kind, &[], false)
                }
                _ => argument_kind_condition(param_index, kind, &conflicting, false),
            };
            if let Some(cond) = cond
                && !clauses.contains(&cond)
            {
                clauses.push(cond);
            }
        }
    }
    let combined = clauses.join(" && ");
    (exact_cond != Some(combined.as_str())).then_some(combined)
}

fn same_arity_condition_inner(
    candidate: &DispatchCandidate<'_>,
    peers: &[&DispatchCandidate<'_>],
    allow_qi_probe: bool,
    skip_param: Option<usize>,
) -> Option<(String, bool, Vec<usize>)> {
    if peers.is_empty() {
        return Some((String::new(), false, Vec::new()));
    }
    let mut unresolved: Vec<&DispatchCandidate<'_>> = peers.to_vec();
    let mut clauses: Vec<String> = Vec::new();
    let mut used_params: Vec<usize> = Vec::new();
    let mut used_param_peers: Vec<Vec<Option<&JsArgumentKind>>> = Vec::new();
    let mut used_qi_probe = false;

    // Pass 1: resolve peers using lossless parameter distinctions first so that
    // narrowing checks (e.g., `ByteArray` -> `Uint8Array` vs `Array`, or `BigInt` ->
    // `typeof === 'bigint'` vs `Number`) do not reject valid inputs (`number[]` for
    // `Byte[]`, safe integer for `i64`/`u64`) when another parameter position already
    // distinguishes the overloads.
    // Pass 2: fall back to narrowing tie-breakers only for peers still unresolved.
    for allow_lossy in [false, true] {
        for param_index in 0..candidate.required_count {
            if skip_param == Some(param_index) {
                continue;
            }
            if unresolved.is_empty() {
                break;
            }
            let current = candidate.kind_at(param_index);
            let matches_pass = |peer_kind: Option<&JsArgumentKind>| {
                kind_distinguishes(current, peer_kind)
                    && (allow_lossy || !is_lossy_distinction(current, peer_kind))
            };
            let distinguished: Vec<&DispatchCandidate<'_>> = unresolved
                .iter()
                .copied()
                .filter(|peer| matches_pass(peer.kind_at(param_index)))
                .collect();
            if distinguished.is_empty() {
                continue;
            }
            let mut peer_kinds: Vec<Option<&JsArgumentKind>> = distinguished
                .iter()
                .map(|peer| peer.kind_at(param_index))
                .collect();
            if let Some(kind) = current {
                // Cross-position (IBuffer, byte[]) vs (byte[], IBuffer): a single
                // lossy slot cannot safely separate the pair without checking the
                // partner slot, because Uint8Array is valid at both slots while
                // number[] is valid only at the ByteArray slot.
                let cross_buffer_byte_partner = if allow_lossy
                    && matches!(
                        kind,
                        JsArgumentKind::ByteArray | JsArgumentKind::Buffer { .. }
                    )
                    && distinguished
                        .iter()
                        .all(|peer| match (kind, peer.kind_at(param_index)) {
                            (JsArgumentKind::ByteArray, Some(JsArgumentKind::Buffer { .. }))
                            | (JsArgumentKind::Buffer { .. }, Some(JsArgumentKind::ByteArray)) => {
                                true
                            }
                            _ => false,
                        }) {
                    (0..candidate.required_count).find(|&other_idx| {
                        other_idx != param_index
                            && !used_params.contains(&other_idx)
                            && distinguished.iter().all(|peer| {
                                match (kind, candidate.kind_at(other_idx), peer.kind_at(other_idx))
                                {
                                    (
                                        JsArgumentKind::ByteArray,
                                        Some(JsArgumentKind::Buffer { .. }),
                                        Some(JsArgumentKind::ByteArray),
                                    )
                                    | (
                                        JsArgumentKind::Buffer { .. },
                                        Some(JsArgumentKind::ByteArray),
                                        Some(JsArgumentKind::Buffer { .. }),
                                    ) => true,
                                    _ => false,
                                }
                            })
                    })
                } else {
                    None
                };

                if let Some(other_idx) = cross_buffer_byte_partner {
                    let (byte_slot, buf_slot) = if matches!(kind, JsArgumentKind::ByteArray) {
                        (param_index, other_idx)
                    } else {
                        (other_idx, param_index)
                    };
                    let buf_kind = candidate
                        .kind_at(buf_slot)
                        .expect("cross-position Buffer kind");
                    let byte_cond = argument_kind_condition(
                        byte_slot,
                        &JsArgumentKind::ByteArray,
                        &[],
                        allow_qi_probe,
                    )
                    .expect("ByteArray condition");
                    // Pass an Object peer (not ByteArray) so the Buffer slot accepts
                    // Uint8Array and instanceof IBuffer (plus _canCast in Pass 2)
                    // while still rejecting plain JS number[] arrays.
                    let buf_cond = argument_kind_condition(
                        buf_slot,
                        buf_kind,
                        &[Some(&JsArgumentKind::Object)],
                        allow_qi_probe,
                    )
                    .expect("Buffer condition");
                    if allow_qi_probe && kind_qi_iid(Some(buf_kind)).is_some() {
                        used_qi_probe = true;
                    }
                    let combined = if byte_slot < buf_slot {
                        format!("({byte_cond} && {buf_cond})")
                    } else {
                        format!("({buf_cond} && {byte_cond})")
                    };
                    clauses.push(combined);
                    used_params.push(param_index);
                    used_param_peers.push(std::mem::take(&mut peer_kinds));
                    used_params.push(other_idx);
                    used_param_peers.push(Vec::new());
                    unresolved.retain(|peer| !matches_pass(peer.kind_at(param_index)));
                    continue;
                }

                if let Some(existing_pos) = used_params.iter().position(|&p| p == param_index) {
                    let mut combined_peers = used_param_peers[existing_pos].clone();
                    combined_peers.extend(peer_kinds);
                    let Some(cond) =
                        argument_kind_condition(param_index, kind, &combined_peers, allow_qi_probe)
                    else {
                        continue;
                    };
                    if allow_qi_probe
                        && kind_qi_iid(Some(kind)).is_some()
                        && combined_peers.iter().any(|peer| is_object_like_kind(*peer))
                    {
                        used_qi_probe = true;
                    }
                    clauses[existing_pos] = cond;
                    used_param_peers[existing_pos] = combined_peers;
                } else {
                    let Some(cond) =
                        argument_kind_condition(param_index, kind, &peer_kinds, allow_qi_probe)
                    else {
                        continue;
                    };
                    if allow_qi_probe
                        && kind_qi_iid(Some(kind)).is_some()
                        && peer_kinds.iter().any(|peer| is_object_like_kind(*peer))
                    {
                        used_qi_probe = true;
                    }
                    clauses.push(cond);
                    used_params.push(param_index);
                    used_param_peers.push(std::mem::take(&mut peer_kinds));
                }
                unresolved.retain(|peer| !matches_pass(peer.kind_at(param_index)));
            } else {
                let mut negated_kinds: Vec<&JsArgumentKind> = Vec::new();
                for peer_kind in peer_kinds.iter().flatten().copied() {
                    if !negated_kinds.contains(&peer_kind)
                        && let Some(cond) =
                            argument_kind_condition(param_index, peer_kind, &[None], false)
                    {
                        clauses.push(format!("!({cond})"));
                        negated_kinds.push(peer_kind);
                    }
                }
                if negated_kinds.is_empty() {
                    continue;
                }
                used_params.push(param_index);
                used_param_peers.push(peer_kinds);
                unresolved.retain(|peer| {
                    peer.kind_at(param_index)
                        .is_none_or(|kind| !negated_kinds.contains(&kind))
                });
            }
        }
    }
    if unresolved.is_empty() {
        Some((clauses.join(" && "), used_qi_probe, used_params))
    } else {
        None
    }
}

fn same_arity_condition(
    candidate: &DispatchCandidate<'_>,
    peers: &[&DispatchCandidate<'_>],
    allow_qi_probe: bool,
) -> Option<(String, bool)> {
    let (primary_cond, mut used_qi_probe, used_params) =
        same_arity_condition_inner(candidate, peers, allow_qi_probe, None)?;
    // When a single nullable parameter resolved all peers (and at least one peer is
    // also nullable at that slot), passing `null` there would miss `primary_cond`.
    // If another parameter can independently resolve the peers, add a null-fallback
    // disjunction so e.g. `mixed(null, true)` still routes to `(IVector<Int32>, IReference<Boolean>)`.
    if candidate.required_count >= 2 && used_params.len() == 1 && !primary_cond.is_empty() {
        let p = used_params[0];
        if kind_accepts_null(candidate.kind_at(p))
            && peers.iter().any(|peer| kind_accepts_null(peer.kind_at(p)))
            && let Some((alt_cond, alt_qi, _)) =
                same_arity_condition_inner(candidate, peers, allow_qi_probe, Some(p))
            && !alt_cond.is_empty()
        {
            used_qi_probe |= alt_qi;
            return Some((
                format!("({primary_cond} || (args[{p}] === null && {alt_cond}))"),
                used_qi_probe,
            ));
        }
    }
    Some((primary_cond, used_qi_probe))
}

fn emit_dispatch_call(
    out: &mut String,
    indent: &str,
    candidate: &DispatchCandidate<'_>,
    method_name: &str,
    class_name: &str,
) {
    let args = (0..candidate.method.params.len())
        .map(|i| format!("args[{i}]"))
        .collect::<Vec<_>>()
        .join(", ");
    match &candidate.target {
        DispatchTarget::InternalMethod(internal_name) => {
            out.push_str(&format!("{indent}return this.{internal_name}({args});\n"));
        }
        DispatchTarget::RequiredInterface(iface_name) => {
            let iface_ref = ref_marker(iface_name);
            let view = if candidate.method.is_static {
                format!("{class_name}.s_{iface_name}(__factory => {iface_ref}.from(__factory))")
            } else {
                format!("{iface_ref}.from(this._obj)")
            };
            let release = lifetime_marker("releaseProjected");
            out.push_str(&format!(
                "{indent}const _view = {view}; try {{ return _view.{method_name}({args}); }} finally {{ {release}(_view); }}\n"
            ));
        }
    }
}

fn emit_unified_overload_dispatcher(
    out: &mut String,
    primary: &ProjectedMethod,
    candidates: Vec<DispatchCandidate<'_>>,
    class_name: &str,
) {
    if let Some(ref doc) = primary.doc {
        out.push_str(&render_jsdoc(doc, "    "));
    }
    let static_kw = if primary.is_static { "static " } else { "" };
    out.push_str(&format!("    {}{}(...args) {{\n", static_kw, primary.name));

    // Group candidates by required_count, descending (highest arity first).
    let mut by_arity: std::collections::BTreeMap<usize, Vec<DispatchCandidate<'_>>> =
        std::collections::BTreeMap::new();
    for candidate in candidates {
        by_arity
            .entry(candidate.required_count)
            .or_default()
            .push(candidate);
    }

    let arities: Vec<usize> = by_arity.keys().copied().rev().collect();
    let min_arity = *arities.last().unwrap_or(&0);

    for (arity_pos, &arity) in arities.iter().enumerate() {
        let mut bucket = by_arity.remove(&arity).unwrap();
        // Order most specific first; on ties keep highest original_index first so
        // the primary overload (original_index 0) remains the fallthrough.
        bucket.sort_by(|a, b| {
            b.specificity()
                .cmp(&a.specificity())
                .then_with(|| b.original_index.cmp(&a.original_index))
        });

        let next_lower_arity = arities.get(arity_pos + 1).copied();
        let is_lowest_arity = arity == min_arity;

        let build_arity_prefix = |has_peers: bool| -> Vec<String> {
            let mut conditions = Vec::new();
            if let Some(lower) = next_lower_arity {
                conditions.push(format!("args.length >= {arity}"));
                let mut boundary_indices = vec![lower];
                if arity > lower + 1 {
                    boundary_indices.push(arity - 1);
                }
                for diff_idx in boundary_indices {
                    conditions.push(format!("args[{diff_idx}] !== undefined"));
                    conditions.push(format!("!(args[{diff_idx}] instanceof AbortSignal)"));
                }
            } else if has_peers && arity > 0 {
                conditions.push(format!("args.length >= {arity}"));
            }
            conditions
        };

        // Three-phase same-arity dispatch using ALL other bucket candidates as peers:
        // 1. Pass 1: exact `instanceof` / primitive / collection / struct checks
        //    (including `last_idx` whenever Pass 2 QI or Pass 3 broad fallbacks exist,
        //    so exact instances of `last_idx` are never hijacked by QI or broad checks).
        // 2. Pass 2: QueryInterface `_canCast` checks for QI-capable candidates.
        // 3. Pass 3: broad object fallbacks (after QI, before fallthrough) and final fallthrough.
        let mut exact_branches: Vec<(usize, String)> = Vec::new();
        let mut qi_fallbacks: Vec<(usize, String)> = Vec::new();
        let mut broad_fallbacks: Vec<(usize, String)> = Vec::new();
        let last_idx = bucket.len() - 1;

        let make_cond = |type_cond: String| -> String {
            let mut conditions = build_arity_prefix(true);
            if !type_cond.is_empty() {
                conditions.push(type_cond);
            }
            conditions.join(" && ")
        };

        for idx in 0..last_idx {
            let candidate = &bucket[idx];
            let all_peers: Vec<&DispatchCandidate<'_>> = bucket
                .iter()
                .enumerate()
                .filter(|(j, _)| *j != idx)
                .map(|(_, c)| c)
                .collect();
            let earlier_peers: Vec<&DispatchCandidate<'_>> = bucket[..idx].iter().collect();
            let suffix_peers: Vec<&DispatchCandidate<'_>> = bucket[idx + 1..].iter().collect();

            let exact_type_cond =
                same_arity_condition(candidate, &all_peers, false).map(|(c, _)| c);
            if let Some(ref type_cond) = exact_type_cond {
                exact_branches.push((idx, make_cond(type_cond.clone())));
            }

            if let Some((qi_cond, true)) = same_arity_condition(candidate, &all_peers, true) {
                qi_fallbacks.push((idx, make_cond(qi_cond)));
            }

            if let Some(broad_cond) = broad_fallback_condition(
                candidate,
                &earlier_peers,
                &suffix_peers,
                exact_type_cond.as_deref(),
            ) {
                broad_fallbacks.push((idx, make_cond(broad_cond)));
            }
        }

        // Include `last_idx` in Pass 1 whenever Pass 2 QI or Pass 3 broad fallbacks
        // run before fallthrough, preventing QI/broad checks from hijacking exact matches.
        if (!qi_fallbacks.is_empty() || !broad_fallbacks.is_empty()) && last_idx > 0 {
            let last_candidate = &bucket[last_idx];
            let last_peers: Vec<&DispatchCandidate<'_>> = bucket[..last_idx].iter().collect();
            if let Some((last_exact, _)) = same_arity_condition(last_candidate, &last_peers, false)
                && !last_exact.is_empty()
            {
                exact_branches.push((last_idx, make_cond(last_exact)));
            }
        }

        for (idx, cond) in exact_branches {
            let candidate = &bucket[idx];
            out.push_str(&format!("        if ({cond}) {{\n"));
            emit_dispatch_call(out, "            ", candidate, &primary.name, class_name);
            out.push_str("        }\n");
        }

        for (idx, cond) in qi_fallbacks {
            let candidate = &bucket[idx];
            out.push_str(&format!("        if ({cond}) {{\n"));
            emit_dispatch_call(out, "            ", candidate, &primary.name, class_name);
            out.push_str("        }\n");
        }

        for (idx, cond) in broad_fallbacks {
            let candidate = &bucket[idx];
            out.push_str(&format!("        if ({cond}) {{\n"));
            emit_dispatch_call(out, "            ", candidate, &primary.name, class_name);
            out.push_str("        }\n");
        }

        // Bucket fallthrough (either unconditional final branch or arity-guarded branch).
        let final_candidate = &bucket[last_idx];
        if is_lowest_arity {
            emit_dispatch_call(out, "        ", final_candidate, &primary.name, class_name);
        } else {
            let cond = build_arity_prefix(false).join(" && ");
            out.push_str(&format!("        if ({cond}) {{\n"));
            emit_dispatch_call(
                out,
                "            ",
                final_candidate,
                &primary.name,
                class_name,
            );
            out.push_str("        }\n");
        }
    }

    out.push_str("    }\n");
}

/// Generate a JS dispatcher for same-class overloads (from OverloadAttribute),
/// optionally combined with additional required-interface overloads.
#[cfg(test)]
pub(super) fn render_same_class_overload_js(
    out: &mut String,
    first: &ProjectedMethod,
    others: &[&ProjectedMethod],
) {
    render_same_class_overload_with_extras_js(out, first, others, &[], "");
}

pub(super) fn render_same_class_overload_with_extras_js(
    out: &mut String,
    first: &ProjectedMethod,
    others: &[&ProjectedMethod],
    extra_overloads: &[(&ProjectedMethod, &str)],
    class_name: &str,
) {
    let mut all: Vec<&ProjectedMethod> = vec![first];
    all.extend(others.iter().copied());
    // Sort by required param count ascending (preserving original order on ties)
    all.sort_by_key(|m| m.params.iter().filter(|p| !p.optional).count());

    let mut candidates = Vec::with_capacity(all.len() + extra_overloads.len());

    // Emit internal implementations as _name_1, _name_2, etc.
    for (idx, method) in all.iter().enumerate() {
        let internal_name = format!("_{}_{}", first.name, idx + 1);
        let static_kw = if method.is_static { "static " } else { "" };
        let async_kw = match method.async_kind {
            AsyncKind::Action | AsyncKind::Operation(_) => "async ",
            _ => "",
        };
        let params_str = method
            .params
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!(
            "    {}{}{}({}) {{\n",
            static_kw, async_kw, internal_name, params_str
        ));
        emit_method_body(out, method);
        out.push_str("    }\n");

        candidates.push(DispatchCandidate {
            method,
            target: DispatchTarget::InternalMethod(internal_name),
            original_index: idx,
            required_count: method.params.iter().filter(|p| !p.optional).count(),
        });
    }

    for (offset, (overload, iface_name)) in extra_overloads.iter().enumerate() {
        candidates.push(DispatchCandidate {
            method: overload,
            target: DispatchTarget::RequiredInterface(iface_name),
            original_index: all.len() + offset,
            required_count: overload.params.iter().filter(|p| !p.optional).count(),
        });
    }

    emit_unified_overload_dispatcher(out, first, candidates, class_name);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn method(
        param_name: &str,
        ts_type: &str,
        invoke_expr: &str,
        argument_kind: JsArgumentKind,
    ) -> ProjectedMethod {
        ProjectedMethod {
            name: "setPresenter".into(),
            doc: None,
            params: vec![ProjectedParam {
                name: param_name.into(),
                ts_type: ts_type.into(),
                optional: false,
                delegate_wrap: None,
            }],
            argument_kinds: vec![Some(argument_kind)],
            return_type: "void".into(),
            async_kind: AsyncKind::None,
            is_static: false,
            invoke_expr: invoke_expr.into(),
            sync_return_expr: None,
            async_convert_v: None,
            progress_convert: None,
            is_void: true,
            array_return_expr: None,
            delegate_wraps: Vec::new(),
            js_only: false,
            overload_of: None,
            target_cast_iid: None,
        }
    }

    #[test]
    fn same_arity_enum_and_runtime_class_dispatch_by_javascript_kind() {
        let presenter = method(
            "appWindowPresenter",
            "AppWindowPresenter",
            "_IAppWindow.method(25).invoke(this._obj, [(appWindowPresenter == null ? DynWinRtValue.nullValue() : _unwrap(appWindowPresenter))])",
            JsArgumentKind::Object,
        );
        let presenter_kind = method(
            "appWindowPresenterKind",
            "AppWindowPresenterKind",
            "_IAppWindow.method(26).invoke(this._obj, [DynWinRtValue.i32(appWindowPresenterKind)])",
            JsArgumentKind::Number,
        );
        let mut output = String::new();

        render_same_class_overload_js(&mut output, &presenter, &[&presenter_kind]);

        assert!(output.contains("typeof args[0] === 'number'"));
        assert!(output.contains("return this._setPresenter_2(args[0]);"));
        assert!(output.contains("return this._setPresenter_1(args[0]);"));
        assert!(!output.contains("typeof args[0] !== 'string'"));
    }

    #[test]
    fn same_arity_runtime_class_branch_accepts_projected_objects() {
        let presenter_kind = method(
            "appWindowPresenterKind",
            "AppWindowPresenterKind",
            "_IAppWindow.method(26).invoke(this._obj, [DynWinRtValue.i32(appWindowPresenterKind)])",
            JsArgumentKind::Number,
        );
        let presenter = method(
            "appWindowPresenter",
            "AppWindowPresenter",
            "_IAppWindow.method(25).invoke(this._obj, [(appWindowPresenter == null ? DynWinRtValue.nullValue() : _unwrap(appWindowPresenter))])",
            JsArgumentKind::Object,
        );
        let mut output = String::new();

        render_same_class_overload_js(&mut output, &presenter_kind, &[&presenter]);

        assert!(output.contains("typeof args[0] === 'object'"));
        assert!(output.contains("return this._setPresenter_2(args[0]);"));
        assert!(output.contains("return this._setPresenter_1(args[0]);"));
    }

    #[test]
    fn same_arity_i64_and_number_dispatch_bigint_branch() {
        let number = method(
            "value",
            "number",
            "_ITest.method(6).invoke(this._obj, [DynWinRtValue.i32(value)])",
            JsArgumentKind::Number,
        );
        let bigint = method(
            "value",
            "bigint",
            "_ITest.method(7).invoke(this._obj, [DynWinRtValue.i64(value)])",
            JsArgumentKind::BigInt { unsigned: false },
        );
        let mut output = String::new();

        render_same_class_overload_js(&mut output, &number, &[&bigint]);

        assert!(output.contains("typeof args[0] === 'bigint'"));
        assert!(!output.contains("typeof args[0] === 'number'"));
        assert!(output.contains("return this._setPresenter_2(args[0]);"));
        assert!(output.contains("return this._setPresenter_1(args[0]);"));
    }

    #[test]
    fn same_arity_u64_and_number_dispatch_number_branch() {
        let bigint = method(
            "value",
            "bigint",
            "_ITest.method(6).invoke(this._obj, [DynWinRtValue.u64(value)])",
            JsArgumentKind::BigInt { unsigned: true },
        );
        let number = method(
            "value",
            "number",
            "_ITest.method(7).invoke(this._obj, [DynWinRtValue.f64(value)])",
            JsArgumentKind::Number,
        );
        let mut output = String::new();

        render_same_class_overload_js(&mut output, &bigint, &[&number]);

        assert!(output.contains("typeof args[0] === 'number'"));
        assert!(!output.contains("typeof args[0] === 'bigint'"));
        assert!(output.contains("return this._setPresenter_2(args[0]);"));
        assert!(output.contains("return this._setPresenter_1(args[0]);"));
    }

    #[test]
    fn same_arity_ibuffer_and_byte_array_dispatch_without_ambiguity() {
        let ibuffer = method(
            "buffer",
            "IBuffer | Uint8Array",
            "_ITest.method(6).invoke(this._obj, [buffer])",
            JsArgumentKind::Buffer {
                wrapper: Some("IBuffer".into()),
                iid_expr: Some("WinGuid.parse('905a0fe0-bc53-11df-8c49-001e4fc686da')".into()),
            },
        );
        let bytes = method(
            "bytes",
            "Uint8Array | number[]",
            "_ITest.method(7).invoke(this._obj, [bytes])",
            JsArgumentKind::ByteArray,
        );
        let mut output = String::new();

        render_same_class_overload_js(&mut output, &ibuffer, &[&bytes]);

        // ByteArray (specificity 40) takes Uint8Array, number[], and DynWinRtArray in Pass 1;
        // IBuffer (specificity 30) is the fallthrough without stealing Uint8Array from ByteArray.
        let dispatch_start = output.find("setPresenter(...args)").unwrap();
        let dispatch = &output[dispatch_start..];
        assert!(
            dispatch.contains("isTypedArray__(args[0], 'Uint8Array') || Array.isArray(args[0])")
        );
        assert!(dispatch.contains("return this._setPresenter_2(args[0]);"));
        assert!(dispatch.contains("return this._setPresenter_1(args[0]);"));

        // 3-way same-arity overload: ByteArray vs IBuffer vs IInputStream.
        // ByteArray owns Uint8Array + number[], IBuffer owns instanceof IBuffer + QI (no isTypedArray),
        // and IInputStream owns instanceof IInputStream + QI.
        let stream = method(
            "stream",
            "IInputStream",
            "_ITest.method(8).invoke(this._obj, [stream])",
            JsArgumentKind::NamedObject {
                name: "IInputStream".into(),
                iid_expr: Some("WinGuid.parse('905a0fe2-bc53-11df-8c49-001e4fc686da')".into()),
            },
        );
        let mut three_way = String::new();
        render_same_class_overload_js(&mut three_way, &stream, &[&bytes, &ibuffer]);
        let three_dispatch = &three_way[three_way.find("setPresenter(...args)").unwrap()..];
        assert!(three_dispatch.contains("args[0] instanceof __DWRT_REF__IBuffer__"));
        assert!(three_dispatch.contains("args[0] instanceof __DWRT_REF__IInputStream__"));
        assert!(
            three_dispatch.contains(
                "_canCast(args[0], WinGuid.parse('905a0fe0-bc53-11df-8c49-001e4fc686da'))"
            )
        );
        // IBuffer branch must NOT claim isTypedArray when competing directly with ByteArray.
        assert!(!three_dispatch.contains(
            "(__DWRT_REF__$isTypedArray__(args[0], 'Uint8Array') || args[0] instanceof __DWRT_REF__IBuffer__)"
        ));
    }

    #[test]
    fn same_arity_ibuffer_and_named_object_routes_uint8array_to_ibuffer() {
        let stream = method(
            "stream",
            "IInputStream",
            "_ITest.method(6).invoke(this._obj, [stream])",
            JsArgumentKind::NamedObject {
                name: "IInputStream".into(),
                iid_expr: Some("WinGuid.parse('905a0fe2-bc53-11df-8c49-001e4fc686da')".into()),
            },
        );
        let ibuffer = method(
            "buffer",
            "IBuffer | Uint8Array",
            "_ITest.method(7).invoke(this._obj, [buffer])",
            JsArgumentKind::Buffer {
                wrapper: Some("IBuffer".into()),
                iid_expr: Some("WinGuid.parse('905a0fe0-bc53-11df-8c49-001e4fc686da')".into()),
            },
        );
        let mut output = String::new();

        render_same_class_overload_js(&mut output, &stream, &[&ibuffer]);

        let dispatch_start = output.find("setPresenter(...args)").unwrap();
        let dispatch = &output[dispatch_start..];
        assert!(dispatch.contains("(__DWRT_REF__$isTypedArray__(args[0], 'Uint8Array') || args[0] instanceof __DWRT_REF__IBuffer__)"));
        assert!(
            dispatch.contains(
                "_canCast(args[0], WinGuid.parse('905a0fe0-bc53-11df-8c49-001e4fc686da'))"
            )
        );
        assert!(dispatch.contains("args[0] instanceof __DWRT_REF__IInputStream__"));
    }

    #[test]
    fn multi_param_ibuffer_vs_byte_array_prefers_lossless_peer_param() {
        let ibuffer_with_tag = ProjectedMethod {
            name: "write".into(),
            doc: None,
            params: vec![
                ProjectedParam {
                    name: "data".into(),
                    ts_type: "IBuffer | Uint8Array".into(),
                    optional: false,
                    delegate_wrap: None,
                },
                ProjectedParam {
                    name: "tag".into(),
                    ts_type: "string".into(),
                    optional: false,
                    delegate_wrap: None,
                },
            ],
            argument_kinds: vec![
                Some(JsArgumentKind::Buffer {
                    wrapper: Some("IBuffer".into()),
                    iid_expr: Some("WinGuid.parse('905a0fe0-bc53-11df-8c49-001e4fc686da')".into()),
                }),
                Some(JsArgumentKind::String),
            ],
            return_type: "void".into(),
            async_kind: AsyncKind::None,
            is_static: false,
            invoke_expr: "_ITest.method(6).invoke(this._obj, [])".into(),
            sync_return_expr: None,
            async_convert_v: None,
            progress_convert: None,
            is_void: true,
            array_return_expr: None,
            delegate_wraps: Vec::new(),
            js_only: false,
            overload_of: None,
            target_cast_iid: None,
        };
        let bytes_with_count = ProjectedMethod {
            name: "write".into(),
            doc: None,
            params: vec![
                ProjectedParam {
                    name: "data".into(),
                    ts_type: "Uint8Array | number[]".into(),
                    optional: false,
                    delegate_wrap: None,
                },
                ProjectedParam {
                    name: "count".into(),
                    ts_type: "number".into(),
                    optional: false,
                    delegate_wrap: None,
                },
            ],
            argument_kinds: vec![
                Some(JsArgumentKind::ByteArray),
                Some(JsArgumentKind::Number),
            ],
            return_type: "void".into(),
            async_kind: AsyncKind::None,
            is_static: false,
            invoke_expr: "_ITest.method(7).invoke(this._obj, [])".into(),
            sync_return_expr: None,
            async_convert_v: None,
            progress_convert: None,
            is_void: true,
            array_return_expr: None,
            delegate_wraps: Vec::new(),
            js_only: false,
            overload_of: None,
            target_cast_iid: None,
        };
        let mut output = String::new();

        render_same_class_overload_js(&mut output, &ibuffer_with_tag, &[&bytes_with_count]);

        let dispatch_start = output.find("write(...args)").unwrap();
        let dispatch = &output[dispatch_start..];
        // Lossless param 1 (number vs string) must resolve the overloads so
        // `write(new Uint8Array([1]), "hello")` routes to the IBuffer overload!
        assert!(dispatch.contains("typeof args[1] === 'number'"));
        assert!(!dispatch.contains("isTypedArray__"));
    }
}

/// Generate a JS dispatcher uniting a main class method with required-interface overloads
/// across all arities (`<`, `==`, `>`) and releasing temporary `IFoo.from(...)` views.
pub(super) fn render_overload_dispatcher_js(
    out: &mut String,
    main_method: &ProjectedMethod,
    overloads: &[(&ProjectedMethod, &str)],
    class_name: &str,
) {
    render_same_class_overload_with_extras_js(out, main_method, &[], overloads, class_name);
}
