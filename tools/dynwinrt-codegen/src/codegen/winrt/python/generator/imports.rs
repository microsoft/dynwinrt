// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Python generated-module import formatting and unused-import pruning.

use std::collections::{BTreeMap, HashSet};

pub(super) use super::super::naming::format_py_type_import;

/// Collect all ASCII Python identifier tokens appearing anywhere in `source`
/// (code, annotations, and quoted forward references) so import filtering
/// never drops a symbol needed at runtime or by static type checkers.
pub(crate) fn collect_identifiers(source: &str) -> HashSet<&str> {
    let mut ids = HashSet::new();
    let bytes = source.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            ids.insert(&source[start..i]);
        } else {
            i += 1;
        }
    }
    ids
}

/// Return the local bound name of an import item such as `"Foo"` or `"Foo as Bar"`.
pub(crate) fn import_local_name(item: &str) -> &str {
    item.trim()
        .split_once(" as ")
        .map_or_else(|| item.trim(), |(_, alias)| alias.trim())
}

/// Format a `from <module> import ...` statement keeping only items whose local
/// bound name appears in `used`, preserving order and deduplicating.
pub(crate) fn format_filtered_from_import(
    module: &str,
    candidates: &[String],
    used: &HashSet<&str>,
) -> String {
    let mut kept = Vec::new();
    let mut seen = HashSet::new();
    for item in candidates {
        let trimmed = item.trim();
        let local = import_local_name(trimmed);
        if used.contains(local) && seen.insert(trimmed.to_string()) {
            kept.push(trimmed.to_string());
        }
    }
    format_from_import_list(module, &kept)
}

pub(crate) fn format_from_import_list(module: &str, items: &[String]) -> String {
    if items.is_empty() {
        return String::new();
    }
    let single = format!("from {module} import {}\n", items.join(", "));
    if single.len() <= 100 {
        return single;
    }
    let mut out = format!("from {module} import (\n");
    let mut line = String::from("    ");
    for (idx, item) in items.iter().enumerate() {
        let sep = if idx + 1 < items.len() { ", " } else { "," };
        if line.len() > 4 && line.len() + item.len() + sep.len() > 96 {
            out.push_str(line.trim_end());
            out.push('\n');
            line.clear();
            line.push_str("    ");
        }
        line.push_str(item);
        line.push_str(sep);
    }
    if line.len() > 4 {
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out.push_str(")\n");
    out
}

/// Filter a list of `from .mod import A, B  # noqa: F401\n` lines against `used`,
/// merging entries from the same module and dropping unused symbols.
pub(crate) fn filter_relative_import_lines(
    context: &super::PythonProjectionContext,
    lines: Vec<String>,
    used: &HashSet<&str>,
) -> Vec<String> {
    let mut by_module: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for line in lines {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("from .") else {
            continue;
        };
        let Some((module, after)) = rest.split_once(" import ") else {
            continue;
        };
        let names_part = after.split('#').next().unwrap_or(after).trim();
        let entry = by_module.entry(module.to_string()).or_default();
        for item in names_part.split(',') {
            let item = item.trim();
            if item.is_empty() {
                continue;
            }
            if used.contains(import_local_name(item))
                && !entry.iter().any(|existing| existing == item)
            {
                entry.push(item.to_string());
            }
        }
    }
    by_module
        .into_iter()
        .filter(|(_, items)| !items.is_empty())
        .map(|(module, mut items)| {
            items.sort();
            let module = context.relative_module(&module);
            format!("from {module} import {}  # noqa: F401\n", items.join(", "))
        })
        .collect()
}

pub(super) fn emit_type_checking_imports(out: &mut String, imports: Vec<String>) {
    let mut imports = imports;
    imports.sort();
    imports.dedup();
    if imports.is_empty() {
        return;
    }

    out.push_str("if TYPE_CHECKING:\n");
    for import in imports {
        out.push_str("    ");
        out.push_str(&import);
    }
    out.push('\n');
}
