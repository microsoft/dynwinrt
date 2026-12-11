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
use crate::codegen::winrt::javascript::signature::{interface_method_call, ref_marker};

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
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$')
        {
            found.insert(name);
            cursor = name_start + suffix_pos + suffix.len();
        } else {
            cursor = name_start;
        }
    }
    found
}

/// Collect JS identifier tokens appearing in executable code (skipping `//` and
/// `/* ... */` comments while respecting string literals) so native ESM output
/// only imports symbols that are genuinely referenced by the rendered body.
fn collect_js_code_identifiers(code: &str) -> std::collections::HashSet<&str> {
    let mut idents = std::collections::HashSet::new();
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
            while i < len
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$')
            {
                i += 1;
            }
            idents.insert(&code[start..i]);
            continue;
        }
        i += 1;
    }
    idents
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
    "bindMethodHandle",
    "withOwnedInputs",
    "boxOwnedObject",
    "awaitAbortableAsync",
    "createProgressAsync",
    "createEventUnsubscribe",
    "createOnceEvent",
    "removeEventToken",
    "createWinRtMapIterMeta",
    "iterateWinRtMap",
    "projectOwnedDelegate",
    "projectOwnedDelegateArray",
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
    "castProjectedValueBorrowed",
    "castProjectedValueOwned",
    "trackProjectedValue",
    "withoutProjectedLifetimeScope",
    "releaseProjected",
    "projectOwnedDelegate",
    "projectOwnedDelegateArray",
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

fn build_file_body(file: &ProjectedFile) -> String {
    let mut rest = String::new();

    // Interface registrations
    for reg in &file.registrations {
        rest.push_str(reg);
        rest.push('\n');
    }

    // Activation factory (if needed)
    if file.needs_activation_factory {
        rest.push_str("const _IActivationFactory = DynWinRtType.registerInterface('IActivationFactory', WinGuid.parse('00000035-0000-0000-c000-000000000046'))\n    .addMethod('ActivateInstance', new DynWinRtMethodSig().addOut(DynWinRtType.object()));\n");
        rest.push_str("let __activateInstance;\nconst __get_ActivateInstance = () => (__activateInstance ??= _IActivationFactory.method(6));\n");
        rest.push('\n');
    }

    // Struct helpers — deduplicate by name
    let mut seen_structs: std::collections::HashSet<String> = std::collections::HashSet::new();
    for s in &file.structs {
        if seen_structs.insert(s.name.clone()) {
            render_struct_js(&mut rest, s);
            rest.push('\n');
        }
    }

    // Classes
    for class in &file.classes {
        render_class_js(&mut rest, class);

        // Required interface inline wrappers
        for ri in &class.required_ifaces {
            rest.push('\n');
            render_required_iface_js(&mut rest, ri);
        }
    }

    // Standalone interfaces
    for iface in &file.ifaces {
        render_iface_js(&mut rest, iface, file);
    }

    // Enums
    for en in &file.enums {
        render_enum_js(&mut rest, en);
    }

    // IID consts — omit unreferenced private `IID_ARG_*` constants so modules
    // don't pay WinGuid.parse() at load time for inputs handled natively.
    let used_idents = collect_js_code_identifiers(&rest);
    let mut body = String::with_capacity(rest.len() + file.iid_consts.len() * 80);
    let mut emitted_iid = false;
    for iid in &file.iid_consts {
        if !iid.exported
            && iid.name.starts_with("IID_ARG_")
            && !used_idents.contains(iid.name.as_str())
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
    body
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
    body
}

/// Render a projected file as pure tree-shakable native ESM JavaScript with
/// zero `require()` calls, zero `__get_*` wrappers, and pruned unused imports.
fn render_native_esm(file: &ProjectedFile) -> String {
    let is_delegate = !file.delegates.is_empty();
    let raw_body = if is_delegate {
        build_delegate_body(file)
    } else {
        build_file_body(file)
    };
    let body_markers = collect_ref_markers(&raw_body);
    let resolved_body = resolve_ref_markers(&raw_body, &std::collections::HashSet::new());
    let used_idents = collect_js_code_identifiers(&resolved_body);

    let mut out = String::new();
    out.push_str("// Generated by dynwinrt-codegen — do not edit\n");

    let needs_to_winrt_object = !is_delegate
        && (body_markers.contains("boxOwnedObject") || used_idents.contains("toWinrtObject"));

    let mut seen_symbols: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut grouped: Vec<(String, Vec<String>)> = Vec::new();
    let mut push_import = |from: &str, sym: &str| {
        if !seen_symbols.insert(sym.to_string()) {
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
            if used_idents.contains(sym.as_str()) {
                push_import(&imp.from, sym);
            }
        }
        if imp.is_runtime_package && needs_to_winrt_object {
            push_import(&imp.from, "toWinrtObject");
        }
    }

    let lifetime_candidates = if is_delegate {
        DELEGATE_LIFETIME_HELPER_SYMBOLS
    } else {
        LIFETIME_HELPER_SYMBOLS
    };
    for symbol in lifetime_candidates {
        if body_markers.contains(symbol)
            || (is_delegate
                && *symbol == "castProjectedValueBorrowed"
                && used_idents.contains(symbol))
        {
            push_import("./lifetime.js", symbol);
        }
    }
    for symbol in RUNTIME_CLASS_HELPER_SYMBOLS {
        if body_markers.contains(symbol) {
            push_import("./_runtime_classes.js", symbol);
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

    // Render the body first so we only import lifetime helpers and lazy
    // standalone struct pack/unpack helpers that are actually referenced.
    let body = build_file_body(file);
    let body_markers = collect_ref_markers(&body);

    // Imports (all, including runtime_only, but skip dts_only) — deduplicate symbols
    // and prune standalone struct pack*/unpack* helpers not referenced in body.
    let needs_to_winrt_object =
        body_markers.contains("boxOwnedObject") || body.contains("toWinrtObject");
    let mut seen_symbols: std::collections::HashSet<String> = std::collections::HashSet::new();
    for imp in &file.imports {
        if imp.dts_only {
            continue;
        }
        let mut deduped: Vec<&str> = imp
            .symbols
            .iter()
            .filter(|s| {
                if imp.runtime_only
                    && !imp.is_runtime_package
                    && (s.starts_with("pack") || s.starts_with("unpack"))
                    && !body_markers.contains(s.as_str())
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

    let mut lifetime = Vec::new();
    for symbol in LIFETIME_HELPER_SYMBOLS {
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

    // Import — deduplicate, skip dts_only, and prune unreferenced struct pack*/unpack* helpers
    let mut seen_symbols: std::collections::HashSet<String> = std::collections::HashSet::new();
    for imp in &file.imports {
        if imp.dts_only {
            continue;
        }
        let deduped: Vec<&str> = imp
            .symbols
            .iter()
            .filter(|s| {
                if imp.runtime_only
                    && !imp.is_runtime_package
                    && (s.starts_with("pack") || s.starts_with("unpack"))
                    && !body_markers.contains(s.as_str())
                {
                    return false;
                }
                seen_symbols.insert(s.to_string())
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
    out.push_str(&format!("export function unpack{}(v) {{\n", s.name));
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

fn render_class_js(out: &mut String, class: &ProjectedClass) {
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

    // Static cache fields + accessors
    for field in &class.static_cache_fields {
        out.push_str(&format!("    {}\n", field));
    }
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

    out.push('\n');
    render_members_with_overloads_js(out, &class.members, &class.name, &overloaded_methods, false);
    if let Some(ref composable) = class.composable {
        for method in &composable.base_methods {
            out.push_str(&method.js_body);
        }
        if composable.emit_dispose_method {
            let dispose_composed = ref_marker("disposeComposedInstance");
            out.push_str(&format!(
                "    dispose() {{\n        {dispose_composed}(this);\n    }}\n"
            ));
        }
    }
    if class.is_closable && class.composable.is_some() {
        let define_dispose = ref_marker("defineSymbolDispose");
        let dispose_closable = ref_marker("disposeClosableComposedInstance");
        out.push_str(&format!(
            "    static {{ {define_dispose}(this, function () {{ {dispose_closable}(this); }}); }}\n"
        ));
    } else if class.is_closable {
        let define_dispose = ref_marker("defineSymbolDispose");
        out.push_str(&format!("    static {{ {define_dispose}(this); }}\n"));
    } else if class.composable.is_some() {
        let define_dispose = ref_marker("defineSymbolDispose");
        let dispose_composed = ref_marker("disposeComposedInstance");
        out.push_str(&format!(
            "    static {{ {define_dispose}(this, function () {{ {dispose_composed}(this); }}); }}\n"
        ));
    }
    if let Some(ref reg) = class.runtime_class_registration {
        let full_lit = serde_json::to_string(&reg.full_name).expect("fullName string");
        let register = ref_marker("registerRuntimeClass");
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
            render_member_js(out, member, class_name);
            continue;
        }
        if blank_line_between {
            out.push('\n');
        }
        render_member_js(out, member, class_name);
    }
}

fn render_iface_js(out: &mut String, iface: &ProjectedIface, _file: &ProjectedFile) {
    out.push_str(&iface.implementation.support_code);
    out.push('\n');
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
    render_members_with_overloads_js(out, &iface.members, &iface.name, &no_extras, true);
    if iface.is_closable {
        let define_dispose = ref_marker("defineSymbolDispose");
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
}

fn render_required_iface_js(out: &mut String, ri: &ProjectedRequiredIface) {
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
    render_members_with_overloads_js(out, &ri.members, &ri.name, &no_extras, true);
    if ri.is_closable {
        let define_dispose = ref_marker("defineSymbolDispose");
        out.push_str(&format!("\n    static {{ {define_dispose}(this); }}\n"));
    }
    out.push_str("}\n");
}

fn render_member_js(out: &mut String, member: &ProjectedMember, class_name: &str) {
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
            let with_cast = ref_marker("withTemporaryCast");
            let make_unsub = ref_marker("createEventUnsubscribe");
            let make_once = ref_marker("createOnceEvent");
            let remove_token = ref_marker("removeEventToken");
            let remove_expr = |idx: usize, tok: &str| {
                let m_remove = interface_method_call(&event.remove_iface_var, idx);
                if let Some(ref iid) = event.cast_iid {
                    format!(
                        "{with_cast}(this._obj, {iid}, __target => {m_remove}.invoke(__target, [{tok}]))"
                    )
                } else {
                    format!("{m_remove}.invoke({}, [{tok}])", event.remove_obj_expr)
                }
            };
            // Subscribe (onX)
            if !event.subscribe_name.is_empty() {
                if let Some(ref doc) = event.doc {
                    out.push_str(&render_jsdoc(doc, "    "));
                }
                out.push_str(&format!(
                    "    {}{}(callback) {{\n",
                    static_kw, event.subscribe_name
                ));
                out.push_str("        let __token;\n");
                if let Some(ref create) = event.delegate_create {
                    if let Some(legacy) = &event.legacy_callback {
                        let name = &legacy.delegate_name;
                        let assert_sync = ref_marker("assertSyncCallback");
                        out.push_str("        let __handlerValue;\n        if (typeof callback === 'function' && !(callback._obj instanceof DynWinRtValue)) {\n");
                        out.push_str(&format!(
                            "            {assert_sync}(callback, '{class_name}.{}');\n",
                            event.subscribe_name
                        ));
                        if let Some(guard) = &legacy.runtime_guard {
                            out.push_str(&format!("            {guard}\n"));
                        }
                        let iid_ref = ref_marker(&format!("IID_{name}"));
                        let param_types_ref = ref_marker(&format!("{name}_PARAM_TYPES"));
                        out.push_str(&format!(
                            "            const owner = DynWinRtDelegate.create({iid_ref}, {param_types_ref}, {});\n            try {{ __handlerValue = owner.toValue(); }} finally {{ owner.release(); }}\n        }} else {{\n            __handlerValue = {create}(callback);\n        }}\n",
                            legacy.callback
                        ));
                    } else {
                        out.push_str(&format!(
                            "        const __handlerValue = {create}(callback);\n"
                        ));
                    }
                    let m_add = interface_method_call(&event.add_iface_var, event.add_vtable_index);
                    let add_call = if let Some(ref iid) = event.cast_iid {
                        format!(
                            "{with_cast}(this._obj, {iid}, __target => {m_add}.invoke(__target, [__handlerValue]))"
                        )
                    } else {
                        format!("{m_add}.invoke({}, [__handlerValue])", event.add_obj_expr)
                    };
                    out.push_str(&format!(
                        "        try {{ __token = {add_call}; }} finally {{ __handlerValue.release(); }}\n"
                    ));
                } else {
                    out.push_str(
                        "        throw new TypeError('Event delegate metadata is incomplete; provide the defining WinMD reference');\n",
                    );
                }
                let event_name = event
                    .subscribe_name
                    .strip_prefix("on")
                    .unwrap_or(&event.subscribe_name);
                if let Some(idx) = event.remove_vtable_index {
                    let rem = remove_expr(idx, "t");
                    out.push_str(&format!(
                        "        return {make_unsub}(t => {rem}, __token, {receiver}, '{event_name}');\n"
                    ));
                } else {
                    out.push_str(&format!(
                        "        return {make_unsub}(t => {receiver}.off{event_name}(t), __token, {receiver}, '{event_name}');\n"
                    ));
                }
                out.push_str("    }\n");

                // onceXxx — subscribe and auto-unsubscribe after first call (TDZ-safe on synchronous trigger)
                let once_name = format!("once{}", event_name);
                out.push_str(&format!(
                    "    {}{}(callback) {{ return {make_once}(cb => {receiver}.{}(cb), callback, {receiver}, '{event_name}'); }}\n",
                    static_kw, once_name, event.subscribe_name
                ));

                // offXxx — accepts either the unsubscribe function returned by onXxx/onceXxx or a raw DynWinRtValue token.
                if let Some(idx) = event.remove_vtable_index {
                    let off_name = format!("off{}", event_name);
                    let rem = remove_expr(idx, "t");
                    out.push_str(&format!(
                        "    {}{}(token) {{ {remove_token}(token, t => {rem}, '{off_name} expects the unsubscribe function returned by {}/{once_name} or a raw DynWinRtValue registration token', {receiver}, '{event_name}'); }}\n",
                        static_kw, off_name, event.subscribe_name
                    ));
                }
            }
            // Unsubscribe (offX) — standalone event remove (only when no matching add_X on same interface)
            if event.subscribe_name.is_empty() && !event.unsubscribe_name.is_empty() {
                let off_name = &event.unsubscribe_name;
                let event_name = off_name.strip_prefix("off").unwrap_or(off_name);
                let rem = remove_expr(event.remove_vtable_index.unwrap_or(0), "t");
                out.push_str(&format!(
                    "    {}{}(token) {{ {remove_token}(token, t => {rem}, '{off_name} expects an event unsubscribe function or a raw DynWinRtValue registration token', {receiver}, '{event_name}'); }}\n",
                    static_kw, off_name
                ));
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
                    out.push_str("        const i = index < 0 ? n + index : index;\n");
                    out.push_str("        if (i < 0 || i >= n) return undefined;\n");
                    out.push_str("        return this.getAt(i);\n");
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
                    let iterate = ref_marker("iterateWinRtMap");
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
                    let iterate = ref_marker("iterateWinRtMap");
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
                    let iterate = ref_marker("iterateWinRtMap");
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
        return;
    }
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
    out.push_str("            Object.defineProperty(_e, _v, { value: _k, enumerable: false });\n");
    out.push_str("        }\n");
    out.push_str("    }\n");
    out.push_str("    return Object.freeze(_e);\n");
    out.push_str("})();\n");
}
