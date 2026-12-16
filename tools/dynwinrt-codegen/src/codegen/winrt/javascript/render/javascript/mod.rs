// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! JS renderer: emits plain ESM JavaScript from the projected IR.
//!
//! At the end of render(), we post-process the ESM output into CJS with
//! lazy sibling requires. This keeps the projection layer simple (still emits
//! ESM shapes) while giving consumers fast startup.

pub(crate) mod commonjs;
pub(crate) mod helpers;

use crate::codegen::winrt::javascript::JavaScriptModuleFormat;
use crate::codegen::winrt::javascript::ir::*;
use crate::codegen::winrt::javascript::signature::{
    REF_MARKER_PREFIX, REF_MARKER_SUFFIX, enum_type_export_name, interface_method_call,
    interface_mixin_export_name, ref_marker,
};

use commonjs::{convert_to_cjs_with_lazy, resolve_ref_markers};
use helpers::{
    emit_method_body, inject_js_helpers, inject_unsigned_flags, render_jsdoc,
    render_overload_dispatcher_js, render_same_class_overload_with_extras_js,
};

fn collect_ref_markers(body: &str) -> std::collections::HashSet<&str> {
    let prefix = crate::codegen::winrt::javascript::signature::REF_MARKER_PREFIX;
    let suffix = crate::codegen::winrt::javascript::signature::REF_MARKER_SUFFIX;
    let mut found = std::collections::HashSet::new();
    let mut cursor = 0usize;
    while let Some(rel) = body[cursor..].find(prefix) {
        let name_start = cursor + rel + prefix.len();
        let rest = &body[name_start..];
        let Some(suffix_pos) = rest.find(suffix) else {
            break;
        };
        let name = &rest[..suffix_pos];
        if !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
        {
            found.insert(name);
            cursor = name_start + suffix_pos + suffix.len();
        } else {
            cursor = name_start;
        }
    }
    found
}

/// Returns true if `i` (which MUST already be a valid UTF-8 char boundary, e.g.
/// after matching an ASCII prefix on `bytes[i..]`) is not immediately preceded
/// by a JS identifier character.
fn is_left_ident_boundary(text: &str, i: usize) -> bool {
    i == 0
        || !text[..i]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '$')
}

/// Collect JS identifier tokens appearing in executable code (skipping `//` and
/// `/* ... */` comments while respecting string literals) so native ESM and CJS
/// output only import symbols that are genuinely referenced by the rendered body.
/// Fully UTF-8 safe for non-ASCII comments, strings, and Unicode identifiers.
fn collect_js_code_identifiers(code: &str) -> std::collections::HashSet<&str> {
    let mut idents = std::collections::HashSet::new();
    visit_js_code_identifiers(code, |_, ident| {
        idents.insert(ident);
    });
    idents
}

pub(crate) fn visit_js_code_identifiers<'a>(code: &'a str, mut visit: impl FnMut(usize, &'a str)) {
    let bytes = code.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    while i < len {
        let b = bytes[i];
        // Line comment
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment (including JSDoc)
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }
        // Single- or double-quoted string literal (skip so URLs like 'https://...' aren't comments)
        if b == b'\'' || b == b'"' {
            let quote = b;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(len);
                } else if bytes[i] == quote {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        if b.is_ascii_alphanumeric() || b == b'_' || b == b'$' {
            let start = i;
            i += 1;
            while i < len {
                let c = bytes[i];
                if c < 0x80 {
                    if c.is_ascii_alphanumeric() || c == b'_' || c == b'$' {
                        i += 1;
                    } else {
                        break;
                    }
                } else if let Some(ch) = code[i..].chars().next()
                    && ch.is_alphanumeric()
                {
                    i += ch.len_utf8();
                } else {
                    break;
                }
            }
            visit(start, &code[start..i]);
            continue;
        }
        if b >= 0x80 {
            if let Some(ch) = code[i..].chars().next() {
                if ch.is_alphanumeric() {
                    let start = i;
                    i += ch.len_utf8();
                    while i < len {
                        let c = bytes[i];
                        if c < 0x80 {
                            if c.is_ascii_alphanumeric() || c == b'_' || c == b'$' {
                                i += 1;
                            } else {
                                break;
                            }
                        } else if let Some(next_ch) = code[i..].chars().next()
                            && next_ch.is_alphanumeric()
                        {
                            i += next_ch.len_utf8();
                        } else {
                            break;
                        }
                    }
                    visit(start, &code[start..i]);
                    continue;
                }
                i += ch.len_utf8();
                continue;
            }
        }
        i += 1;
    }
}

/// Render a projected file using the default CommonJS format with lazy sibling requires.
pub fn render(file: &ProjectedFile) -> String {
    render_with_format(file, JavaScriptModuleFormat::Cjs)
}

/// Render a projected file in the requested JavaScript module format (`cjs` or `esm`).
pub fn render_with_format(file: &ProjectedFile, format: JavaScriptModuleFormat) -> String {
    match format {
        JavaScriptModuleFormat::Cjs => {
            let esm = render_esm(file);
            // Runtime imports are anything declared with `is_runtime_package: true`
            // (default `@microsoft/dynwinrt`, or whatever `--import-name` set).
            // We can't infer this from the source path — `--import-name ./runtime.js`
            // is a valid override that would otherwise get classified as a sibling
            // and wrapped in the lazy loader.
            let mut runtime_sources: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            for imp in &file.imports {
                if imp.is_runtime_package {
                    runtime_sources.insert(imp.from.clone());
                }
            }
            convert_to_cjs_with_lazy(&esm, &runtime_sources)
        }
        JavaScriptModuleFormat::Esm => render_native_esm(file),
    }
}

const LIFETIME_HELPER_SYMBOLS: &[&str] = &[
    "assertSyncCallback",
    "defineSymbolDispose",
    "castProjectedValueBorrowed",
    "castProjectedValueOwned",
    "trackProjectedValue",
    "withoutProjectedLifetimeScope",
    "releaseProjected",
    "withTemporaryCast",
    "installInterfaceMixin",
    "bindMethodHandle",
    "withOwnedInputs",
    "withActivationFactory",
    "boxOwnedObject",
    "awaitAbortableAsync",
    "createProgressAsync",
    "createEventUnsubscribe",
    "createOnceEvent",
    "removeEventToken",
    "ev",
    "createWinRtMapIterMeta",
    "iterateWinRtMap",
    "projectOwnedDelegate",
    "projectOwnedDelegateArray",
    "projectOwnedArrayValue",
    "consumeOwnedArrayValue",
    "projectOwnedOutputs",
    "isTypedArray",
    "impl",
    "getCompositionOwner",
    "disposeComposition",
    "disposeCompositionOwner",
    "disposeComposedInstance",
    "disposeClosableComposedInstance",
    "withBaseCast",
    "assertNoNativeOverrides",
    "composeWinRtSubclass",
    "ovrOwnedArray",
    "ovrSync",
];

const DELEGATE_LIFETIME_HELPER_SYMBOLS: &[&str] = &[
    "withOwnedInputs",
    "castProjectedValueBorrowed",
    "castProjectedValueOwned",
    "trackProjectedValue",
    "withoutProjectedLifetimeScope",
    "releaseProjected",
    "projectOwnedDelegate",
    "projectOwnedDelegateArray",
    "projectOwnedArrayValue",
    "consumeOwnedArrayValue",
    "projectOwnedOutputs",
    "isTypedArray",
    "impl",
];

const RUNTIME_CLASS_HELPER_SYMBOLS: &[&str] = &[
    "registerRuntimeClass",
    "projectOwnedObject",
    "projectBorrowedObject",
    "projectOwnedClass",
    "projectBorrowedClass",
];

/// Internal runtime helper symbols emitted exclusively by `render/javascript/mod.rs`.
/// Whenever a module declares or imports a WinRT symbol with one of these names
/// (e.g. a custom class named `installInterfaceMixin` or `ev`), the helper is
/// imported under a collision-free single-underscore alias (`_dwrt_<name>`) so
/// neither ESM nor CJS produces duplicate declarations or shadowed bindings.
const ALIASED_HELPER_SYMBOLS: &[&str] = &[
    "installInterfaceMixin",
    "ev",
    "registerRuntimeClass",
    "defineSymbolDispose",
    "disposeComposedInstance",
    "disposeClosableComposedInstance",
    "iterateWinRtMap",
];

struct HelperAliasMap {
    aliases: std::collections::HashMap<&'static str, String>,
}

impl HelperAliasMap {
    fn for_file(file: &ProjectedFile) -> Self {
        let mut bindings: std::collections::HashSet<String> = std::collections::HashSet::new();
        for sym in file.public_exports() {
            bindings.insert(sym);
        }
        for sym in file.internal_exports() {
            bindings.insert(sym);
        }
        for iid in &file.iid_consts {
            bindings.insert(iid.name.clone());
        }
        for reg in &file.registrations {
            bindings.insert(reg.accessor_name.clone());
        }
        for imp in &file.imports {
            if !imp.dts_only {
                for sym in &imp.symbols {
                    bindings.insert(sym.clone());
                }
            }
        }
        for s in &file.structs {
            bindings.insert(s.name.clone());
            bindings.insert(format!("pack{}", s.name));
            bindings.insert(format!("unpack{}", s.name));
            bindings.insert(format!("{}_Type", s.name));
        }
        for c in &file.classes {
            bindings.insert(c.name.clone());
            for ri in &c.required_ifaces {
                bindings.insert(ri.name.clone());
            }
        }
        for i in &file.ifaces {
            bindings.insert(i.name.clone());
        }
        for e in &file.enums {
            bindings.insert(e.name.clone());
        }
        for d in &file.delegates {
            bindings.insert(d.name.clone());
        }

        let mut aliases = std::collections::HashMap::new();
        for &sym in ALIASED_HELPER_SYMBOLS {
            if bindings.contains(sym) {
                // Single leading underscore so the alias contains no `__`
                // and remains compatible with `REF_MARKER_SUFFIX` (`"__"`).
                let base = format!("_dwrt_{sym}");
                let mut candidate = base.clone();
                let mut suffix = 2usize;
                while bindings.contains(&candidate) {
                    candidate = format!("{base}_{suffix}");
                    suffix += 1;
                }
                bindings.insert(candidate.clone());
                aliases.insert(sym, candidate);
            }
        }
        Self { aliases }
    }

    fn local_name<'a>(&'a self, raw: &'static str) -> &'a str {
        self.aliases.get(raw).map(String::as_str).unwrap_or(raw)
    }

    fn marker(&self, raw: &'static str) -> String {
        ref_marker(self.local_name(raw))
    }

    fn import_spec(&self, raw: &'static str) -> String {
        let local = self.local_name(raw);
        if local == raw {
            raw.to_string()
        } else {
            format!("{raw} as {local}")
        }
    }
}

fn allocate_unique_helper_ident(
    reserved: &mut std::collections::HashSet<String>,
    base: &str,
    paired_cache: bool,
) -> (String, String) {
    let mut candidate = base.to_string();
    let mut suffix = 2usize;
    loop {
        let cache = format!("_c{candidate}");
        let ok = !reserved.contains(&candidate) && (!paired_cache || !reserved.contains(&cache));
        if ok {
            reserved.insert(candidate.clone());
            if paired_cache {
                reserved.insert(cache.clone());
            }
            return (candidate, cache);
        }
        candidate = format!("{base}_{suffix}");
        suffix += 1;
    }
}

fn short_enum_ident_from_inline_call(expr: &str) -> String {
    let after = expr
        .strip_prefix("DynWinRtType.enumType(")
        .unwrap_or("")
        .trim_start();
    let quote = after.as_bytes().first().copied();
    let raw = if matches!(quote, Some(b'\'' | b'"')) {
        let q = quote.unwrap() as char;
        after[1..].split(q).next().unwrap_or("")
    } else {
        ""
    };
    let leaf = raw.rsplit('.').next().unwrap_or(raw);
    let sanitized: String = leaf
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if sanitized.is_empty() {
        "Enum".to_string()
    } else {
        sanitized
    }
}

/// Deduplicate repeated inline `DynWinRtType.enumType(...)` calls and repeated
/// cross-module `__DWRT_REF___enumType_<Name>__(DynWinRtType)` calls within a
/// single module into lazy helpers declared once above the body.
fn deduplicate_module_enum_types(
    body: &str,
    extra_reserved: &std::collections::HashSet<String>,
) -> (String, String) {
    const INLINE_PREFIX: &str = "DynWinRtType.enumType(";
    let shared_prefix = format!("{REF_MARKER_PREFIX}_enumType_");
    let shared_tail = format!("{REF_MARKER_SUFFIX}(DynWinRtType)");

    if !body.contains(INLINE_PREFIX) && !body.contains(&shared_prefix) {
        return (String::new(), body.to_string());
    }

    enum MatchKind {
        Inline,
        Shared(String),
    }

    let bytes = body.as_bytes();
    let inline_prefix_bytes = INLINE_PREFIX.as_bytes();
    let shared_prefix_bytes = shared_prefix.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut spans: Vec<(usize, usize, MatchKind)> = Vec::new();
    let mut inline_order: Vec<String> = Vec::new();
    let mut inline_counts: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    let mut shared_order: Vec<String> = Vec::new();
    let mut shared_counts: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();

    while i < len {
        let b = bytes[i];
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }
        if b == b'\'' || b == b'"' {
            let quote = b;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(len);
                } else if bytes[i] == quote {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        if bytes[i..].starts_with(inline_prefix_bytes) && is_left_ident_boundary(body, i) {
            let mut j = i + inline_prefix_bytes.len();
            let mut depth = 1usize;
            while j < len && depth > 0 {
                let c = bytes[j];
                if c == b'\'' || c == b'"' {
                    let quote = c;
                    j += 1;
                    while j < len {
                        if bytes[j] == b'\\' {
                            j = (j + 2).min(len);
                        } else if bytes[j] == quote {
                            j += 1;
                            break;
                        } else {
                            j += 1;
                        }
                    }
                    continue;
                }
                if c == b'(' {
                    depth += 1;
                } else if c == b')' {
                    depth -= 1;
                }
                j += 1;
            }
            if depth == 0 {
                let expr = &body[i..j];
                let entry = inline_counts.entry(expr.to_string()).or_insert_with(|| {
                    inline_order.push(expr.to_string());
                    0
                });
                *entry += 1;
                spans.push((i, j, MatchKind::Inline));
                i = j;
                continue;
            }
        }
        if bytes[i..].starts_with(shared_prefix_bytes) && is_left_ident_boundary(body, i) {
            let name_start = i + shared_prefix_bytes.len();
            if let Some(rel_tail) = body[name_start..].find(&shared_tail) {
                let name = &body[name_start..name_start + rel_tail];
                if !name.is_empty()
                    && name
                        .chars()
                        .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
                {
                    let end = name_start + rel_tail + shared_tail.len();
                    let entry = shared_counts.entry(name.to_string()).or_insert_with(|| {
                        shared_order.push(name.to_string());
                        0
                    });
                    *entry += 1;
                    spans.push((i, end, MatchKind::Shared(name.to_string())));
                    i = end;
                    continue;
                }
            }
        }
        i += 1;
    }

    let has_repeated_inline = inline_counts.values().any(|&c| c >= 2);
    let has_repeated_shared = shared_counts.values().any(|&c| c >= 2);
    if !has_repeated_inline && !has_repeated_shared {
        return (String::new(), body.to_string());
    }

    let mut reserved: std::collections::HashSet<String> = extra_reserved.clone();
    reserved.extend(
        collect_js_code_identifiers(body)
            .into_iter()
            .map(str::to_string),
    );
    for marker in collect_ref_markers(body) {
        reserved.insert(marker.to_string());
    }

    let mut helpers = String::new();
    let mut inline_replacements: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    for expr in inline_order {
        if inline_counts[&expr] >= 2 {
            let short = short_enum_ident_from_inline_call(&expr);
            let (helper, cache) =
                allocate_unique_helper_ident(&mut reserved, &format!("_et_{short}"), true);
            helpers.push_str(&format!(
                "let {cache};\nconst {helper} = () => ({cache} ??= {expr});\n"
            ));
            inline_replacements.insert(expr, format!("{helper}()"));
        }
    }

    let mut shared_replacements: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    for name in shared_order {
        if shared_counts[&name] >= 2 {
            let short: String = name
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            let base = if short.is_empty() {
                "_et_Enum".to_string()
            } else {
                format!("_et_{short}")
            };
            let (helper, _) = allocate_unique_helper_ident(&mut reserved, &base, false);
            let marker = ref_marker(&enum_type_export_name(&name));
            helpers.push_str(&format!("const {helper} = () => {marker}(DynWinRtType);\n"));
            shared_replacements.insert(name, format!("{helper}()"));
        }
    }

    if helpers.is_empty() {
        return (String::new(), body.to_string());
    }
    helpers.push('\n');

    let mut rewritten = String::with_capacity(body.len());
    let mut cursor = 0usize;
    for (start, end, kind) in spans {
        let replacement = match kind {
            MatchKind::Inline => inline_replacements.get(&body[start..end]),
            MatchKind::Shared(ref name) => shared_replacements.get(name),
        };
        if let Some(rep) = replacement {
            rewritten.push_str(&body[cursor..start]);
            rewritten.push_str(rep);
            cursor = end;
        }
    }
    rewritten.push_str(&body[cursor..]);
    (helpers, rewritten)
}

fn short_type_ident_from_call(expr: &str, prefix: &str, fallback: &str) -> String {
    let after = expr.strip_prefix(prefix).unwrap_or("").trim_start();
    let quote = after.as_bytes().first().copied();
    let raw = if matches!(quote, Some(b'\'' | b'"')) {
        let q = quote.unwrap() as char;
        after[1..].split(q).next().unwrap_or("")
    } else {
        ""
    };
    let leaf = raw.rsplit('.').next().unwrap_or(raw);
    let sanitized: String = leaf
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if sanitized.is_empty() {
        fallback.to_string()
    } else {
        sanitized
    }
}

/// Deduplicate repeated `DynWinRtType.runtimeClass(...)`, `DynWinRtType.structType(...)`,
/// `DynWinRtType.parameterized(...)`, and `DynWinRtType.interface(WinGuid.parse(...))`
/// descriptors across interface registrations and implementation plans in a module.
/// Operates bottom-up (innermost calls first) on the supplied chunks without touching
/// `iid_consts` or runtime method bodies.
fn deduplicate_sig_type_chunks(
    chunks: &mut [String],
    reserved: &mut std::collections::HashSet<String>,
) -> String {
    const TARGETS: &[(&str, &str, &str, usize)] = &[
        ("DynWinRtType.runtimeClass(", "_rt_", "Class", 2),
        ("DynWinRtType.structType(", "_st_", "Struct", 2),
        ("DynWinRtType.parameterized(", "_pt_", "Generic", 2),
        ("DynWinRtType.interface(WinGuid.parse(", "_it_", "Iface", 3),
    ];

    let mut helpers = String::new();
    for &(prefix, helper_prefix, fallback, min_count) in TARGETS {
        if !chunks.iter().any(|c| c.contains(prefix)) {
            continue;
        }
        let mut order: Vec<String> = Vec::new();
        let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        let mut per_chunk_spans: Vec<Vec<(usize, usize)>> = Vec::with_capacity(chunks.len());

        for chunk in chunks.iter() {
            let bytes = chunk.as_bytes();
            let len = bytes.len();
            let mut i = 0usize;
            let mut spans = Vec::new();
            while i < len {
                let b = bytes[i];
                if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
                    i += 2;
                    while i < len && bytes[i] != b'\n' {
                        i += 1;
                    }
                    continue;
                }
                if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
                    i += 2;
                    while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                        i += 1;
                    }
                    i = (i + 2).min(len);
                    continue;
                }
                if b == b'\'' || b == b'"' {
                    let quote = b;
                    i += 1;
                    while i < len {
                        if bytes[i] == b'\\' {
                            i = (i + 2).min(len);
                        } else if bytes[i] == quote {
                            i += 1;
                            break;
                        } else {
                            i += 1;
                        }
                    }
                    continue;
                }
                if bytes[i..].starts_with(prefix.as_bytes()) && is_left_ident_boundary(chunk, i) {
                    let open_paren = chunk[i..].find('(').unwrap();
                    let mut j = i + open_paren + 1;
                    let mut depth = 1usize;
                    while j < len && depth > 0 {
                        let c = bytes[j];
                        if c == b'\'' || c == b'"' {
                            let quote = c;
                            j += 1;
                            while j < len {
                                if bytes[j] == b'\\' {
                                    j = (j + 2).min(len);
                                } else if bytes[j] == quote {
                                    j += 1;
                                    break;
                                } else {
                                    j += 1;
                                }
                            }
                            continue;
                        }
                        if c == b'(' {
                            depth += 1;
                        } else if c == b')' {
                            depth -= 1;
                        }
                        j += 1;
                    }
                    if depth == 0 {
                        let expr = &chunk[i..j];
                        // Avoid matching nested calls of the same prefix; handle outermost.
                        let entry = counts.entry(expr.to_string()).or_insert_with(|| {
                            order.push(expr.to_string());
                            0
                        });
                        *entry += 1;
                        spans.push((i, j));
                        i = j;
                        continue;
                    }
                }
                i += 1;
            }
            per_chunk_spans.push(spans);
        }

        let mut replacements: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        for expr in order {
            if counts[&expr] >= min_count {
                let short = if prefix == "DynWinRtType.interface(WinGuid.parse(" {
                    fallback.to_string()
                } else {
                    short_type_ident_from_call(&expr, prefix, fallback)
                };
                let (helper, cache) = allocate_unique_helper_ident(
                    reserved,
                    &format!("{helper_prefix}{short}"),
                    true,
                );
                helpers.push_str(&format!(
                    "let {cache};\nconst {helper} = () => ({cache} ??= {expr});\n"
                ));
                replacements.insert(expr, format!("{helper}()"));
            }
        }
        if replacements.is_empty() {
            continue;
        }
        for (chunk, spans) in chunks.iter_mut().zip(per_chunk_spans.into_iter()) {
            if spans.is_empty() {
                continue;
            }
            let mut rewritten = String::with_capacity(chunk.len());
            let mut cursor = 0usize;
            for (start, end) in spans {
                if let Some(rep) = replacements.get(&chunk[start..end]) {
                    rewritten.push_str(&chunk[cursor..start]);
                    rewritten.push_str(rep);
                    cursor = end;
                }
            }
            rewritten.push_str(&chunk[cursor..]);
            *chunk = rewritten;
        }
    }
    // For modules with many method signatures (>= 8), hoist `new DynWinRtMethodSig()`
    // and `DynWinRtType.` inside registration/implementation-plan chunks to short
    // local aliases while leaving `iid_consts`, `DynWinRtType.enumType(...)`, and
    // class method bodies untouched.
    let sig_count: usize = chunks
        .iter()
        .map(|c| c.matches("new DynWinRtMethodSig()").count())
        .sum();
    if sig_count >= 6 {
        let (sig_fn, _) = allocate_unique_helper_ident(reserved, "_sig", false);
        helpers.push_str(&format!(
            "const {sig_fn} = () => new DynWinRtMethodSig();\n"
        ));
        let rep = format!("{sig_fn}()");
        for chunk in chunks.iter_mut() {
            if chunk.contains("new DynWinRtMethodSig()") {
                *chunk = chunk.replace("new DynWinRtMethodSig()", &rep);
            }
        }
    }
    let dt_count: usize = chunks
        .iter()
        .map(|c| c.matches("DynWinRtType.").count() - c.matches("DynWinRtType.enumType(").count())
        .sum();
    if dt_count >= 8 {
        let (t_alias, _) = allocate_unique_helper_ident(reserved, "_T", false);
        helpers.push_str(&format!("const {t_alias} = DynWinRtType;\n"));
        let rep = format!("{t_alias}.");
        for chunk in chunks.iter_mut() {
            if chunk.contains("DynWinRtType.") {
                let mut out = String::with_capacity(chunk.len());
                let mut rest = chunk.as_str();
                while let Some(pos) = rest.find("DynWinRtType.") {
                    out.push_str(&rest[..pos]);
                    if rest[pos..].starts_with("DynWinRtType.enumType(") {
                        out.push_str("DynWinRtType.");
                    } else {
                        out.push_str(&rep);
                    }
                    rest = &rest[pos + "DynWinRtType.".len()..];
                }
                out.push_str(rest);
                *chunk = out;
            }
        }
    }
    if !helpers.is_empty() {
        helpers.push('\n');
    }
    helpers
}

fn build_file_body(file: &ProjectedFile, is_cjs: bool, helper_aliases: &HelperAliasMap) -> String {
    let mut members_and_types = String::new();
    let mut impl_support_chunks: Vec<String> = Vec::new();
    for iface in &file.ifaces {
        impl_support_chunks.push(iface.implementation.support_code.clone());
    }

    // Activation factory (if needed)
    if file.needs_activation_factory {
        members_and_types.push_str("const _IActivationFactory = DynWinRtType.registerInterface('IActivationFactory', WinGuid.parse('00000035-0000-0000-c000-000000000046'))\n    .addMethod('ActivateInstance', new DynWinRtMethodSig().addOut(DynWinRtType.object()));\n");
        members_and_types.push_str("let __activateInstance;\nconst __get_ActivateInstance = () => (__activateInstance ??= _IActivationFactory.method(6));\n");
        members_and_types.push('\n');
    }

    // Struct helpers — deduplicate by name
    let mut seen_structs: std::collections::HashSet<String> = std::collections::HashSet::new();
    for s in &file.structs {
        if seen_structs.insert(s.name.clone()) {
            render_struct_js(&mut members_and_types, s);
            members_and_types.push('\n');
        }
    }

    // Classes
    for class in &file.classes {
        render_class_js(&mut members_and_types, class, helper_aliases);

        // Required interface inline wrappers
        for ri in &class.required_ifaces {
            members_and_types.push('\n');
            render_required_iface_js(&mut members_and_types, ri, helper_aliases);
        }
    }

    // Standalone interfaces (without support_code — spliced back after sig dedup)
    let mut iface_bodies: Vec<String> = Vec::with_capacity(file.ifaces.len());
    for iface in &file.ifaces {
        let mut iface_buf = String::new();
        render_iface_class_js(&mut iface_buf, iface, file, helper_aliases);
        iface_bodies.push(iface_buf);
    }

    // Enums
    let mut enums_code = String::new();
    for en in &file.enums {
        render_enum_js(&mut enums_code, en);
    }

    let mut member_idents: std::collections::HashSet<String> =
        collect_js_code_identifiers(&members_and_types)
            .into_iter()
            .map(str::to_string)
            .collect();
    for b in &iface_bodies {
        member_idents.extend(
            collect_js_code_identifiers(b)
                .into_iter()
                .map(str::to_string),
        );
    }
    for s in &impl_support_chunks {
        member_idents.extend(
            collect_js_code_identifiers(s)
                .into_iter()
                .map(str::to_string),
        );
    }
    member_idents.extend(
        collect_js_code_identifiers(&enums_code)
            .into_iter()
            .map(str::to_string),
    );

    let mut file_reserved: std::collections::HashSet<String> = member_idents.clone();
    for marker in collect_ref_markers(&members_and_types) {
        file_reserved.insert(marker.to_string());
    }
    for b in &iface_bodies {
        for marker in collect_ref_markers(b) {
            file_reserved.insert(marker.to_string());
        }
    }
    for s in &impl_support_chunks {
        for marker in collect_ref_markers(s) {
            file_reserved.insert(marker.to_string());
        }
    }
    for imp in &file.imports {
        if !imp.dts_only {
            for sym in &imp.symbols {
                file_reserved.insert(sym.clone());
            }
        }
    }
    for sym in file.public_exports() {
        file_reserved.insert(sym);
    }
    for sym in file.internal_exports() {
        file_reserved.insert(sym);
    }
    for iid in &file.iid_consts {
        file_reserved.insert(iid.name.clone());
    }
    for alias in helper_aliases.aliases.values() {
        file_reserved.insert(alias.clone());
    }

    let mut regs_code = String::new();
    for reg in &file.registrations {
        if !reg.exported && !member_idents.contains(reg.accessor_name.as_str()) {
            continue;
        }
        if reg.shared_from_module.is_some() {
            if is_cjs {
                let base = reg
                    .accessor_name
                    .strip_prefix("_m")
                    .unwrap_or(&reg.accessor_name);
                let (cache, _) =
                    allocate_unique_helper_ident(&mut file_reserved, &format!("_rm_{base}"), false);
                let marker = ref_marker(&reg.accessor_name);
                regs_code.push_str(&format!(
                    "let {cache};\nconst {} = (s) => ({cache} ??= {marker})(s);\n\n",
                    reg.accessor_name
                ));
            }
        } else {
            regs_code.push_str(&reg.inline_code);
            regs_code.push('\n');
        }
    }

    // Deduplicate repeated runtimeClass/structType/parameterized/interface
    // descriptors across registrations + interface implementation plans.
    file_reserved.extend(
        collect_js_code_identifiers(&regs_code)
            .into_iter()
            .map(str::to_string),
    );
    for marker in collect_ref_markers(&regs_code) {
        file_reserved.insert(marker.to_string());
    }
    let mut sig_chunks = Vec::with_capacity(1 + impl_support_chunks.len());
    sig_chunks.push(regs_code);
    sig_chunks.extend(impl_support_chunks);
    let sig_helpers = deduplicate_sig_type_chunks(&mut sig_chunks, &mut file_reserved);
    let mut sig_iter = sig_chunks.into_iter();
    let mut regs_code = sig_iter.next().unwrap();

    // For standalone interfaces with long parameterized names (e.g. `IVector_..._g...`),
    // alias `_m<LongName>` to a short local `_m` inside the class body so every
    // vtable call uses `_m(6)` instead of repeating a 90-char identifier 18 times.
    for (iface, body_chunk) in file.ifaces.iter().zip(iface_bodies.iter_mut()) {
        if iface.has_parameterized_cast && iface.name.len() > 30 {
            let full_accessor = format!("_m{}", iface.name);
            let call_needle = format!("{full_accessor}(");
            if body_chunk.matches(&call_needle).count() >= 3 {
                let (short_alias, _) =
                    allocate_unique_helper_ident(&mut file_reserved, "_m", false);
                *body_chunk = body_chunk.replace(&call_needle, &format!("{short_alias}("));
                regs_code.push_str(&format!("const {short_alias} = {full_accessor};\n\n"));
            }
        }
    }

    let mut rest = String::with_capacity(
        sig_helpers.len() + regs_code.len() + members_and_types.len() + enums_code.len() + 1024,
    );
    rest.push_str(&sig_helpers);
    rest.push_str(&regs_code);
    rest.push_str(&members_and_types);
    for (support, body_chunk) in sig_iter.zip(iface_bodies.into_iter()) {
        rest.push_str(&support);
        rest.push('\n');
        rest.push_str(&body_chunk);
    }
    rest.push_str(&enums_code);

    // IID consts — omit unreferenced private `IID_*` constants so modules
    // don't pay WinGuid.parse() / parameterized IID calls at load time for
    // inputs handled natively or pruned/shared registrations.
    let used_idents = collect_js_code_identifiers(&rest);
    let used_markers = collect_ref_markers(&rest);
    let mut body = String::with_capacity(rest.len() + file.iid_consts.len() * 80);
    let mut emitted_iid = false;
    for iid in &file.iid_consts {
        if !iid.exported
            && !used_idents.contains(iid.name.as_str())
            && !used_markers.contains(iid.name.as_str())
        {
            continue;
        }
        let prefix = if iid.exported {
            "export const"
        } else {
            "const"
        };
        body.push_str(&format!("{} {} = {};\n", prefix, iid.name, iid.rhs_expr));
        emitted_iid = true;
    }
    if emitted_iid {
        body.push('\n');
    }
    body.push_str(&rest);

    let (enum_helpers, rewritten_body) = deduplicate_module_enum_types(&body, &file_reserved);
    if enum_helpers.is_empty() {
        rewritten_body
    } else {
        let mut out = String::with_capacity(enum_helpers.len() + rewritten_body.len());
        out.push_str(&enum_helpers);
        out.push_str(&rewritten_body);
        out
    }
}

fn build_delegate_body(file: &ProjectedFile) -> String {
    let mut body = String::new();
    for structure in &file.structs {
        render_struct_js(&mut body, structure);
    }
    for d in &file.delegates {
        body.push_str(&format!("export const IID_{} = {};\n", d.name, d.iid_rhs));
        if d.has_param_types {
            body.push_str(&format!(
                "export const {}_PARAM_TYPES = {};\n",
                d.name, d.param_types_expr
            ));
        }
        body.push_str(&d.projection.support_code);
        body.push_str(&d.projection.factory_body);
    }
    let mut extra_reserved = std::collections::HashSet::new();
    for imp in &file.imports {
        if !imp.dts_only {
            for sym in &imp.symbols {
                extra_reserved.insert(sym.clone());
            }
        }
    }
    for sym in file.public_exports() {
        extra_reserved.insert(sym);
    }
    for sym in file.internal_exports() {
        extra_reserved.insert(sym);
    }
    let (enum_helpers, rewritten_body) = deduplicate_module_enum_types(&body, &extra_reserved);
    if enum_helpers.is_empty() {
        rewritten_body
    } else {
        let mut out = String::with_capacity(enum_helpers.len() + rewritten_body.len());
        out.push_str(&enum_helpers);
        out.push_str(&rewritten_body);
        out
    }
}

/// Render a projected file as pure tree-shakable native ESM JavaScript with
/// zero `require()` calls, zero `__get_*` wrappers, and pruned unused imports.
fn render_native_esm(file: &ProjectedFile) -> String {
    let is_delegate = !file.delegates.is_empty();
    let helper_aliases = HelperAliasMap::for_file(file);
    let raw_body = if is_delegate {
        build_delegate_body(file)
    } else {
        build_file_body(file, false, &helper_aliases)
    };
    let body_markers = collect_ref_markers(&raw_body);
    let lifetime_candidates = if is_delegate {
        DELEGATE_LIFETIME_HELPER_SYMBOLS
    } else {
        LIFETIME_HELPER_SYMBOLS
    };
    // File-level aliases can still be shadowed by method parameters. Before
    // resolving markers, bare identifiers are distinct from helper uses.
    let bare = collect_js_code_identifiers(&raw_body);
    let mut aliases = std::collections::HashMap::new();
    for symbol in lifetime_candidates {
        let local = helper_aliases.local_name(symbol);
        if body_markers.contains(local) && bare.contains(local) {
            aliases.insert(local.to_string(), format!("${local}"));
        }
    }
    let resolved_body = resolve_ref_markers(&raw_body, &aliases);
    let used_idents = collect_js_code_identifiers(&resolved_body);

    let mut out = String::new();
    out.push_str("// Generated by dynwinrt-codegen — do not edit\n");

    let needs_to_winrt_object = !is_delegate
        && (body_markers.contains("boxOwnedObject") || used_idents.contains("toWinrtObject"));

    let mut seen_symbols: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut grouped: Vec<(String, Vec<String>)> = Vec::new();
    let mut push_import = |from: &str, sym: &str| {
        let (_, local) = commonjs::parse_import_specifier(sym);
        if !seen_symbols.insert(local.to_string()) {
            return;
        }
        if let Some((_, existing)) = grouped.iter_mut().find(|(src, _)| src == from) {
            existing.push(sym.to_string());
        } else {
            grouped.push((from.to_string(), vec![sym.to_string()]));
        }
    };

    for imp in &file.imports {
        if imp.dts_only {
            continue;
        }
        for sym in &imp.symbols {
            let (_, local) = commonjs::parse_import_specifier(sym);
            if used_idents.contains(local) {
                push_import(&imp.from, sym);
            }
        }
        if imp.is_runtime_package && needs_to_winrt_object {
            push_import(&imp.from, "toWinrtObject");
        }
    }

    for symbol in lifetime_candidates {
        let local = helper_aliases.local_name(symbol);
        if let Some(alias) = aliases.get(local) {
            push_import("./lifetime.js", &format!("{symbol} as {alias}"));
        } else if body_markers.contains(local)
            || (is_delegate
                && *symbol == "castProjectedValueBorrowed"
                && used_idents.contains(local))
        {
            push_import("./lifetime.js", &helper_aliases.import_spec(symbol));
        }
    }
    for symbol in RUNTIME_CLASS_HELPER_SYMBOLS {
        let local = helper_aliases.local_name(symbol);
        if body_markers.contains(local) {
            push_import("./_runtime_classes.js", &helper_aliases.import_spec(symbol));
        }
    }

    for (from, symbols) in &grouped {
        out.push_str(&format!(
            "import {{ {} }} from '{}';\n",
            symbols.join(", "),
            from
        ));
    }
    if !grouped.is_empty() {
        out.push('\n');
    }
    out.push_str(&resolved_body);

    if is_delegate {
        inject_unsigned_flags(out, &file.flags_helper)
    } else {
        inject_js_helpers(out, file.needs_unwrap_helper, &file.flags_helper)
    }
}

/// Render a projected file as ESM JS (internal — post-processed to CJS by render()).
fn render_esm(file: &ProjectedFile) -> String {
    let mut out = String::new();

    // Header
    out.push_str("// Generated by dynwinrt-codegen — do not edit\n");

    // Delegate files are special
    if !file.delegates.is_empty() {
        render_delegate_js(&mut out, file);
        return inject_unsigned_flags(out, &file.flags_helper);
    }

    // Render the body first so we only import lifetime helpers and sibling
    // symbols that are actually referenced at runtime (matching native ESM).
    let helper_aliases = HelperAliasMap::for_file(file);
    let body = build_file_body(file, true, &helper_aliases);
    let body_markers = collect_ref_markers(&body);
    let resolved_body = resolve_ref_markers(&body, &std::collections::HashMap::new());
    let used_idents = collect_js_code_identifiers(&resolved_body);

    // Imports (all, including runtime_only, but skip dts_only) — deduplicate symbols
    // and prune unreferenced sibling imports (enums, type-only classes, unused IIDs,
    // unused pack*/unpack*/_m*/_enumType_*/_castProto_* helpers).
    let needs_to_winrt_object =
        body_markers.contains("boxOwnedObject") || used_idents.contains("toWinrtObject");
    let mut seen_symbols: std::collections::HashSet<String> = std::collections::HashSet::new();
    for imp in &file.imports {
        if imp.dts_only {
            continue;
        }
        let mut deduped: Vec<&str> = imp
            .symbols
            .iter()
            .filter(|s| {
                if !imp.is_runtime_package
                    && !body_markers.contains(s.as_str())
                    && !used_idents.contains(s.as_str())
                {
                    return false;
                }
                seen_symbols.insert(s.to_string())
            })
            .map(|s| s.as_str())
            .collect();
        if imp.is_runtime_package
            && needs_to_winrt_object
            && seen_symbols.insert("toWinrtObject".to_string())
        {
            deduped.push("toWinrtObject");
        }
        if !deduped.is_empty() {
            out.push_str(&format!(
                "import {{ {} }} from '{}';\n",
                deduped.join(", "),
                imp.from
            ));
        }
    }
    out.push('\n');

    let mut lifetime: Vec<String> = Vec::new();
    for symbol in LIFETIME_HELPER_SYMBOLS {
        let local = helper_aliases.local_name(symbol);
        if body_markers.contains(local) {
            let spec = helper_aliases.import_spec(symbol);
            if !lifetime.contains(&spec) {
                lifetime.push(spec);
            }
        }
    }
    if !lifetime.is_empty() {
        out.push_str(&format!(
            "import {{ {} }} from './lifetime.js';\n",
            lifetime.join(", ")
        ));
    }
    let mut runtime_classes: Vec<String> = Vec::new();
    for symbol in RUNTIME_CLASS_HELPER_SYMBOLS {
        let local = helper_aliases.local_name(symbol);
        if body_markers.contains(local) {
            let spec = helper_aliases.import_spec(symbol);
            if !runtime_classes.contains(&spec) {
                runtime_classes.push(spec);
            }
        }
    }
    if !runtime_classes.is_empty() {
        out.push_str(&format!(
            "import {{ {} }} from './_runtime_classes.js';\n",
            runtime_classes.join(", ")
        ));
    }
    if !lifetime.is_empty() || !runtime_classes.is_empty() {
        out.push('\n');
    }
    out.push_str(&body);

    // Inject _unwrap / _canCast / unsigned flags helper in one pass.
    inject_js_helpers(out, file.needs_unwrap_helper, &file.flags_helper)
}

fn render_delegate_js(out: &mut String, file: &ProjectedFile) {
    let body = build_delegate_body(file);
    let body_markers = collect_ref_markers(&body);
    let resolved_body = resolve_ref_markers(&body, &std::collections::HashMap::new());
    let used_idents = collect_js_code_identifiers(&resolved_body);

    // Import — deduplicate, skip dts_only, and prune unreferenced sibling imports
    let mut seen_symbols: std::collections::HashSet<String> = std::collections::HashSet::new();
    for imp in &file.imports {
        if imp.dts_only {
            continue;
        }
        let deduped: Vec<&str> = imp
            .symbols
            .iter()
            .filter(|s| {
                let (_, local) = commonjs::parse_import_specifier(s);
                if !imp.is_runtime_package
                    && !body_markers.contains(local)
                    && !used_idents.contains(local)
                {
                    return false;
                }
                seen_symbols.insert(local.to_string())
            })
            .map(|s| s.as_str())
            .collect();
        if !deduped.is_empty() {
            out.push_str(&format!(
                "import {{ {} }} from '{}';\n",
                deduped.join(", "),
                imp.from
            ));
        }
    }
    let mut lifetime = Vec::new();
    if file.delegates.iter().any(|d| d.projection.supported) {
        lifetime.push("castProjectedValueBorrowed");
    }
    for symbol in DELEGATE_LIFETIME_HELPER_SYMBOLS {
        if body_markers.contains(symbol) && !lifetime.contains(symbol) {
            lifetime.push(*symbol);
        }
    }
    if !lifetime.is_empty() {
        out.push_str(&format!(
            "import {{ {} }} from './lifetime.js';\n",
            lifetime.join(", ")
        ));
    }
    let mut runtime_classes = Vec::new();
    for symbol in RUNTIME_CLASS_HELPER_SYMBOLS {
        if body_markers.contains(symbol) && !runtime_classes.contains(symbol) {
            runtime_classes.push(*symbol);
        }
    }
    if !runtime_classes.is_empty() {
        out.push_str(&format!(
            "import {{ {} }} from './_runtime_classes.js';\n",
            runtime_classes.join(", ")
        ));
    }
    out.push('\n');
    out.push_str(&body);
}

fn render_struct_js(out: &mut String, s: &ProjectedStruct) {
    // unpack function
    out.push_str(&format!(
        "export function unpack{}({}) {{\n",
        s.name, s.unpack_params
    ));
    for line in &s.unpack_body {
        out.push_str(&format!("    {}\n", line));
    }
    out.push_str("}\n");
    out.push_str(&format!("const _unpack{0} = unpack{0};\n", s.name));

    // Type constant
    out.push_str(&format!(
        "export const {}_Type = {};\n",
        s.name, s.type_expr
    ));
    out.push_str(&format!("const _{0}_Type = {0}_Type;\n", s.name));

    // pack function
    out.push_str(&format!("export function pack{}(v) {{\n", s.name));
    for line in &s.pack_body {
        out.push_str(&format!("    {}\n", line));
    }
    out.push_str("}\n");
    out.push_str(&format!("const _pack{0} = pack{0};\n", s.name));
}

fn render_class_js(out: &mut String, class: &ProjectedClass, helper_aliases: &HelperAliasMap) {
    if let Some(ref composable) = class.composable {
        if !composable.support_code.is_empty() {
            out.push_str(&composable.support_code);
            out.push('\n');
        }
        for table in &composable.base_slot_tables {
            out.push_str(table);
            out.push('\n');
        }
        if !composable.override_tables.is_empty() {
            out.push_str(&composable.override_tables);
            out.push('\n');
        }
    }
    // JSDoc for class
    if let Some(ref doc) = class.doc {
        out.push_str(&render_jsdoc(doc, ""));
    }
    out.push_str(&format!("export class {} {{\n", class.name));
    out.push_str("    _obj;\n");

    for accessor in &class.static_accessors {
        out.push_str(&format!("    {}\n", accessor));
    }

    // Collect member names from main class for overload detection (static vs instance separately).
    // Include Symbol names (toString, etc.) to prevent duplicates from required interfaces.
    let main_methods: std::collections::HashSet<(bool, String)> = class
        .members
        .iter()
        .filter_map(|m| match m {
            ProjectedMember::Method(method) => Some((method.is_static, method.name.clone())),
            ProjectedMember::Symbol(s) => Some((
                false,
                crate::codegen::winrt::javascript::project::symbol_dedup_key(&s.kind),
            )),
            ProjectedMember::Close { .. } => Some((false, "close".into())),
            ProjectedMember::AsCast => Some((false, "as".into())),
            ProjectedMember::WithByteView(_) => Some((false, "withByteView".into())),
            ProjectedMember::Property(p) => Some((p.is_static, p.name.clone())),
            _ => None,
        })
        .collect();
    let main_method_sigs: std::collections::HashSet<String> = class
        .members
        .iter()
        .filter_map(|m| {
            if let ProjectedMember::Method(method) = m {
                Some(method.overload_signature_key())
            } else {
                None
            }
        })
        .collect();

    // Collect overloads from required interfaces that share a name with a main class method
    // and were not already flattened into class.members.
    let mut overloaded_methods: std::collections::HashMap<
        (bool, String),
        Vec<(&ProjectedMethod, &str)>,
    > = std::collections::HashMap::new();
    for ri in &class.required_ifaces {
        for member in &ri.members {
            if let ProjectedMember::Method(method) = member {
                let key = (method.is_static, method.name.clone());
                if main_methods.contains(&key)
                    && !method.js_only
                    && !main_method_sigs.contains(&method.overload_signature_key())
                {
                    overloaded_methods
                        .entry(key)
                        .or_default()
                        .push((method, &ri.name));
                }
            }
        }
    }

    let rendered_members: Vec<ProjectedMember>;
    let members_to_render: &[ProjectedMember] = if class.mixin_delegated_members.is_empty() {
        &class.members
    } else {
        rendered_members = class
            .members
            .iter()
            .enumerate()
            .filter(|(idx, _)| !class.mixin_delegated_members.contains(idx))
            .map(|(_, m)| m.clone())
            .collect();
        &rendered_members
    };

    out.push('\n');
    render_members_with_overloads_js(
        out,
        members_to_render,
        &class.name,
        &overloaded_methods,
        false,
        helper_aliases,
    );
    if !class.shared_mixins.is_empty() {
        let install = helper_aliases.marker("installInterfaceMixin");
        let sources: Vec<String> = class
            .shared_mixins
            .iter()
            .map(|iface| format!("{}()", ref_marker(&interface_mixin_export_name(iface))))
            .collect();
        out.push_str(&format!(
            "    static {{ {install}(this.prototype, {}); }}\n",
            sources.join(", ")
        ));
    }
    if let Some(ref composable) = class.composable {
        for method in &composable.base_methods {
            out.push_str(&method.js_body);
        }
        if composable.emit_dispose_method {
            let dispose_composed = helper_aliases.marker("disposeComposedInstance");
            out.push_str(&format!(
                "    dispose() {{\n        {dispose_composed}(this);\n    }}\n"
            ));
        }
    }
    if class.is_closable && class.composable.is_some() {
        let define_dispose = helper_aliases.marker("defineSymbolDispose");
        let dispose_closable = helper_aliases.marker("disposeClosableComposedInstance");
        out.push_str(&format!(
            "    static {{ {define_dispose}(this, function () {{ {dispose_closable}(this); }}); }}\n"
        ));
    } else if class.is_closable {
        let define_dispose = helper_aliases.marker("defineSymbolDispose");
        out.push_str(&format!("    static {{ {define_dispose}(this); }}\n"));
    } else if class.composable.is_some() {
        let define_dispose = helper_aliases.marker("defineSymbolDispose");
        let dispose_composed = helper_aliases.marker("disposeComposedInstance");
        out.push_str(&format!(
            "    static {{ {define_dispose}(this, function () {{ {dispose_composed}(this); }}); }}\n"
        ));
    }
    if let Some(ref reg) = class.runtime_class_registration {
        let full_lit = serde_json::to_string(&reg.full_name).expect("fullName string");
        let register = helper_aliases.marker("registerRuntimeClass");
        if reg.ancestor_classes.is_empty() {
            out.push_str(&format!("    static {{ {register}({full_lit}, this); }}\n"));
        } else {
            let ancestors_lit =
                serde_json::to_string(&reg.ancestor_classes).expect("ancestors array");
            out.push_str(&format!(
                "    static {{ {register}({full_lit}, this, {ancestors_lit}); }}\n"
            ));
        }
    }
    out.push_str("}\n");
}

fn render_members_with_overloads_js(
    out: &mut String,
    members: &[ProjectedMember],
    class_name: &str,
    overloaded_methods: &std::collections::HashMap<(bool, String), Vec<(&ProjectedMethod, &str)>>,
    blank_line_between: bool,
    helper_aliases: &HelperAliasMap,
) {
    let mut emitted_names: std::collections::HashSet<(bool, String)> =
        std::collections::HashSet::new();
    let mut same_class_groups: std::collections::HashMap<(bool, String), Vec<usize>> =
        std::collections::HashMap::new();
    for (i, member) in members.iter().enumerate() {
        if let ProjectedMember::Method(method) = member {
            if !method.js_only {
                same_class_groups
                    .entry((method.is_static, method.name.clone()))
                    .or_default()
                    .push(i);
            }
        }
    }

    for (i, member) in members.iter().enumerate() {
        if let ProjectedMember::Method(method) = member {
            let method_key = (method.is_static, method.name.clone());
            if !emitted_names.insert(method_key.clone()) {
                continue;
            }
            if blank_line_between {
                out.push('\n');
            }

            if let Some(indices) = same_class_groups.get(&method_key) {
                if indices.len() > 1 {
                    let others: Vec<&ProjectedMethod> = indices
                        .iter()
                        .filter(|&&j| j != i)
                        .filter_map(|&j| {
                            if let ProjectedMember::Method(m) = &members[j] {
                                Some(m)
                            } else {
                                None
                            }
                        })
                        .collect();
                    let extras = overloaded_methods
                        .get(&method_key)
                        .map(|v| v.as_slice())
                        .unwrap_or(&[]);
                    render_same_class_overload_with_extras_js(
                        out, method, &others, extras, class_name,
                    );
                    continue;
                }
            }

            if let Some(overloads) = overloaded_methods.get(&method_key) {
                render_overload_dispatcher_js(out, method, overloads, class_name);
                continue;
            }
            render_member_js(out, member, class_name, helper_aliases);
            continue;
        }
        if blank_line_between {
            out.push('\n');
        }
        render_member_js(out, member, class_name, helper_aliases);
    }
}

fn render_iface_class_js(
    out: &mut String,
    iface: &ProjectedIface,
    _file: &ProjectedFile,
    helper_aliases: &HelperAliasMap,
) {
    if let Some(ref doc) = iface.doc {
        out.push_str(&render_jsdoc(doc, ""));
    }
    out.push_str(&format!("export class {} {{\n", iface.name));
    out.push_str("    _obj;\n\n");

    // Constructor — borrow `obj` on parameterized interfaces (matching pre-existing
    // `new IFoo(source._obj)` contract) while still tracking the view in ProjectedLifetimeScope.
    // Owned native returns and `.create()` factories use `static _fromOwned(obj)`.
    if iface.has_parameterized_cast {
        let caster_borrowed = ref_marker("castProjectedValueBorrowed");
        let caster_owned = ref_marker("castProjectedValueOwned");
        out.push_str("    constructor(obj) {\n");
        out.push_str(&format!(
            "        this._obj = {caster_borrowed}(obj, IID_{0}, '{0}');\n",
            iface.name
        ));
        out.push_str("    }\n\n");
        out.push_str(&format!(
            "    static _fromOwned(obj) {{ const _v = {caster_owned}(obj, IID_{0}, '{0}'), _o = Object.create({0}.prototype); _o._obj = _v; return _o; }}\n",
            iface.name
        ));
    } else {
        let tracker = ref_marker("trackProjectedValue");
        out.push_str("    constructor(obj) {\n");
        out.push_str(&format!(
            "        this._obj = {tracker}(obj, '{}');\n",
            iface.name
        ));
        out.push_str("    }\n");
    }

    // static from() — borrow caller's handle via castProjectedValueBorrowed (single cast, scope-tracked)
    if iface.has_static_from {
        let caster = ref_marker("castProjectedValueBorrowed");
        out.push('\n');
        out.push_str(&format!(
            "    static from(obj) {{\n        const _src = obj && (typeof obj === 'object' || typeof obj === 'function') && '_obj' in obj ? obj._obj : obj;\n        const _v = {caster}(_src, IID_{0}, '{0}'), _o = Object.create({0}.prototype); _o._obj = _v; return _o;\n    }}\n\n    static _fromNativeBorrowed(obj) {{ return {0}.from(obj); }}\n",
            iface.name
        ));
    }
    out.push('\n');
    out.push_str(&iface.implementation.factory_body);

    // Members (including same-name overload dispatch on standalone interfaces)
    let no_extras = std::collections::HashMap::new();
    render_members_with_overloads_js(
        out,
        &iface.members,
        &iface.name,
        &no_extras,
        true,
        helper_aliases,
    );
    if iface.is_closable {
        let define_dispose = helper_aliases.marker("defineSymbolDispose");
        if let Some(ref direct) = iface.direct_closable_dispose {
            let with_cast = ref_marker("withTemporaryCast");
            let m_close = interface_method_call(&direct.reg_var, direct.vtable_index);
            out.push_str(&format!(
                "\n    static {{ {define_dispose}(this, function () {{ {with_cast}(this._obj, {}, __target => {m_close}.invoke(__target, [])); }}); }}\n",
                direct.iid_const
            ));
        } else {
            out.push_str(&format!("\n    static {{ {define_dispose}(this); }}\n"));
        }
    }

    out.push_str("}\n");
    if !iface.shared_mixin_members.is_empty() {
        let export_name = interface_mixin_export_name(&iface.name);
        let mut cp_reserved: std::collections::HashSet<String> = _file
            .imports
            .iter()
            .filter(|imp| !imp.dts_only)
            .flat_map(|imp| imp.symbols.iter().cloned())
            .collect();
        cp_reserved.extend(_file.public_exports());
        cp_reserved.extend(_file.internal_exports());
        let (cache_name, _) =
            allocate_unique_helper_ident(&mut cp_reserved, &format!("_cp_{}", iface.name), false);
        // `var` + hoisted `export function` avoid ESM TDZ when circular
        // `Class <-> Interface` graphs evaluate the class before this interface.
        out.push_str(&format!(
            "\nvar {cache_name};\nexport function {export_name}() {{\n    return ({cache_name} ??= class {{\n"
        ));
        let no_extras = std::collections::HashMap::new();
        render_members_with_overloads_js(
            out,
            &iface.shared_mixin_members,
            "",
            &no_extras,
            false,
            helper_aliases,
        );
        out.push_str("    }.prototype);\n}\n");
    }
}

fn render_required_iface_js(
    out: &mut String,
    ri: &ProjectedRequiredIface,
    helper_aliases: &HelperAliasMap,
) {
    let tracker = ref_marker("trackProjectedValue");
    let caster = ref_marker("castProjectedValueBorrowed");
    out.push_str(&format!("export class {} {{\n", ri.name));
    out.push_str("    _obj;\n\n");
    out.push_str("    constructor(obj) {\n");
    out.push_str(&format!(
        "        this._obj = {tracker}(obj, '{}');\n",
        ri.name
    ));
    out.push_str("    }\n\n");
    out.push_str(&format!(
        "    static from(obj) {{\n        const _src = obj && (typeof obj === 'object' || typeof obj === 'function') && '_obj' in obj ? obj._obj : obj;\n        const _v = {caster}(_src, IID_{0}, '{0}'), _o = Object.create({0}.prototype); _o._obj = _v; return _o;\n    }}\n\n    static _fromNativeBorrowed(obj) {{ return {0}.from(obj); }}\n",
        ri.name
    ));
    let no_extras = std::collections::HashMap::new();
    render_members_with_overloads_js(out, &ri.members, &ri.name, &no_extras, true, helper_aliases);
    if ri.is_closable {
        let define_dispose = helper_aliases.marker("defineSymbolDispose");
        out.push_str(&format!("\n    static {{ {define_dispose}(this); }}\n"));
    }
    out.push_str("}\n");
}

fn render_member_js(
    out: &mut String,
    member: &ProjectedMember,
    class_name: &str,
    helper_aliases: &HelperAliasMap,
) {
    match member {
        ProjectedMember::Constructor(ctor) => {
            let params_str = if ctor.overloads.is_empty() && ctor.protected_overloads.is_empty() {
                ""
            } else {
                "...args"
            };
            out.push_str(&format!("    constructor({}) {{\n", params_str));
            for line in &ctor.body_lines {
                out.push_str(&format!("        {}\n", line));
            }
            out.push_str("    }\n");
        }
        ProjectedMember::FromNative { name, obj_expr } => {
            out.push_str(&format!(
                "    static {name}(obj) {{ const _v = {obj_expr}, _o = Object.create({class_name}.prototype); _o._obj = _v; return _o; }}\n"
            ));
        }
        ProjectedMember::Property(prop) => {
            if let Some(ref doc) = prop.doc {
                out.push_str(&render_jsdoc(doc, "    "));
            }
            let static_kw = if prop.is_static { "static " } else { "" };
            let with_cast = ref_marker("withTemporaryCast");
            if !prop.getter_expr.is_empty() {
                out.push_str(&format!("    {}get {}() {{\n", static_kw, prop.name));
                if let Some(reader) = prop.getter_reader {
                    out.push_str(&format!(
                        "        return this.{reader}();\n    }}\n    {reader}(parent) {{\n"
                    ));
                }
                if let Some(ref iid) = prop.getter_cast_iid {
                    out.push_str(&format!(
                        "        return {with_cast}(this._obj, {iid}, __target => {});\n",
                        prop.getter_expr
                    ));
                } else {
                    out.push_str(&format!("        return {};\n", prop.getter_expr));
                }
                out.push_str("    }\n");
            }
            if let Some(ref setter) = prop.setter_line {
                out.push_str(&format!("    {}set {}(value) {{\n", static_kw, prop.name));
                if let Some(ref iid) = prop.setter_cast_iid {
                    out.push_str(&format!(
                        "        {with_cast}(this._obj, {iid}, __target => {{ {} }});\n",
                        setter
                    ));
                } else {
                    out.push_str(&format!("        {}\n", setter));
                }
                out.push_str("    }\n");
            }
        }
        ProjectedMember::Method(method) => {
            if let Some(ref doc) = method.doc {
                out.push_str(&render_jsdoc(doc, "    "));
            }
            let params_str = method
                .params
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let static_kw = if method.is_static { "static " } else { "" };
            let async_kw = match method.async_kind {
                AsyncKind::Action | AsyncKind::Operation(_) => "async ",
                _ => "",
            };
            out.push_str(&format!(
                "    {}{}{}({}) {{\n",
                static_kw, async_kw, method.name, params_str
            ));
            emit_method_body(out, method);
            out.push_str("    }\n");
        }
        ProjectedMember::Event(event) => {
            let static_kw = if event.is_static { "static " } else { "" };
            let receiver = if event.is_static { class_name } else { "this" };
            let ev_ref = helper_aliases.marker("ev");
            let add_accessor =
                crate::codegen::winrt::javascript::signature::interface_method_accessor(
                    &event.add_iface_var,
                );
            let remove_accessor =
                crate::codegen::winrt::javascript::signature::interface_method_accessor(
                    &event.remove_iface_var,
                );
            let can_cast_shorthand = !event.is_static
                && event.cast_iid.is_some()
                && (event.remove_vtable_index.is_none() || add_accessor == remove_accessor);
            let event_call = |method: String, receiver: &str, arg: &str| {
                if let Some(ref iid) = event.cast_iid {
                    let with_cast = ref_marker("withTemporaryCast");
                    format!(
                        "{with_cast}(this._obj, {iid}, __target => {method}.invoke(__target, [{arg}]))"
                    )
                } else if event.is_static {
                    format!("{receiver}(__factory => {method}.invoke(__factory, [{arg}]))")
                } else {
                    format!("{method}.invoke({receiver}, [{arg}])")
                }
            };
            let remove_expr = |idx: usize, tok: &str| {
                event_call(
                    interface_method_call(&event.remove_iface_var, idx),
                    &event.remove_obj_expr,
                    tok,
                )
            };
            // Subscribe (onX)
            if !event.subscribe_name.is_empty() {
                if let Some(ref doc) = event.doc {
                    out.push_str(&render_jsdoc(doc, "    "));
                }
                let event_name = event
                    .subscribe_name
                    .strip_prefix("on")
                    .unwrap_or(&event.subscribe_name);
                out.push_str(&format!(
                    "    {}{}(callback) {{\n",
                    static_kw, event.subscribe_name
                ));
                if let Some(ref create) = event.delegate_create {
                    let subscription_callbacks = || {
                        let add = event_call(
                            interface_method_call(&event.add_iface_var, event.add_vtable_index),
                            &event.add_obj_expr,
                            "h",
                        );
                        let remove = event.remove_vtable_index.map_or_else(
                            || format!("{receiver}.off{event_name}(t)"),
                            |idx| remove_expr(idx, "t"),
                        );
                        format!("h => {add}, t => {remove}")
                    };
                    if let Some(legacy) = &event.legacy_callback {
                        let name = &legacy.delegate_name;
                        let label = if class_name.is_empty() {
                            format!("`${{this.constructor.name}}.{}`", event.subscribe_name)
                        } else {
                            format!("'{class_name}.{}'", event.subscribe_name)
                        };
                        let iid_ref = ref_marker(&format!("IID_{name}"));
                        let param_types_ref = ref_marker(&format!("{name}_PARAM_TYPES"));
                        let guard_arg = legacy
                            .runtime_guard
                            .as_ref()
                            .map(|g| format!(", () => {{ {g} }}"))
                            .unwrap_or_default();
                        if can_cast_shorthand {
                            let iid = event.cast_iid.as_deref().unwrap();
                            let rem_slot = event
                                .remove_vtable_index
                                .map_or_else(|| "null".to_string(), |i| i.to_string());
                            out.push_str(&format!(
                                "        return {ev_ref}.subLegacyCast(this, {iid}, {add_accessor}, {}, {rem_slot}, '{event_name}', DynWinRtValue, DynWinRtDelegate, callback, {label}, () => {iid_ref}, () => {param_types_ref}, {}, cb => {create}(cb){guard_arg});\n",
                                event.add_vtable_index, legacy.callback
                            ));
                        } else {
                            let callbacks = subscription_callbacks();
                            out.push_str(&format!(
                                "        return {ev_ref}.subLegacy({callbacks}, {receiver}, '{event_name}', DynWinRtValue, DynWinRtDelegate, callback, {label}, () => {iid_ref}, () => {param_types_ref}, {}, cb => {create}(cb){guard_arg});\n",
                                legacy.callback
                            ));
                        }
                    } else if can_cast_shorthand {
                        let iid = event.cast_iid.as_deref().unwrap();
                        let rem_slot = event
                            .remove_vtable_index
                            .map_or_else(|| "null".to_string(), |i| i.to_string());
                        out.push_str(&format!(
                            "        return {ev_ref}.subCast(this, {iid}, {add_accessor}, {}, {rem_slot}, '{event_name}', {create}(callback));\n",
                            event.add_vtable_index
                        ));
                    } else {
                        let callbacks = subscription_callbacks();
                        out.push_str(&format!(
                            "        return {ev_ref}.sub({callbacks}, {receiver}, '{event_name}', {create}(callback));\n"
                        ));
                    }
                } else {
                    out.push_str(
                        "        throw new TypeError('Event delegate metadata is incomplete; provide the defining WinMD reference');\n",
                    );
                }
                out.push_str("    }\n");

                // onceXxx — subscribe and auto-unsubscribe after first call (TDZ-safe on synchronous trigger)
                let once_name = format!("once{}", event_name);
                out.push_str(&format!(
                    "    {}{}(callback) {{ return {ev_ref}.once(cb => {receiver}.{}(cb), callback, {receiver}, '{event_name}'); }}\n",
                    static_kw, once_name, event.subscribe_name
                ));

                // offXxx — accepts either the unsubscribe function returned by onXxx/onceXxx or a raw DynWinRtValue token.
                if let Some(idx) = event.remove_vtable_index {
                    let off_name = format!("off{}", event_name);
                    if !event.is_static
                        && let Some(ref iid) = event.cast_iid
                    {
                        out.push_str(&format!(
                            "    {}{}(token) {{ {ev_ref}.offCast(this, {iid}, {remove_accessor}, {idx}, token, null, '{event_name}'); }}\n",
                            static_kw, off_name
                        ));
                    } else {
                        let rem = remove_expr(idx, "t");
                        out.push_str(&format!(
                            "    {}{}(token) {{ {ev_ref}.off(token, t => {rem}, null, {receiver}, '{event_name}'); }}\n",
                            static_kw, off_name
                        ));
                    }
                }
            }
            // Unsubscribe (offX) — standalone event remove (only when no matching add_X on same interface)
            if event.subscribe_name.is_empty() && !event.unsubscribe_name.is_empty() {
                let off_name = &event.unsubscribe_name;
                let event_name = off_name.strip_prefix("off").unwrap_or(off_name);
                let rem_idx = event.remove_vtable_index.unwrap_or(0);
                if !event.is_static
                    && let Some(ref iid) = event.cast_iid
                {
                    out.push_str(&format!(
                        "    {}{}(token) {{ {ev_ref}.offCast(this, {iid}, {remove_accessor}, {rem_idx}, token, '{off_name} expects an event unsubscribe function or a raw DynWinRtValue registration token', '{event_name}'); }}\n",
                        static_kw, off_name
                    ));
                } else {
                    let rem = remove_expr(rem_idx, "t");
                    out.push_str(&format!(
                        "    {}{}(token) {{ {ev_ref}.off(token, t => {rem}, '{off_name} expects an event unsubscribe function or a raw DynWinRtValue registration token', {receiver}, '{event_name}'); }}\n",
                        static_kw, off_name
                    ));
                }
            }
        }
        ProjectedMember::Symbol(symbol) => {
            match &symbol.kind {
                SymbolKind::ToString { iface_name } => {
                    let release = ref_marker("releaseProjected");
                    out.push_str(&format!(
                        "    toString() {{ const _v = {}.from(this._obj); try {{ return _v.toString(); }} finally {{ {release}(_v); }} }}\n",
                        ref_marker(iface_name)
                    ));
                }
                SymbolKind::ToPrimitive => {
                    out.push_str("    [Symbol.toPrimitive](_hint) { return this.toString(); }\n");
                }
                SymbolKind::ToStringTag { tag } => {
                    out.push_str(&format!(
                        "    get [Symbol.toStringTag]() {{ return '{}'; }}\n",
                        tag
                    ));
                }
                SymbolKind::Iterator { body_lines, .. } => {
                    if body_lines.is_empty() {
                        // IIterable: delegate to first() which returns the IIterator
                        out.push_str("    [Symbol.iterator]() { return this.first(); }\n");
                    } else if body_lines.len() == 1 && body_lines[0].starts_with("return ") {
                        // Simple return (e.g. IIterator: return this)
                        out.push_str(&format!(
                            "    [Symbol.iterator]() {{ {} }}\n",
                            body_lines[0]
                        ));
                    } else {
                        // Generator function (e.g. IVector: yield elements)
                        out.push_str("    *[Symbol.iterator]() {\n");
                        for line in body_lines {
                            out.push_str(&format!("        {}\n", line));
                        }
                        out.push_str("    }\n");
                    }
                }
                SymbolKind::CollectionLength => {
                    if let Some(ref doc) = symbol.doc {
                        out.push_str(&format!("    /** {} */\n", doc));
                    }
                    out.push_str("    get length() { return this.size; }\n");
                }
                SymbolKind::CollectionAt { .. } => {
                    if let Some(ref doc) = symbol.doc {
                        out.push_str(&format!("    /** {} */\n", doc));
                    }
                    out.push_str("    at(index) {\n");
                    out.push_str("        const n = this.size;\n");
                    out.push_str("        let k = Math.trunc(index) || 0;\n");
                    out.push_str("        if (k < 0) k += n;\n");
                    out.push_str("        if (k < 0 || k >= n) return undefined;\n");
                    out.push_str("        return this.getAt(k);\n");
                    out.push_str("    }\n");
                }
                SymbolKind::CollectionToArray { .. } => {
                    if let Some(ref doc) = symbol.doc {
                        out.push_str(&format!("    /** {} */\n", doc));
                    }
                    out.push_str("    toArray() {\n");
                    out.push_str("        const n = this.size;\n");
                    out.push_str("        const out = new Array(n);\n");
                    out.push_str("        for (let i = 0; i < n; i++) out[i] = this.getAt(i);\n");
                    out.push_str("        return out;\n");
                    out.push_str("    }\n");
                }
                SymbolKind::IteratorNext { .. } => {
                    if let Some(ref doc) = symbol.doc {
                        out.push_str(&format!("    /** {} */\n", doc));
                    }
                    out.push_str("    next() {\n");
                    out.push_str(
                        "        if (!this.hasCurrent) return { value: undefined, done: true };\n",
                    );
                    out.push_str("        const value = this.current;\n");
                    out.push_str("        this.moveNext();\n");
                    out.push_str("        return { value, done: false };\n");
                    out.push_str("    }\n");
                }
                SymbolKind::MapIterator { .. } => {
                    out.push_str("    [Symbol.iterator]() { return this.entries(); }\n");
                }
                SymbolKind::MapEntries {
                    iter_helper,
                    key_convert,
                    value_convert,
                    ..
                } => {
                    let iterate = helper_aliases.marker("iterateWinRtMap");
                    if let Some(ref doc) = symbol.doc {
                        out.push_str(&format!("    /** {} */\n", doc));
                    }
                    out.push_str(&format!(
                        "    entries() {{ return {iterate}(this._obj, {iter_helper}, (_kvp, _pair) => [{key_convert}, {value_convert}]); }}\n"
                    ));
                }
                SymbolKind::MapKeys {
                    iter_helper,
                    key_convert,
                    ..
                } => {
                    let iterate = helper_aliases.marker("iterateWinRtMap");
                    if let Some(ref doc) = symbol.doc {
                        out.push_str(&format!("    /** {} */\n", doc));
                    }
                    out.push_str(&format!(
                        "    keys() {{ return {iterate}(this._obj, {iter_helper}, (_kvp, _pair) => {key_convert}); }}\n"
                    ));
                }
                SymbolKind::MapValues {
                    iter_helper,
                    value_convert,
                    ..
                } => {
                    let iterate = helper_aliases.marker("iterateWinRtMap");
                    if let Some(ref doc) = symbol.doc {
                        out.push_str(&format!("    /** {} */\n", doc));
                    }
                    out.push_str(&format!(
                        "    values() {{ return {iterate}(this._obj, {iter_helper}, (_kvp, _pair) => {value_convert}); }}\n"
                    ));
                }
                SymbolKind::MapForEach { .. } => {
                    if let Some(ref doc) = symbol.doc {
                        out.push_str(&format!("    /** {} */\n", doc));
                    }
                    out.push_str(
                        "    forEach(callbackfn, thisArg) { for (const [key, value] of this.entries()) callbackfn.call(thisArg, value, key, this); }\n",
                    );
                }
            }
        }
        ProjectedMember::AsCast => {
            out.push_str("    as(InterfaceClass) { return InterfaceClass.from(this._obj); }\n");
        }
        ProjectedMember::Close { interface_name } => {
            let release = ref_marker("releaseProjected");
            out.push_str(&format!(
                "    close() {{ const _v = {}.from(this._obj); try {{ _v.close(); }} finally {{ {release}(_v); }} }}\n",
                ref_marker(interface_name)
            ));
        }
        ProjectedMember::WithByteView(_) => {
            out.push_str(
                "    withByteView(callback) { return this._obj.withByteView(callback); }\n",
            );
        }
    }
}

fn render_enum_js(out: &mut String, en: &ProjectedEnum) {
    if let Some(ref doc) = en.doc {
        out.push_str(&render_jsdoc(doc, ""));
    }
    if en.is_flags {
        out.push_str(&format!("export const {} = Object.freeze({{\n", en.name));
        for member in &en.members {
            if let Some(ref doc) = member.doc {
                let di = DocInfo {
                    summary: Some(doc.clone()),
                    deprecated: None,
                    returns: None,
                    params: vec![],
                };
                out.push_str(&render_jsdoc(&di, "    "));
            }
            out.push_str(&format!("    {}: {},\n", member.name, member.value));
        }
        out.push_str("});\n");
    } else {
        out.push_str(&format!("export const {} = (() => {{\n", en.name));
        out.push_str("    const _e = {\n");
        for member in &en.members {
            if let Some(ref doc) = member.doc {
                let di = DocInfo {
                    summary: Some(doc.clone()),
                    deprecated: None,
                    returns: None,
                    params: vec![],
                };
                out.push_str(&render_jsdoc(&di, "        "));
            }
            out.push_str(&format!("        {}: {},\n", member.name, member.value));
        }
        out.push_str("    };\n");
        out.push_str("    for (const [_k, _v] of Object.entries(_e)) {\n");
        out.push_str("        if (!Object.prototype.hasOwnProperty.call(_e, _v)) {\n");
        out.push_str(
            "            Object.defineProperty(_e, _v, { value: _k, enumerable: false });\n",
        );
        out.push_str("        }\n");
        out.push_str("    }\n");
        out.push_str("    return Object.freeze(_e);\n");
        out.push_str("})();\n");
    }
    if !en.type_expr.is_empty() {
        let export_name = enum_type_export_name(&en.name);
        let cache_name = format!("_c_et_{}", en.name);
        out.push_str(&format!(
            "let {cache_name};\nexport const {export_name} = (T) => ({cache_name} ??= {});\n",
            en.type_expr
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn descriptor_hoisters_handle_multibyte_utf8_without_panicking() {
        let body = "\
// Café — テスト\n\
class Café {\n\
  applé() {\n\
    const a = DynWinRtType.enumType('Contoso.Tone', ['A'], [1]);\n\
    const b = DynWinRtType.enumType('Contoso.Tone', ['A'], [1]);\n\
    const c = __DWRT_REF___enumType_Caps__(DynWinRtType);\n\
    const d = __DWRT_REF___enumType_Caps__(DynWinRtType);\n\
    const notMatched = CaféDynWinRtType.enumType('Contoso.Tone', ['A'], [1]);\n\
    return [a, b, c, d, notMatched, `日本語 — ${a}`];\n\
  }\n\
}\n";
        let (helpers, rewritten) = deduplicate_module_enum_types(body, &HashSet::new());
        assert!(helpers.contains("const _et_Tone = () =>"), "{helpers}");
        assert!(helpers.contains("const _et_Caps = () =>"), "{helpers}");
        assert!(rewritten.contains("const a = _et_Tone();"), "{rewritten}");
        assert!(rewritten.contains("const c = _et_Caps();"), "{rewritten}");
        assert!(
            rewritten.contains("CaféDynWinRtType.enumType("),
            "Unicode identifier prefix must not split as a left boundary:\n{rewritten}"
        );

        let mut chunks = vec![
            "/* Café — 日本語 */ const applé = [DynWinRtType.runtimeClass('Contoso.Foo', DynWinRtType.i32()), DynWinRtType.runtimeClass('Contoso.Foo', DynWinRtType.i32()), DynWinRtType.structType('Contoso.Pt', [DynWinRtType.f64()]), DynWinRtType.structType('Contoso.Pt', [DynWinRtType.f64()])];".to_string(),
        ];
        let mut reserved = HashSet::from(["_T".to_string(), "_sig".to_string()]);
        let sig_helpers = deduplicate_sig_type_chunks(&mut chunks, &mut reserved);
        assert!(
            sig_helpers.contains("const _rt_Foo = () =>"),
            "{sig_helpers}"
        );
        assert!(
            sig_helpers.contains("const _st_Pt = () =>"),
            "{sig_helpers}"
        );
        assert!(chunks[0].contains("_rt_Foo()"), "{}", chunks[0]);
        assert!(chunks[0].contains("_st_Pt()"), "{}", chunks[0]);
    }
}
