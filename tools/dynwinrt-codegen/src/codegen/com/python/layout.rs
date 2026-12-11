// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Canonical Python package layout and relative import helpers for Classic COM
//! under `<output>/com/`.

use crate::codegen::com::windows_relative_path_key;

use super::naming::py_module_segment;

pub(crate) fn namespace_segments(namespace: &str) -> Vec<String> {
    namespace
        .split('.')
        .filter(|segment| !segment.is_empty())
        .map(py_module_segment)
        .collect()
}

pub(in crate::codegen::com) fn module_path(namespace: &str, name: &str) -> String {
    let mut segments = namespace_segments(namespace);
    segments.push(py_module_segment(name));
    segments.join("/")
}

/// Canonical relative Python module path inside `<output>/com/` (without extension).
///
/// E.g. `("Windows.Win32.UI.Shell", "ITaskbarList3")` ->
/// `"windows/win32/ui/shell/i_taskbar_list3"`.
pub fn canonical_py_module_path(namespace: &str, name: &str) -> Result<String, String> {
    if name.eq_ignore_ascii_case("_com_runtime")
        || name.eq_ignore_ascii_case("__init__")
        || name.eq_ignore_ascii_case("__pycache__")
    {
        return Err(format!(
            "Classic-COM Python module `{namespace}.{name}` collides with a reserved Python/runtime module name"
        ));
    }
    let path = module_path(namespace, name);
    windows_relative_path_key(&path)?;
    let segments: Vec<&str> = path.split('/').collect();
    if segments.first() == Some(&"unsafe") {
        return Err(format!(
            "Classic-COM Python module `{namespace}.{name}` collides with the reserved `unsafe` package"
        ));
    }
    if path == "_com_runtime" || segments.first() == Some(&"_com_runtime") {
        return Err(format!(
            "Classic-COM Python module `{namespace}.{name}` collides with the reserved COM runtime module"
        ));
    }
    if segments
        .iter()
        .any(|segment| matches!(*segment, "__init__" | "__pycache__"))
    {
        return Err(format!(
            "Classic-COM Python module `{namespace}.{name}` collides with a reserved Python package name"
        ));
    }
    Ok(path)
}

/// Canonical relative Python source/stub path inside `<output>/com/`.
pub fn canonical_py_module_file_path(
    namespace: &str,
    name: &str,
    extension: &str,
) -> Result<String, String> {
    let module = canonical_py_module_path(namespace, name)?;
    let path = format!("{module}.{extension}");
    windows_relative_path_key(&path)?;
    Ok(path)
}

/// Shortest Python relative import specifier from a module in `from_namespace`
/// to `to_namespace.to_name`.
pub(super) fn relative_module_import(
    from_namespace: &str,
    to_namespace: &str,
    to_name: &str,
) -> String {
    let from_segments = namespace_segments(from_namespace);
    let mut to_segments = namespace_segments(to_namespace);
    to_segments.push(py_module_segment(to_name));

    let common = from_segments
        .iter()
        .zip(&to_segments)
        .take_while(|(left, right)| left == right)
        .count();
    let dots = ".".repeat(from_segments.len() - common + 1);
    let tail = to_segments[common..].join(".");
    format!("{dots}{tail}")
}

/// Python relative import specifier from a module in `from_namespace` to
/// `<output>/com/_com_runtime.py`.
pub(super) fn com_runtime_relative_import(from_namespace: &str) -> String {
    let depth = namespace_segments(from_namespace).len();
    format!("{}_com_runtime", ".".repeat(depth + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_paths_follow_snake_case_package_layout() {
        assert_eq!(
            canonical_py_module_file_path("Windows.Win32.UI.Shell", "ITaskbarList3", "py").unwrap(),
            "windows/win32/ui/shell/i_taskbar_list3.py"
        );
        assert_eq!(
            canonical_py_module_file_path("Windows.Win32.UI.Shell", "TaskbarList", "pyi").unwrap(),
            "windows/win32/ui/shell/taskbar_list.pyi"
        );
        assert_eq!(
            canonical_py_module_file_path("Windows.Win32.UI.Shell", "IShellLinkW", "py").unwrap(),
            "windows/win32/ui/shell/i_shell_link_w.py"
        );
    }

    #[test]
    fn relative_import_dot_counts_are_exact() {
        assert_eq!(
            relative_module_import(
                "Windows.Win32.UI.Shell",
                "Windows.Win32.UI.Shell",
                "TBPFLAG"
            ),
            ".tbpflag"
        );
        assert_eq!(
            relative_module_import("Windows.Win32.UI.Shell", "Windows.Win32.Foundation", "RECT"),
            "...foundation.rect"
        );
        assert_eq!(
            relative_module_import("Windows.Win32.UI.Shell", "Custom.Other", "IFoo"),
            ".....custom.other.i_foo"
        );
        assert_eq!(
            com_runtime_relative_import("Windows.Win32.UI.Shell"),
            "....._com_runtime"
        );
        assert_eq!(com_runtime_relative_import(""), "._com_runtime");
    }

    #[test]
    fn reserved_windows_and_package_names_are_rejected() {
        assert!(canonical_py_module_path("Unsafe", "IFoo").is_err());
        assert!(canonical_py_module_path("", "_com_runtime").is_err());
        assert!(canonical_py_module_path("Windows.Con", "IFoo").is_err());
        assert!(canonical_py_module_path("Windows.Win32", "NUL").is_err());
    }
}
