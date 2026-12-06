// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Member, overload, and asynchronous JavaScript emitters.

use crate::codegen::winrt::javascript::ir::*;
use crate::codegen::winrt::javascript::signature::ref_marker;

// ======================================================================
// Async & method body scaffolding
// ======================================================================

pub(super) fn emit_method_body(out: &mut String, method: &ProjectedMethod) {
    emit_delegate_wraps(out, method);

    match &method.async_kind {
        AsyncKind::None => {
            let indent = if let Some(ref iid) = method.target_cast_iid {
                out.push_str(&format!(
                    "        const __target = this._obj.cast({iid});\n        try {{\n"
                ));
                "            "
            } else {
                "        "
            };
            if let Some(ref arr_expr) = method.array_return_expr {
                out.push_str(&format!("{indent}return {arr_expr};\n"));
            } else if method.is_void {
                out.push_str(&format!("{indent}{};\n", method.invoke_expr));
            } else if let Some(ref ret) = method.sync_return_expr {
                out.push_str(&format!("{indent}return {ret};\n"));
            }
            if method.target_cast_iid.is_some() {
                out.push_str("        } finally {\n            __target.release();\n        }\n");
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

fn emit_op_acquisition(out: &mut String, invoke_expr: &str, target_cast_iid: Option<&str>) {
    if let Some(iid) = target_cast_iid {
        out.push_str("        let _op;\n");
        out.push_str(&format!(
            "        {{\n            const __target = this._obj.cast({iid});\n            try {{\n                _op = {invoke_expr};\n            }} finally {{\n                __target.release();\n            }}\n        }}\n"
        ));
    } else {
        out.push_str(&format!("        const _op = {};\n", invoke_expr));
    }
}

pub(super) fn emit_abortable_async_body(
    out: &mut String,
    invoke_expr: &str,
    convert_v_expr: &str,
    is_action: bool,
    target_cast_iid: Option<&str>,
) {
    out.push_str("        if (signal?.aborted) throw signal.reason;\n");
    emit_op_acquisition(out, invoke_expr, target_cast_iid);
    out.push_str("        const _onAbort = signal ? () => { try { _op.cancel(); } catch (_ce) { /* cancel after completion is a no-op per WinRT spec */ } } : undefined;\n");
    out.push_str("        try {\n");
    out.push_str("            if (_onAbort) { signal.addEventListener('abort', _onAbort, { once: true }); if (signal.aborted) _onAbort(); }\n");
    if is_action {
        out.push_str("            await _op.toPromise();\n");
        out.push_str("            return;\n");
    } else {
        out.push_str("            const _v = await _op.toPromise();\n");
        out.push_str(&format!("            return {};\n", convert_v_expr));
    }
    out.push_str("        } catch (_e) {\n");
    out.push_str("            if (signal?.aborted) throw signal.reason;\n");
    out.push_str("            throw _e;\n");
    out.push_str("        } finally {\n");
    out.push_str("            if (_onAbort) signal.removeEventListener('abort', _onAbort);\n");
    out.push_str("            _op.release();\n");
    out.push_str("        }\n");
}

pub(super) fn emit_with_progress_body(
    out: &mut String,
    invoke_expr: &str,
    inner_convert: &str,
    is_action: bool,
    progress_convert: Option<&str>,
    target_cast_iid: Option<&str>,
) {
    out.push_str("        if (signal?.aborted) {\n");
    out.push_str("            const _rej = Promise.reject(signal.reason);\n");
    out.push_str("            _rej.catch(() => {});\n");
    out.push_str("            return Object.assign(_rej, {\n");
    out.push_str("                progress(_cb) { return this; },\n");
    out.push_str("                toPromise() { return _rej; },\n");
    out.push_str("                cancel() {},\n");
    out.push_str("            });\n");
    out.push_str("        }\n");
    emit_op_acquisition(out, invoke_expr, target_cast_iid);
    out.push_str("        const _onAbort = signal ? () => { try { _op.cancel(); } catch (_ce) { /* cancel after completion is a no-op per WinRT spec */ } } : undefined;\n");
    out.push_str("        if (_onAbort) { signal.addEventListener('abort', _onAbort, { once: true }); if (signal.aborted) _onAbort(); }\n");
    let then_expr = if is_action {
        "() => undefined".to_string()
    } else {
        format!("(_v) => {}", inner_convert)
    };
    out.push_str(&format!(
        "        const _wrap = (p) => p.then({then}, (_e) => {{ if (signal?.aborted) throw signal.reason; throw _e; }}).finally(() => {{ if (_onAbort) signal.removeEventListener('abort', _onAbort); }});\n",
        then = then_expr
    ));
    out.push_str("        const _promise = _wrap(_op.toPromise());\n");
    out.push_str("        return Object.assign(_promise, {\n");
    // Wrap progress callback to convert raw DynWinRtValue to the projected type
    if let Some(p_conv) = progress_convert {
        out.push_str(&format!(
            "            progress(cb) {{ _op.onProgress((_p) => cb({})); return this; }},\n",
            p_conv
        ));
    } else {
        out.push_str("            progress(cb) { _op.onProgress(cb); return this; },\n");
    }
    out.push_str("            toPromise() { return _promise; },\n");
    out.push_str("            cancel() { try { _op.cancel(); } catch (_ce) { /* cancel after completion is a no-op per WinRT spec */ } },\n");
    out.push_str("        });\n");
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

pub(super) fn inject_unwrap(code: String) -> String {
    if !code.contains("_unwrap(") {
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
    match last_import_end {
        Some(insert_at) => {
            let mut out = String::with_capacity(code.len() + 64);
            out.push_str(&code[..insert_at]);
            out.push_str("const _unwrap = (x) => x?._obj ?? x;\n");
            out.push_str(&code[insert_at..]);
            out
        }
        None => code,
    }
}

pub(super) fn inject_can_cast(code: String) -> String {
    if !code.contains("_canCast(") {
        return code;
    }
    let helper = "const _canCast = (x, iid) => {\n\
    const raw = x?._obj ?? x;\n\
    if (raw == null || typeof raw.cast !== 'function' || (typeof raw.isNull === 'function' && raw.isNull())) return false;\n\
    try { const v = raw.cast(iid); if (typeof v?.release === 'function') v.release(); return true; } catch { return false; }\n\
};\n";
    let mut last_import_end: Option<usize> = None;
    let mut cursor = 0usize;
    for line in code.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("import ") || trimmed.starts_with("import{") {
            last_import_end = Some(cursor + line.len());
        }
        cursor += line.len();
    }
    match last_import_end {
        Some(insert_at) => {
            let mut out = String::with_capacity(code.len() + helper.len());
            out.push_str(&code[..insert_at]);
            out.push_str(helper);
            out.push_str(&code[insert_at..]);
            out
        }
        None => code,
    }
}

pub(super) fn inject_unsigned_flags(code: String, name: &str) -> String {
    if name.is_empty() || !code.contains(&format!("{name}(")) {
        return code;
    }
    let helper = format!(
        "const {name} = (value) => {{\n\
    if (typeof value !== 'number' || value % 1 !== 0 || value < -2147483648 || value > 4294967295) {{\n\
        throw new TypeError('UInt32 flags value must be an integer from -2147483648 through 4294967295');\n\
    }}\n\
    return value < 0 ? value + 4294967296 : value;\n\
}};\n"
    );
    let mut last_import_end: Option<usize> = None;
    let mut cursor = 0usize;
    for line in code.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("import ") || trimmed.starts_with("import{") {
            last_import_end = Some(cursor + line.len());
        }
        cursor += line.len();
    }
    match last_import_end {
        Some(insert_at) => {
            let mut out = String::with_capacity(code.len() + helper.len());
            out.push_str(&code[..insert_at]);
            out.push_str(&helper);
            out.push_str(&code[insert_at..]);
            out
        }
        None => code,
    }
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
        Some(JsArgumentKind::ByteArray) => 40,
        Some(JsArgumentKind::Struct(fields)) => 30 + fields.len().min(9),
        Some(
            JsArgumentKind::Array
            | JsArgumentKind::NamedObject { .. }
            | JsArgumentKind::Map { .. }
            | JsArgumentKind::Vector { .. }
            | JsArgumentKind::Delegate,
        ) => 30,
        Some(
            JsArgumentKind::String
            | JsArgumentKind::Number
            | JsArgumentKind::BigInt { .. }
            | JsArgumentKind::Boolean
            | JsArgumentKind::Object,
        ) => 20,
        None => 10,
    }
}

fn is_object_like_kind(kind: Option<&JsArgumentKind>) -> bool {
    matches!(
        kind,
        Some(
            JsArgumentKind::ByteArray
                | JsArgumentKind::Array
                | JsArgumentKind::NamedObject { .. }
                | JsArgumentKind::Map { .. }
                | JsArgumentKind::Vector { .. }
                | JsArgumentKind::Struct(_)
                | JsArgumentKind::Delegate
                | JsArgumentKind::Object
        )
    )
}

fn kind_qi_iid(kind: Option<&JsArgumentKind>) -> Option<&str> {
    match kind {
        Some(
            JsArgumentKind::NamedObject { iid_expr, .. }
            | JsArgumentKind::Map { iid_expr, .. }
            | JsArgumentKind::Vector { iid_expr, .. },
        ) => iid_expr.as_deref(),
        _ => None,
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
            let competes_with_number = peer_kinds
                .iter()
                .any(|peer| matches!(peer, Some(JsArgumentKind::Number)));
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
            let competes_with_array = peer_kinds.iter().any(|peer| {
                matches!(
                    peer,
                    Some(JsArgumentKind::Array | JsArgumentKind::Vector { .. })
                )
            });
            if competes_with_array {
                Some(format!("{arg} instanceof Uint8Array"))
            } else {
                Some(format!(
                    "({arg} instanceof Uint8Array || Array.isArray({arg}) || {arg} instanceof DynWinRtArray)"
                ))
            }
        }
        JsArgumentKind::Array => Some(format!(
            "(Array.isArray({arg}) || {arg} instanceof DynWinRtArray)"
        )),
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
        JsArgumentKind::Vector { wrapper, iid_expr } => {
            let competes_with_object = peer_kinds.iter().any(|peer| is_object_like_kind(*peer));
            if competes_with_object {
                let mut parts = vec![format!("Array.isArray({arg})")];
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
                        "({arg} === null || Array.isArray({arg}) || {arg} instanceof {} || {arg} instanceof DynWinRtValue)",
                        ref_marker(name)
                    )),
                    None => Some(format!(
                        "({arg} === null || Array.isArray({arg}) || {arg} instanceof DynWinRtValue)"
                    )),
                }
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
        JsArgumentKind::Struct(fields) => {
            let has_non_struct_object_peer = peer_kinds.iter().any(|peer| {
                is_object_like_kind(*peer) && !matches!(peer, Some(JsArgumentKind::Struct(_)))
            });
            let wrapper_exclusion = if has_non_struct_object_peer {
                format!(
                    " && !('_obj' in {arg}) && !Array.isArray({arg}) && !({arg} instanceof Uint8Array) && !({arg} instanceof Map)"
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
    }
}

fn kind_distinguishes(current: Option<&JsArgumentKind>, peer: Option<&JsArgumentKind>) -> bool {
    match (current, peer) {
        (None, None) => false,
        (Some(a), Some(b)) if a == b => false,
        (Some(JsArgumentKind::BigInt { .. }), Some(JsArgumentKind::BigInt { .. })) => false,
        (Some(JsArgumentKind::Object), other) if is_object_like_kind(other) => false,
        (Some(JsArgumentKind::Struct(fields)), Some(JsArgumentKind::Struct(other))) => {
            fields.iter().any(|field| !other.contains(field))
        }
        (Some(_), _) => true,
        (None, Some(other)) => !matches!(other, JsArgumentKind::Object),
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

fn is_lossy_distinction(current: Option<&JsArgumentKind>, peer: Option<&JsArgumentKind>) -> bool {
    let pair_overlaps = |a: Option<&JsArgumentKind>, b: Option<&JsArgumentKind>| {
        matches!(
            (a, b),
            (
                Some(JsArgumentKind::ByteArray),
                Some(JsArgumentKind::Array | JsArgumentKind::Vector { .. })
            ) | (
                Some(JsArgumentKind::BigInt { .. }),
                Some(JsArgumentKind::Number)
            )
        )
    };
    pair_overlaps(current, peer) || pair_overlaps(peer, current)
}

fn same_arity_condition(
    candidate: &DispatchCandidate<'_>,
    peers: &[&DispatchCandidate<'_>],
    allow_qi_probe: bool,
) -> Option<(String, bool)> {
    if peers.is_empty() {
        return Some((String::new(), false));
    }
    let mut unresolved: Vec<&DispatchCandidate<'_>> = peers.to_vec();
    let mut clauses = Vec::new();
    let mut used_qi_probe = false;

    // Pass 1: resolve peers using lossless parameter distinctions first so that
    // narrowing checks (e.g., `ByteArray` -> `Uint8Array` vs `Array`, or `BigInt` ->
    // `typeof === 'bigint'` vs `Number`) do not reject valid inputs (`number[]` for
    // `Byte[]`, safe integer for `i64`/`u64`) when another parameter position already
    // distinguishes the overloads.
    // Pass 2: fall back to narrowing tie-breakers only for peers still unresolved.
    for allow_lossy in [false, true] {
        for param_index in 0..candidate.required_count {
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
            let peer_kinds: Vec<Option<&JsArgumentKind>> = distinguished
                .iter()
                .map(|peer| peer.kind_at(param_index))
                .collect();
            if let Some(kind) = current {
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
                unresolved.retain(|peer| {
                    peer.kind_at(param_index)
                        .is_none_or(|kind| !negated_kinds.contains(&kind))
                });
            }
        }
    }
    if unresolved.is_empty() {
        Some((clauses.join(" && "), used_qi_probe))
    } else {
        None
    }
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
            let obj_expr = if candidate.method.is_static {
                format!("{class_name}.s_{iface_name}()")
            } else {
                "this._obj".to_string()
            };
            let iface_ref = ref_marker(iface_name);
            let release = ref_marker("releaseProjected");
            out.push_str(&format!(
                "{indent}const _view = {iface_ref}.from({obj_expr});\n\
                 {indent}try {{\n\
                 {indent}    return _view.{method_name}({args});\n\
                 {indent}}} finally {{\n\
                 {indent}    {release}(_view);\n\
                 {indent}}}\n"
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

        // Pass 1: exact `instanceof` / primitive / collection / struct checks.
        // Queue candidates that also have a QueryInterface fallback for Pass 2
        // (before the bucket's fallthrough) so implementing/derived WinRT objects
        // and raw DynWinRtValues still match their target interface/base class.
        let mut qi_fallbacks: Vec<(usize, String)> = Vec::new();
        let last_idx = bucket.len() - 1;

        for idx in 0..last_idx {
            let candidate = &bucket[idx];
            let peers: Vec<&DispatchCandidate<'_>> = bucket[idx + 1..].iter().collect();

            let Some((type_cond, _)) = same_arity_condition(candidate, &peers, false) else {
                continue;
            };
            let mut conditions = build_arity_prefix(true);
            if !type_cond.is_empty() {
                conditions.push(type_cond);
            }
            let cond = conditions.join(" && ");
            out.push_str(&format!("        if ({cond}) {{\n"));
            emit_dispatch_call(out, "            ", candidate, &primary.name, class_name);
            out.push_str("        }\n");

            if let Some((qi_cond, true)) = same_arity_condition(candidate, &peers, true) {
                let mut qi_conditions = build_arity_prefix(true);
                if !qi_cond.is_empty() {
                    qi_conditions.push(qi_cond);
                }
                qi_fallbacks.push((idx, qi_conditions.join(" && ")));
            }
        }

        // Pass 2: QueryInterface probes after all exact checks fail, before bucket fallthrough.
        for (idx, cond) in qi_fallbacks {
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
