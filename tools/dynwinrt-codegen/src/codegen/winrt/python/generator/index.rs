// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Python package index generation (PEP 562 lazy `__init__.py` modules).

use std::collections::BTreeMap;

use super::super::native_types::foundation_type;
use super::structs::py_struct_export_names;
use super::*;

fn collect_reserved_index_names(exports: &BTreeMap<String, (String, String)>) -> HashSet<String> {
    let mut reserved: HashSet<String> = exports.keys().cloned().collect();
    for (module, _) in exports.values() {
        if let Some(first_segment) = module
            .strip_prefix('.')
            .and_then(|rest| rest.split('.').next())
            .filter(|seg| !seg.is_empty())
        {
            reserved.insert(first_segment.to_string());
        }
    }
    reserved
}

fn alloc_lazy_index_internal(preferred: &str, reserved: &mut HashSet<String>) -> String {
    if reserved.insert(preferred.to_string()) {
        return preferred.to_string();
    }
    let base = preferred.trim_start_matches('_');
    let mut suffix = 2usize;
    loop {
        let candidate = format!("_dwrt_{base}_{suffix}");
        if reserved.insert(candidate.clone()) {
            return candidate;
        }
        suffix += 1;
    }
}

pub fn render_lazy_index_with_contract(
    exports: &BTreeMap<String, (String, String)>,
    runtime_contract: Option<(u32, u32, &[&str])>,
) -> String {
    let mut reserved = collect_reserved_index_names(exports);
    let builtins_var = alloc_lazy_index_internal("_builtins", &mut reserved);
    let import_mod_var = alloc_lazy_index_internal("_import_module", &mut reserved);
    let (typing_import_line, type_checking_expr) = if reserved.insert("TYPE_CHECKING".to_string()) {
        (
            "from typing import TYPE_CHECKING\n".to_string(),
            "TYPE_CHECKING".to_string(),
        )
    } else if reserved.insert("typing".to_string()) {
        (
            "import typing\n".to_string(),
            "typing.TYPE_CHECKING".to_string(),
        )
    } else {
        let typing_var = alloc_lazy_index_internal("_typing", &mut reserved);
        (
            format!("import typing as {typing_var}\n"),
            format!("{typing_var}.TYPE_CHECKING"),
        )
    };
    let exports_var = alloc_lazy_index_internal("_EXPORTS", &mut reserved);
    let contract_fn = runtime_contract
        .as_ref()
        .map(|_| alloc_lazy_index_internal("_check_runtime_contract", &mut reserved));

    let has_multi_segment = exports
        .values()
        .any(|(module, _)| module.trim_start_matches('.').contains('.'));
    let has_sibling_leaf_collision = exports.iter().any(|(name, (module, _))| {
        let rest = module.strip_prefix('.').unwrap_or(module);
        !rest.contains('.') && rest != name && exports.contains_key(rest)
    });

    let mut out = String::from(HEADER);
    out.push_str(&format!("import builtins as {builtins_var}\n"));
    out.push_str(&format!(
        "from importlib import import_module as {import_mod_var}\n"
    ));
    out.push_str(&typing_import_line);
    out.push('\n');
    if let (Some((min_abi, max_abi, caps)), Some(fn_name)) = (runtime_contract, contract_fn) {
        let required_caps = caps
            .iter()
            .map(|cap| format!("\"{cap}\""))
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!(
            "def {fn_name}() -> None:\n\
             \x20   try:\n\
             \x20       import dynwinrt as _dynwinrt_pkg\n\
             \x20   except {builtins_var}.ModuleNotFoundError as _exc:\n\
             \x20       if _exc.name != \"dynwinrt\":\n\
             \x20           raise\n\
             \x20       return\n\
             \x20   _require = {builtins_var}.getattr(_dynwinrt_pkg, \"_require_runtime_contract\", None)\n\
             \x20   if not {builtins_var}.callable(_require):\n\
             \x20       raise {builtins_var}.RuntimeError(\n\
             \x20           \"Incompatible dynwinrt runtime: missing runtime ABI contract support \"\n\
             \x20           \"(generated bindings require ABI >={min_abi},<{max_abi}). \"\n\
             \x20           \"Upgrade 'dynwinrt' or regenerate bindings with a matching 'dynwinrt-codegen'.\"\n\
             \x20       )\n\
             \x20   _require({min_abi}, {max_abi}, ({required_caps},))\n\
             \n\
             \n\
             {fn_name}()\n\n",
        ));
    }
    out.push_str("__all__ = [\n");
    for name in exports.keys() {
        out.push_str(&format!("    \"{name}\",\n"));
    }
    out.push_str("]\n\n");
    out.push_str(&format!("{exports_var}: dict[str, tuple[str, str]] = {{\n"));
    for (name, (module, symbol)) in exports {
        out.push_str(&format!("    \"{name}\": (\"{module}\", \"{symbol}\"),\n"));
    }
    out.push_str("}\n\n");
    out.push_str(&format!(
        "def __dir__() -> list[str]:\n\
         \x20   return {builtins_var}.sorted(\n\
         \x20       {builtins_var}.set({builtins_var}.globals()) | {builtins_var}.set(__all__)\n\
         \x20   )\n\n\n",
    ));
    out.push_str(&format!("if {type_checking_expr}:\n"));
    if exports.is_empty() {
        out.push_str("    pass\n");
    } else {
        let mut by_module = BTreeMap::<&str, Vec<(&str, &str)>>::new();
        for (exported, (module, symbol)) in exports {
            by_module
                .entry(module.as_str())
                .or_default()
                .push((symbol.as_str(), exported.as_str()));
        }
        for (module, items) in by_module {
            let clauses = items
                .iter()
                .map(|(symbol, exported)| format!("{symbol} as {exported}"))
                .collect::<Vec<_>>()
                .join(", ");
            let private_ignore = if items.iter().any(|(symbol, _)| symbol.starts_with('_')) {
                "  # pyright: ignore[reportPrivateUsage]"
            } else {
                ""
            };
            out.push_str(&format!(
                "    from {module} import {clauses}{private_ignore}\n"
            ));
        }
    }
    out.push_str(&format!(
        "else:\n\
         \x20   def __getattr__(name: str) -> object:\n\
         \x20       try:\n\
         \x20           module_name, symbol_name = {exports_var}[name]\n\
         \x20       except {builtins_var}.KeyError:\n\
         \x20           raise {builtins_var}.AttributeError(\n\
         \x20               f\"module {{__name__!r}} has no attribute {{name!r}}\"\n\
         \x20           ) from None\n",
    ));
    if has_multi_segment {
        out.push_str(&format!(
            "\x20       parent_name = module_name.rpartition(\".\")[0]\n\
             \x20       if parent_name.strip(\".\"):\n\
             \x20           parent_mod = {import_mod_var}(parent_name, __name__)\n\
             \x20           if symbol_name in {builtins_var}.getattr(parent_mod, \"__all__\", ()):\n\
             \x20               candidate = {builtins_var}.getattr(parent_mod, symbol_name)\n\
             \x20               if not {builtins_var}.isinstance(candidate, {builtins_var}.type(parent_mod)):\n\
             \x20                   {builtins_var}.globals()[name] = candidate\n\
             \x20                   return candidate\n",
        ));
    }
    if has_sibling_leaf_collision {
        out.push_str(&format!(
            "\x20       parent_name, _, leaf_name = module_name.rpartition(\".\")\n\
             \x20       namespace = {builtins_var}.globals()\n\
             \x20       preserve_leaf = not parent_name and leaf_name != name and leaf_name in {exports_var}\n\
             \x20       had_leaf = preserve_leaf and leaf_name in namespace\n\
             \x20       prev_leaf = namespace[leaf_name] if had_leaf else None\n\
             \x20       target_mod = {import_mod_var}(module_name, __name__)\n\
             \x20       value = {builtins_var}.getattr(target_mod, symbol_name)\n\
             \x20       namespace[name] = value\n\
             \x20       if preserve_leaf and namespace.get(leaf_name) is target_mod:\n\
             \x20           if had_leaf:\n\
             \x20               namespace[leaf_name] = prev_leaf\n\
             \x20           else:\n\
             \x20               del namespace[leaf_name]\n\
             \x20       return value\n",
        ));
    } else {
        out.push_str(&format!(
            "\x20       value = {builtins_var}.getattr({import_mod_var}(module_name, __name__), symbol_name)\n\
             \x20       {builtins_var}.globals()[name] = value\n\
             \x20       return value\n",
        ));
    }
    out
}

fn render_lazy_index(exports: &BTreeMap<String, (String, String)>) -> String {
    render_lazy_index_with_contract(exports, None)
}

/// Generate a PEP 562 lazy Python `__init__.py` that re-exports all generated types.
pub fn generate_index(
    context: &PythonProjectionContext,
    classes: &[ClassMeta],
    interfaces: &[InterfaceMeta],
    enums: &[TypeMeta],
) -> String {
    let mut exports = BTreeMap::<String, (String, String)>::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut sorted_classes: Vec<_> = classes.iter().collect();
    sorted_classes.sort_by(|a, b| a.name.cmp(&b.name));
    for class in sorted_classes {
        if seen.insert(context.class_name(class)) {
            let identity = crate::types::TypeIdentity::named(
                crate::types::TypeIdentityKind::Class,
                class.namespace.clone(),
                class.name.clone(),
            );
            let module = format!(".{}", context.implementation_module(&identity));
            let name = context.projected_name(&identity);
            exports.entry(name.clone()).or_insert((module, name));
        }
    }
    let mut sorted_ifaces: Vec<_> = interfaces.iter().collect();
    sorted_ifaces.sort_by(|a, b| a.name.cmp(&b.name));
    for iface in sorted_ifaces {
        if !seen.insert(context.projected_name_for_interface(iface)) {
            continue;
        }
        let is_delegate = iface.is_delegate();
        let identity = iface.type_identity();
        let module = format!(".{}", context.implementation_module(&identity));
        let name = context.projected_name(&identity);
        let iid_name = format!("IID_{name}");
        exports
            .entry(iid_name.clone())
            .or_insert_with(|| (module.clone(), iid_name));
        if is_delegate {
            let param_types = format!("{name}_PARAM_TYPES");
            exports
                .entry(param_types.clone())
                .or_insert_with(|| (module.clone(), param_types));
        } else {
            exports
                .entry(name.clone())
                .or_insert_with(|| (module.clone(), name.clone()));
        }
        for helper in super::super::implementation::exports(context, iface) {
            exports
                .entry(helper.clone())
                .or_insert_with(|| (module.clone(), helper));
        }
    }
    let mut sorted_enums: Vec<_> = enums.iter().collect();
    sorted_enums.sort_by(|a, b| {
        let name_a = match a {
            TypeMeta::Enum { name, .. } => name.as_str(),
            _ => "",
        };
        let name_b = match b {
            TypeMeta::Enum { name, .. } => name.as_str(),
            _ => "",
        };
        name_a.cmp(name_b)
    });
    for en in sorted_enums {
        if let TypeMeta::Enum { .. } = en {
            if seen.insert(context.projected_name_for_type(en)) {
                let identity = en.type_identity();
                let module = format!(".{}", context.implementation_module(&identity));
                let name = context.projected_name(&identity);
                exports.entry(name.clone()).or_insert((module, name));
            }
        }
    }
    render_lazy_index(&exports)
}

/// Generate eager `from .module import ...` lines for a single type's facade builder.
pub fn generate_facade_index_lines(
    context: &PythonProjectionContext,
    classes: &[ClassMeta],
    interfaces: &[InterfaceMeta],
    enums: &[TypeMeta],
) -> String {
    let mut out = String::from(HEADER);
    let mut seen: HashSet<String> = HashSet::new();
    let mut sorted_classes: Vec<_> = classes.iter().collect();
    sorted_classes.sort_by(|a, b| a.name.cmp(&b.name));
    for class in sorted_classes {
        if seen.insert(context.class_name(class)) {
            let identity = crate::types::TypeIdentity::named(
                crate::types::TypeIdentityKind::Class,
                class.namespace.clone(),
                class.name.clone(),
            );
            let module = context.implementation_module(&identity);
            let name = context.projected_name(&identity);
            out.push_str(&format!("from .{} import {}  # noqa: F401\n", module, name));
        }
    }
    let mut sorted_ifaces: Vec<_> = interfaces.iter().collect();
    sorted_ifaces.sort_by(|a, b| a.name.cmp(&b.name));
    for iface in sorted_ifaces {
        if !seen.insert(context.projected_name_for_interface(iface)) {
            continue;
        }
        let is_delegate = iface.is_delegate();
        let identity = iface.type_identity();
        let module = context.implementation_module(&identity);
        let name = context.projected_name(&identity);
        if is_delegate {
            out.push_str(&format!(
                "from .{module} import IID_{iname}, {iname}_PARAM_TYPES  # noqa: F401\n",
                module = module,
                iname = name
            ));
        } else {
            out.push_str(&format!(
                "from .{module} import IID_{iname}, {iname}  # noqa: F401\n",
                module = module,
                iname = name
            ));
        }
        for helper in super::super::implementation::exports(context, iface) {
            out.push_str(&format!("from .{module} import {helper}  # noqa: F401\n"));
        }
    }
    let mut sorted_enums: Vec<_> = enums.iter().collect();
    sorted_enums.sort_by(|a, b| {
        let name_a = match a {
            TypeMeta::Enum { name, .. } => name.as_str(),
            _ => "",
        };
        let name_b = match b {
            TypeMeta::Enum { name, .. } => name.as_str(),
            _ => "",
        };
        name_a.cmp(name_b)
    });
    for en in sorted_enums {
        if let TypeMeta::Enum { .. } = en {
            if seen.insert(context.projected_name_for_type(en)) {
                let identity = en.type_identity();
                let module = context.implementation_module(&identity);
                let name = context.projected_name(&identity);
                out.push_str(&format!("from .{} import {}  # noqa: F401\n", module, name));
            }
        }
    }
    out
}

pub fn generate_struct_facade_index_lines(
    context: &PythonProjectionContext,
    structs: &[TypeMeta],
) -> String {
    let mut out = String::from(HEADER);
    let mut seen = HashSet::new();
    let mut sorted = structs.iter().collect::<Vec<_>>();
    sorted.sort_by_key(|typ| match typ {
        TypeMeta::Struct {
            namespace, name, ..
        } => format!("{namespace}.{name}"),
        _ => String::new(),
    });
    for typ in sorted {
        let TypeMeta::Struct {
            namespace, name, ..
        } = typ
        else {
            continue;
        };
        if !seen.insert((namespace, name)) {
            continue;
        }
        out.push_str(&format!(
            "from .{} import {}  # noqa: F401\n",
            context.implementation_module_for_type(typ),
            py_struct_export_names(typ).join(", ")
        ));
    }
    out
}

pub fn generate_public_index(
    context: &PythonProjectionContext,
    classes: &[ClassMeta],
    interfaces: &[InterfaceMeta],
    enums: &[TypeMeta],
) -> String {
    let mut exports = BTreeMap::<String, (String, String)>::new();
    let mut seen = HashSet::new();

    let mut classes = classes.iter().collect::<Vec<_>>();
    classes.sort_by(|left, right| left.name.cmp(&right.name));
    for class in classes {
        if seen.insert(context.class_name(class)) {
            let identity = crate::types::TypeIdentity::named(
                crate::types::TypeIdentityKind::Class,
                class.namespace.clone(),
                class.name.clone(),
            );
            let module = format!(".{}", context.public_qualified_module(&identity));
            let name = context.projected_name(&identity);
            exports.entry(name.clone()).or_insert((module, name));
        }
    }

    let mut interfaces = interfaces.iter().collect::<Vec<_>>();
    interfaces.sort_by(|left, right| left.name.cmp(&right.name));
    for interface in interfaces {
        let is_delegate = interface.is_delegate();
        let identity = interface.type_identity();
        let module = format!(".{}", context.public_qualified_module(&identity));
        if is_delegate {
            for helper in super::super::implementation::exports(context, interface) {
                exports
                    .entry(helper.clone())
                    .or_insert_with(|| (module.clone(), helper));
            }
        }
        if !is_delegate && seen.insert(context.projected_name_for_interface(interface)) {
            let name = context.projected_name(&identity);
            exports
                .entry(name.clone())
                .or_insert_with(|| (module.clone(), name));
            for helper in super::super::implementation::exports(context, interface) {
                exports
                    .entry(helper.clone())
                    .or_insert_with(|| (module.clone(), helper));
            }
        }
    }

    let mut enums = enums.iter().collect::<Vec<_>>();
    enums.sort_by_key(|typ| match typ {
        TypeMeta::Enum { name, .. } => name.as_str(),
        _ => "",
    });
    for typ in enums {
        let TypeMeta::Enum { .. } = typ else {
            continue;
        };
        if seen.insert(context.projected_name_for_type(typ)) {
            let identity = typ.type_identity();
            let module = format!(".{}", context.public_qualified_module(&identity));
            let name = context.projected_name(&identity);
            exports.entry(name.clone()).or_insert((module, name));
        }
    }
    render_lazy_index(&exports)
}

pub fn generate_struct_index(context: &PythonProjectionContext, structs: &[TypeMeta]) -> String {
    let mut exports = BTreeMap::<String, (String, String)>::new();
    let mut seen = HashSet::new();
    let mut sorted = structs.iter().collect::<Vec<_>>();
    sorted.sort_by_key(|typ| match typ {
        TypeMeta::Struct {
            namespace, name, ..
        } => format!("{namespace}.{name}"),
        _ => String::new(),
    });
    for typ in sorted {
        let TypeMeta::Struct {
            namespace, name, ..
        } = typ
        else {
            continue;
        };
        if !seen.insert((namespace, name)) {
            continue;
        }
        let module = format!(".{}", context.implementation_module_for_type(typ));
        for export_name in py_struct_export_names(typ) {
            exports
                .entry(export_name.clone())
                .or_insert_with(|| (module.clone(), export_name));
        }
    }
    render_lazy_index(&exports)
}

pub fn generate_public_struct_index(
    context: &PythonProjectionContext,
    structs: &[TypeMeta],
) -> String {
    let mut exports = BTreeMap::<String, (String, String)>::new();
    let mut seen = HashSet::new();
    let mut sorted = structs.iter().collect::<Vec<_>>();
    sorted.sort_by_key(|typ| match typ {
        TypeMeta::Struct {
            namespace, name, ..
        } => format!("{namespace}.{name}"),
        _ => String::new(),
    });
    for typ in sorted {
        let TypeMeta::Struct {
            namespace, name, ..
        } = typ
        else {
            continue;
        };
        if foundation_type(typ).is_some() || !seen.insert((namespace, name)) {
            continue;
        }
        let module = format!(".{}", context.public_qualified_module(&typ.type_identity()));
        exports
            .entry(name.clone())
            .or_insert_with(|| (module, name.clone()));
    }
    render_lazy_index(&exports)
}

fn parse_existing_lazy_export(line: &str) -> Option<(String, String, String)> {
    let line = line.trim();
    let line = line.strip_prefix('"')?;
    let (exported, line) = line.split_once("\": (\"")?;
    let (module, symbol) = line.split_once("\", \"")?;
    let symbol = symbol.strip_suffix("\"),")?;
    Some((exported.to_string(), module.to_string(), symbol.to_string()))
}

/// Append new types to an existing `__init__.py`, emitting a PEP 562 lazy index.
pub fn append_to_index(
    context: &PythonProjectionContext,
    existing: &str,
    classes: &[ClassMeta],
    interfaces: &[InterfaceMeta],
    enums: &[TypeMeta],
) -> String {
    let mut exports = BTreeMap::<String, (String, String)>::new();
    let mut exported_modules: HashSet<String> = HashSet::new();
    for line in existing.lines() {
        if let Some((exported, module, symbol)) = parse_existing_lazy_export(line) {
            exported_modules.insert(module.trim_start_matches('.').to_string());
            exports.entry(exported).or_insert((module, symbol));
        } else if line.starts_with("from .") {
            if let Some((source, names_raw)) = line
                .strip_prefix("from ")
                .and_then(|rest| rest.split_once(" import "))
            {
                let module = source.trim().to_string();
                exported_modules.insert(module.trim_start_matches('.').to_string());
                let names_part = names_raw.split('#').next().unwrap_or(names_raw);
                for item in names_part.split(',') {
                    let item = item.trim();
                    if item.is_empty() {
                        continue;
                    }
                    let (symbol, exported) = item
                        .split_once(" as ")
                        .map_or((item, item), |(s, a)| (s.trim(), a.trim()));
                    exports
                        .entry(exported.to_string())
                        .or_insert_with(|| (module.clone(), symbol.to_string()));
                }
            }
        }
    }

    let mut sorted_classes: Vec<_> = classes.iter().collect();
    sorted_classes.sort_by(|a, b| a.name.cmp(&b.name));
    for class in sorted_classes {
        let identity = crate::types::TypeIdentity::named(
            crate::types::TypeIdentityKind::Class,
            class.namespace.clone(),
            class.name.clone(),
        );
        let module = context.implementation_module(&identity);
        let name = context.projected_name(&identity);
        if !exported_modules.contains(&module) {
            exports
                .entry(name.clone())
                .or_insert_with(|| (format!(".{module}"), name));
        }
    }

    let mut sorted_ifaces: Vec<_> = interfaces.iter().collect();
    sorted_ifaces.sort_by(|a, b| a.name.cmp(&b.name));
    for iface in sorted_ifaces {
        let identity = iface.type_identity();
        let module = context.implementation_module(&identity);
        let name = context.projected_name(&identity);
        if exported_modules.contains(&module) || exports.contains_key(&name) {
            continue;
        }
        let dot_module = format!(".{module}");
        let iid_name = format!("IID_{name}");
        exports
            .entry(iid_name.clone())
            .or_insert_with(|| (dot_module.clone(), iid_name));
        if iface.is_delegate() {
            let param_types = format!("{name}_PARAM_TYPES");
            exports
                .entry(param_types.clone())
                .or_insert_with(|| (dot_module.clone(), param_types));
        } else {
            exports
                .entry(name.clone())
                .or_insert_with(|| (dot_module.clone(), name.clone()));
        }
        for helper in super::super::implementation::exports(context, iface) {
            exports
                .entry(helper.clone())
                .or_insert_with(|| (dot_module.clone(), helper));
        }
    }

    let mut sorted_enums: Vec<_> = enums.iter().collect();
    sorted_enums.sort_by(|a, b| {
        let name_a = match a {
            TypeMeta::Enum { name, .. } => name.as_str(),
            _ => "",
        };
        let name_b = match b {
            TypeMeta::Enum { name, .. } => name.as_str(),
            _ => "",
        };
        name_a.cmp(name_b)
    });
    for en in sorted_enums {
        if let TypeMeta::Enum { .. } = en {
            let identity = en.type_identity();
            let module = context.implementation_module(&identity);
            let projected_name = context.projected_name(&identity);
            if !exported_modules.contains(&module) {
                exports
                    .entry(projected_name.clone())
                    .or_insert_with(|| (format!(".{module}"), projected_name));
            }
        }
    }

    render_lazy_index(&exports)
}
