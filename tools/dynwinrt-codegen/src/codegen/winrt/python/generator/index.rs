// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Python package index generation (PEP 562 lazy `__init__.py` modules).

use std::collections::BTreeMap;

use super::super::native_types::foundation_type;
use super::structs::py_struct_export_names;
use super::*;

fn render_lazy_index(exports: &BTreeMap<String, (String, String)>) -> String {
    let mut out = String::from(HEADER);
    out.push_str("from importlib import import_module as _import_module\n");
    out.push_str("import typing as _typing\n\n");
    out.push_str("__all__ = [\n");
    for name in exports.keys() {
        out.push_str(&format!("    \"{name}\",\n"));
    }
    out.push_str("]\n\n");
    out.push_str("_EXPORTS: dict[str, tuple[str, str]] = {\n");
    for (name, (module, symbol)) in exports {
        out.push_str(&format!("    \"{name}\": (\"{module}\", \"{symbol}\"),\n"));
    }
    out.push_str("}\n\n");
    out.push_str("if _typing.TYPE_CHECKING:\n");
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
            out.push_str(&format!("    from {module} import {clauses}\n"));
        }
    }
    out.push_str(
        "else:\n\
         \x20   def __getattr__(name: str) -> object:\n\
         \x20       try:\n\
         \x20           module_name, symbol_name = _EXPORTS[name]\n\
         \x20       except KeyError:\n\
         \x20           raise AttributeError(\n\
         \x20               f\"module {__name__!r} has no attribute {name!r}\"\n\
         \x20           ) from None\n\
         \x20       value = getattr(_import_module(module_name, __name__), symbol_name)\n\
         \x20       globals()[name] = value\n\
         \x20       return value\n\
         \n\
         \n\
         def __dir__() -> list[str]:\n\
         \x20   return sorted(set(globals()) | set(__all__))\n",
    );
    out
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
