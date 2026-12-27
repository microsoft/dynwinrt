// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Read-only metadata discovery. Only project native containers that survive filtering.

use crate::codegen::{com, win32, winrt};
use crate::{com_metadata as classic, meta, win32_metadata as flat};
use serde::Serialize;
use std::collections::BTreeMap;
use windows_metadata::reader::{Index, TypeCategory, TypeDef};
use windows_metadata::{ParamAttributes, Type, TypeAttributes, Value};

#[derive(Serialize)]
struct Entry<'a> {
    full_name: String,
    namespace: String,
    family: &'static str,
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    projected_name: Option<String>,
    #[serde(skip)]
    def: TypeDef<'a>,
    #[serde(skip)]
    function: Option<String>,
    #[serde(skip)]
    associated_interfaces: Vec<String>,
}

impl Entry<'_> {
    fn support(&mut self, result: Result<(), String>) {
        self.status = Some(if result.is_ok() {
            "safe-complete"
        } else {
            "safe-incomplete"
        });
        self.reason = result.err();
    }
}

enum Query<'a> {
    Exact(&'a str),
    Search {
        needle: String,
        family: &'a str,
        prefix: String,
        limit: usize,
    },
}

fn lookup<'a>(
    index: &'a Index,
    paths: &str,
    query: Query,
    lang: &str,
) -> Result<Vec<Entry<'a>>, String> {
    let family = match &query {
        Query::Exact(_) => "all",
        Query::Search { family, .. } => *family,
    };
    let mut entries = Vec::new();
    for def in index.all() {
        let ns = def.namespace();
        match &query {
            Query::Exact(name) if name.rsplit_once('.').map(|(ns, _)| ns) != Some(ns) => continue,
            Query::Search { prefix, .. }
                if !prefix.is_empty() && !ns.to_lowercase().starts_with(prefix) =>
            {
                continue;
            }
            _ => {}
        }
        let runtime = def.flags().contains(TypeAttributes::WindowsRuntime);
        if (family == "winrt" && !runtime) || (runtime && matches!(family, "com" | "win32")) {
            continue;
        }
        let mut add = |category: &'static str, kind, name: &str| {
            if family != "all" && family != category {
                return;
            }
            let full_name = format!("{ns}.{name}");
            let matches = match &query {
                Query::Exact(name) => full_name == *name,
                Query::Search { needle, .. } => full_name.to_lowercase().contains(needle),
            };
            if matches {
                entries.push(Entry {
                    full_name,
                    namespace: ns.into(),
                    family: category,
                    kind,
                    def,
                    function: (kind == "function").then(|| name.into()),
                    associated_interfaces: Vec::new(),
                    status: None,
                    reason: None,
                    projected_name: None,
                });
            }
        };
        match (runtime, def.category()) {
            (true, TypeCategory::Class) => add("winrt", "class", def.name()),
            (true, TypeCategory::Interface) => add("winrt", "interface", def.name()),
            (true, TypeCategory::Delegate) => add("winrt", "delegate", def.name()),
            (true, TypeCategory::Struct) => add("winrt", "struct", def.name()),
            (true, TypeCategory::Enum) => add("winrt", "enum", def.name()),
            (false, TypeCategory::Interface) => add("com", "interface", def.name()),
            (false, TypeCategory::Struct) if classic::is_com_coclass(&def)? => {
                add("com", "coclass", def.name())
            }
            (false, TypeCategory::Struct) => add("win32", "struct", def.name()),
            (false, TypeCategory::Enum) => add("win32", "enum", def.name()),
            (false, TypeCategory::Class) if matches!(family, "all" | "win32") => {
                for method in def.methods().filter(|m| m.impl_map().is_some()) {
                    add("win32", "function", method.name());
                }
            }
            _ => {}
        }
    }
    entries.sort_by(|a, b| {
        a.full_name
            .cmp(&b.full_name)
            .then(a.family.cmp(b.family))
            .then(a.kind.cmp(b.kind))
    });
    entries.dedup_by(|a, b| a.full_name == b.full_name && a.family == b.family && a.kind == b.kind);
    match query {
        Query::Search { limit, .. } => entries.truncate(limit),
        Query::Exact(name) if entries.len() > 1 => {
            let kinds = entries
                .iter()
                .map(|e| format!("{} {}", e.family, e.kind))
                .collect::<Vec<_>>();
            return Err(format!(
                "Ambiguous metadata name `{name}`: {}",
                kinds.join(", ")
            ));
        }
        Query::Exact(_) => {}
    }
    if entries.iter().any(|e| e.family == "com") {
        let session =
            classic::ComMetadataSession::try_open(paths)?.ok_or("Cannot load COM metadata")?;
        for entry in entries.iter_mut().filter(|e| e.family == "com") {
            let result = com_status(entry, paths, &session, lang);
            entry.support(result);
        }
    }
    if entries.iter().any(|e| e.family == "win32") {
        flat_status(&mut entries, paths, lang)?;
    }
    Ok(entries)
}

fn com_status(
    entry: &mut Entry,
    paths: &str,
    session: &classic::ComMetadataSession,
    lang: &str,
) -> Result<(), String> {
    let (ns, name) = (&entry.namespace, entry.def.name());
    if entry.kind == "coclass" {
        let class = classic::parse_com_coclass_with_com_session(session, ns, name)?
            .ok_or("No supported activation interface for this CLSID")?;
        entry.associated_interfaces = class
            .associated_interfaces
            .iter()
            .map(|i| format!("{}.{}", i.interface.namespace, i.interface.name))
            .collect();
        if lang == "py" {
            com::generate_py_com_coclass_files_with_session(&class, paths, session)?;
        } else {
            com::generate_com_coclass_files_with_session(&class, paths, session)?;
        }
    } else {
        let iface = classic::parse_com_interface_with_com_session(session, ns, name)?
            .ok_or("No supported Classic COM interface metadata or base chain")?;
        if lang == "py" {
            com::generate_complete_py_com_interface_files_with_session(&iface, paths, session)?;
        } else {
            com::generate_complete_com_interface_files_with_session(&iface, paths, session)?;
        }
    }
    Ok(())
}

// A flat struct or enum has no standalone generator. Report its actual export in the
// declaring namespace's Apis projection, not merely the presence of a native layout.
fn flat_status(entries: &mut [Entry], paths: &str, lang: &str) -> Result<(), String> {
    let context = flat::MetadataContext::load(paths)?;
    let mut containers = BTreeMap::new();
    for entry in entries.iter_mut().filter(|e| e.family == "win32") {
        let container = entry.function.as_ref().map_or("Apis", |_| entry.def.name());
        containers
            .entry((entry.namespace.clone(), container.to_owned()))
            .or_insert_with(Vec::new)
            .push(entry);
    }
    for ((ns, container), members) in containers {
        if let Err(reason) = win32::validate_container(&ns, &container) {
            for entry in members {
                entry.support(Err(reason.clone()));
            }
            continue;
        }
        let mut functions = BTreeMap::new();
        let mut types = BTreeMap::new();
        let mut reasons = BTreeMap::new();
        if let Some(raw) = flat::parse_apis_with_context(&context, &ns, &container) {
            let (enums, enumerations, omitted) = if lang == "py" {
                let result = win32::project_apis_py(&raw);
                let p = result.projected;
                for f in p.functions {
                    functions.insert(f.metadata_name, f.py_name);
                }
                for f in p.async_functions {
                    functions.insert(f.metadata_name, f.py_name);
                }
                for pod in p.pod_structs.values().filter(|p| p.namespace == ns) {
                    types.insert(pod.name.clone(), pod.symbol.clone());
                }
                for b in p
                    .native_builders
                    .into_iter()
                    .filter(|b| b.layout_namespace == ns)
                {
                    types.insert(b.layout_name, b.canonical_name);
                }
                (p.enums, p.enumerations, result.omitted)
            } else {
                let result = win32::project_apis(&raw);
                let p = result.projected;
                for f in p.functions {
                    functions.insert(f.metadata_name, f.js_name);
                }
                for f in &raw.functions {
                    let name = format!("{}Async", win32::javascript::project::camel_case(&f.name));
                    if p.async_functions.iter().any(|a| a.js_name == name) {
                        functions.insert(f.name.clone(), name);
                    }
                }
                for pod in p.pod_structs.values().filter(|p| p.namespace == ns) {
                    types.insert(pod.name.clone(), pod.symbol.clone());
                }
                for b in p
                    .native_builders
                    .into_iter()
                    .filter(|b| b.layout_namespace == ns)
                {
                    types.insert(b.layout_name, b.js_name);
                }
                (p.enums, p.enumerations, result.omitted)
            };
            for e in enums.into_iter().filter(|e| e.namespace == ns) {
                types.insert(e.name.clone(), e.name);
            }
            for f in &raw.functions {
                let name = if lang == "py" {
                    win32::python::naming::py_function_name(&f.name)
                } else {
                    win32::javascript::project::camel_case(&f.name)
                };
                if enumerations.iter().any(|e| e.name == name) {
                    functions.insert(f.name.clone(), name);
                }
            }
            for omission in omitted {
                reasons.insert(omission.identity, omission.reason);
            }
        }
        for e in members {
            let name = e.function.as_deref().unwrap_or(e.def.name());
            let identity = format!("{ns}.{container}::{name}");
            let exports = if e.function.is_some() {
                &functions
            } else {
                &types
            };
            if e.function.is_some()
                && let Some(reason) = reasons.get(&identity)
            {
                e.support(Err(reason.clone()));
            } else if let Some(projected) = exports.get(name) {
                e.projected_name = Some(projected.clone());
                e.support(Ok(()));
            } else {
                e.support(Err(format!(
                    "No safe {} export in {ns}.{container}",
                    e.kind
                )));
            }
        }
    }
    Ok(())
}

fn type_name(ty: &Type) -> String {
    match ty {
        Type::Name(n) => {
            let mut name = format!("{}.{}", n.namespace, n.name);
            if !n.generics.is_empty() {
                name.push_str(&format!(
                    "<{}>",
                    n.generics
                        .iter()
                        .map(type_name)
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            name
        }
        Type::Generic(i) => format!("T{i}"),
        Type::PtrMut(t, n) => format!("{}{}", type_name(t), "*".repeat(*n)),
        Type::PtrConst(t, n) => format!("const {}{}", type_name(t), "*".repeat(*n)),
        Type::ConstRef(t) => format!("const {}&", type_name(t)),
        Type::Array(t) => format!("{}[]", type_name(t)),
        Type::ArrayRef(t) => format!("{}[]&", type_name(t)),
        Type::ArrayFixed(t, n) => format!("{}[{n}]", type_name(t)),
        scalar => format!("{scalar:?}"),
    }
}

#[derive(Serialize)]
struct Details<'a> {
    #[serde(flatten)]
    entry: Entry<'a>,
    lang: &'a str,
    iid: Option<String>,
    clsid: Option<String>,
    dll: Option<String>,
    export: Option<String>,
    base: Option<String>,
    interfaces: Vec<String>,
    methods: Vec<Member>,
    fields: Vec<String>,
}

#[derive(Serialize)]
struct Member {
    name: String,
    kind: &'static str,
    signature: String,
    projected_name: Option<String>,
}

fn details<'a>(entry: Entry<'a>, lang: &'a str) -> Result<Details<'a>, String> {
    let def = entry.def;
    let generics = def
        .generic_params()
        .enumerate()
        .map(|(i, _)| Type::Generic(i as u16))
        .collect::<Vec<_>>();
    let mut methods = Vec::new();
    for m in def
        .methods()
        .filter(|m| entry.function.as_deref().is_none_or(|f| f == m.name()))
    {
        let sig = m.signature(&generics);
        let params = sig
            .types
            .iter()
            .enumerate()
            .map(|(i, ty)| {
                let Some(p) = m.params().find(|p| p.sequence() as usize == i + 1) else {
                    return type_name(ty);
                };
                let direction = if p.flags().contains(ParamAttributes::Out) {
                    if p.flags().contains(ParamAttributes::In) {
                        "inout "
                    } else {
                        "out "
                    }
                } else {
                    ""
                };
                format!("{direction}{}: {}", p.name(), type_name(ty))
            })
            .collect::<Vec<_>>()
            .join(", ");
        let name = m.name();
        let (kind, short, event_prefix) = match name.split_once('_') {
            Some(("get" | "put" | "set", short)) => ("property", short, None),
            Some(("add", short)) => ("event", short, Some("on")),
            Some(("remove", short)) => ("event", short, Some("off")),
            _ if name == ".ctor" => ("constructor", name, None),
            _ => ("method", name, None),
        };
        let projected_name = if entry.family == "winrt" && kind != "constructor" {
            let projected = if lang == "py" {
                let suffix = winrt::python::naming::to_snake_case(short);
                match event_prefix {
                    Some(prefix) => format!("{prefix}_{suffix}"),
                    None => suffix,
                }
            } else {
                let suffix = winrt::javascript::naming::to_camel_case(short);
                match event_prefix {
                    Some(prefix) => {
                        format!("{prefix}{}", winrt::javascript::naming::capitalize(&suffix))
                    }
                    None => suffix,
                }
            };
            Some(projected)
        } else {
            entry.projected_name.clone()
        };
        methods.push(Member {
            name: name.into(),
            kind,
            signature: format!("{name}({params}) -> {}", type_name(&sig.return_type)),
            projected_name,
        });
    }
    let mut fields = Vec::new();
    if entry.function.is_none() {
        for field in def.fields().filter(|f| f.name() != "value__") {
            let mut text = format!("{}: {}", field.name(), type_name(&field.ty()));
            if let Some(c) = field.constant() {
                let value = match c.value() {
                    Value::I8(v) => v.to_string(),
                    Value::U8(v) => v.to_string(),
                    Value::I16(v) => v.to_string(),
                    Value::U16(v) => v.to_string(),
                    Value::I32(v) => v.to_string(),
                    Value::U32(v) => v.to_string(),
                    Value::I64(v) => v.to_string(),
                    Value::U64(v) => v.to_string(),
                    other => format!("{other:?}"),
                };
                text.push_str(&format!(" = {value}"));
            }
            fields.push(text);
        }
    }
    let function = def
        .methods()
        .find(|m| entry.function.as_deref() == Some(m.name()));
    let map = function.as_ref().and_then(|m| m.impl_map());
    let guid = meta::extract_iid(&def)?;
    Ok(Details {
        iid: if entry.kind == "coclass" {
            None
        } else {
            guid.clone()
        },
        clsid: if entry.kind == "coclass" { guid } else { None },
        dll: map.as_ref().map(|m| m.import_scope().name().into()),
        export: map.map(|m| m.import_name().into()),
        base: def
            .extends()
            .filter(|b| b.namespace() != "System")
            .map(|b| format!("{}.{}", b.namespace(), b.name())),
        interfaces: def
            .interface_impls()
            .map(|i| type_name(&i.interface(&generics)))
            .chain(entry.associated_interfaces.iter().cloned())
            .collect(),
        entry,
        lang,
        methods,
        fields,
    })
}

fn print_json(value: &impl Serialize) -> Result<(), String> {
    println!(
        "{}",
        serde_json::to_string(value).map_err(|e| e.to_string())?
    );
    Ok(())
}

pub fn search(
    paths: &str,
    query: &str,
    kind: &str,
    namespace: Option<&str>,
    limit: usize,
    json: bool,
) -> Result<(), String> {
    search_with_lang(paths, query, kind, namespace, limit, "js", json)
}

pub fn search_with_lang(
    paths: &str,
    query: &str,
    kind: &str,
    namespace: Option<&str>,
    limit: usize,
    lang: &str,
    json: bool,
) -> Result<(), String> {
    let index = meta::try_load_index(paths)?.ok_or("Cannot load metadata")?;
    let entries = lookup(
        &index,
        paths,
        Query::Search {
            needle: query.to_lowercase(),
            family: kind,
            prefix: namespace.unwrap_or_default().to_lowercase(),
            limit,
        },
        lang,
    )?;
    if json {
        return print_json(&entries);
    }
    println!("FULL NAME\tFAMILY\tKIND\tNAMESPACE\tSTATUS");
    for e in entries {
        println!(
            "{}\t{}\t{}\t{}\t{} {}",
            e.full_name,
            e.family,
            e.kind,
            e.namespace,
            e.status.unwrap_or("-"),
            e.reason
                .unwrap_or_default()
                .replace(['\n', '\r', '\t'], " ")
        );
    }
    Ok(())
}

pub fn inspect(paths: &str, name: &str, lang: &str, json: bool) -> Result<(), String> {
    let index = meta::try_load_index(paths)?.ok_or("Cannot load metadata")?;
    let entry = lookup(&index, paths, Query::Exact(name), lang)?
        .pop()
        .ok_or_else(|| {
            format!(
                "`{name}` not found; try search {}",
                name.rsplit('.').next().unwrap_or(name)
            )
        })?;
    let d = details(entry, lang)?;
    if json {
        return print_json(&d);
    }
    println!(
        "{} ({} {})\nNamespace: {}",
        d.entry.full_name, d.entry.family, d.entry.kind, d.entry.namespace
    );
    for (label, value) in [
        ("IID", d.iid),
        ("CLSID", d.clsid),
        ("DLL", d.dll),
        ("Export", d.export),
        ("Base", d.base),
    ] {
        if let Some(v) = value {
            println!("{label}: {v}");
        }
    }
    if let Some(status) = d.entry.status {
        println!(
            "Projection ({lang}): {status} {}",
            d.entry.reason.unwrap_or_default()
        );
    }
    for i in d.interfaces {
        println!("Interface: {i}");
    }
    for m in d.methods {
        println!(
            "{}: {}{}",
            m.kind,
            m.signature,
            m.projected_name
                .map(|n| format!(" [{lang}: {n}]"))
                .unwrap_or_default()
        );
    }
    for f in d.fields {
        println!("Field: {f}");
    }
    Ok(())
}
