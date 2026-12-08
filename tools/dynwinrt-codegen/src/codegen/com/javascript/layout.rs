// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! JavaScript canonical module layout and relative import path helpers for Classic COM.

use crate::codegen::com::windows_relative_path_key;

pub(in crate::codegen::com) fn module_path(namespace: &str, name: &str) -> String {
    let namespace = crate::codegen::javascript_layout::canonical_namespace_path(namespace);
    if namespace.is_empty() {
        name.to_string()
    } else {
        format!("{namespace}/{name}")
    }
}

pub fn canonical_module_path(namespace: &str, name: &str) -> Result<String, String> {
    let path = module_path(namespace, name);
    windows_relative_path_key(&path)?;
    if path.split('/').next() == Some("unsafe") {
        return Err(format!(
            "Classic-COM module `{namespace}.{name}` collides with the reserved unsafe package"
        ));
    }
    if path == "_com_runtime" {
        return Err(format!(
            "Classic-COM module `{namespace}.{name}` collides with the reserved COM runtime module"
        ));
    }
    Ok(path)
}

pub fn canonical_module_file_path(
    namespace: &str,
    name: &str,
    extension: &str,
) -> Result<String, String> {
    let module = canonical_module_path(namespace, name)?;
    let path = format!("{module}.{extension}");
    windows_relative_path_key(&path)?;
    Ok(path)
}

pub(in crate::codegen::com) fn relative_module_specifier(
    from_namespace: &str,
    from_name: &str,
    to_namespace: &str,
    to_name: &str,
) -> String {
    let from = module_path(from_namespace, from_name);
    let to = module_path(to_namespace, to_name);
    let mut from_segments = from.split('/').collect::<Vec<_>>();
    from_segments.pop();
    let to_segments = to.split('/').collect::<Vec<_>>();
    let common = from_segments
        .iter()
        .zip(&to_segments)
        .take_while(|(left, right)| left == right)
        .count();
    let mut segments = vec![".."; from_segments.len() - common];
    segments.extend(to_segments[common..].iter().copied());
    let path = segments.join("/");
    if path.starts_with("../") {
        format!("{path}.js")
    } else {
        format!("./{path}.js")
    }
}

pub(in crate::codegen::com) fn canonical_namespace_depth(namespace: &str) -> usize {
    let path = crate::codegen::javascript_layout::canonical_namespace_path(namespace);
    if path.is_empty() {
        0
    } else {
        path.split('/').count()
    }
}

pub(in crate::codegen::com) fn rebase_runtime_import(
    import_name: String,
    parent_depth: usize,
) -> String {
    if !import_name.starts_with('.') || parent_depth == 0 {
        return import_name;
    }
    let prefix = "../".repeat(parent_depth);
    if let Some(import_name) = import_name.strip_prefix("./") {
        format!("{prefix}{import_name}")
    } else {
        format!("{prefix}{import_name}")
    }
}

pub(super) fn com_runtime_helper_specifier(from_namespace: &str) -> String {
    let depth = canonical_namespace_depth(from_namespace);
    if depth == 0 {
        "./_com_runtime.js".into()
    } else {
        format!("{}_com_runtime.js", "../".repeat(depth))
    }
}
