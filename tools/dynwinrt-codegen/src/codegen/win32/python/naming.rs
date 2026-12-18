// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Idiomatic Python PEP 8 `snake_case` naming, Hungarian prefix stripping,
//! keyword/builtin escaping, and shared handle-brand classification for Flat
//! Win32 code generation.

use std::collections::BTreeSet;

use super::super::shared::ir::{ParameterContract, Subsystem, ValueType};

/// Canonical Win32 handles exported directly by `dynwinrt.win32` (backed by
/// `dynwinrt._handles`) so cross-namespace Flat Win32 and Classic COM calls
/// share the exact same `NewType` identities under `mypy --strict` / `pyright`.
pub(crate) const RUNTIME_SHARED_HANDLES: &[&str] = &[
    "HANDLE",
    "HWND",
    "HACCEL",
    "HBITMAP",
    "HBRUSH",
    "HCERTSTORE",
    "HCURSOR",
    "HDC",
    "HDESK",
    "HDWP",
    "HENHMETAFILE",
    "HFILE",
    "HFONT",
    "HGDIOBJ",
    "HGLOBAL",
    "HHOOK",
    "HICON",
    "HIMAGELIST",
    "HINSTANCE",
    "HKEY",
    "HKL",
    "HLOCAL",
    "HMENU",
    "HMETAFILE",
    "HMODULE",
    "HMONITOR",
    "HPALETTE",
    "HPEN",
    "HRAWINPUT",
    "HRGN",
    "HRSRC",
    "HTHEME",
    "HWINSTA",
    "SC_HANDLE",
    "SERVICE_STATUS_HANDLE",
    "DPI_AWARENESS_CONTEXT",
    "SOCKET",
];

pub(crate) fn is_runtime_shared_handle(name: &str) -> bool {
    RUNTIME_SHARED_HANDLES.contains(&name)
}

/// Acronym-aware PascalCase / camelCase -> `snake_case` conversion.
pub(crate) fn to_snake_case(s: &str) -> String {
    if s.is_empty() {
        return String::new();
    }
    let mut result = String::with_capacity(s.len() + 4);
    let chars: Vec<char> = s.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if c == '_' {
            if !result.ends_with('_') && !result.is_empty() {
                result.push('_');
            }
            continue;
        }
        if c.is_ascii_uppercase() {
            if i > 0 {
                let prev = chars[i - 1];
                let prev_lower_or_digit = prev.is_ascii_lowercase() || prev.is_ascii_digit();
                let next_lower = i + 1 < chars.len() && chars[i + 1].is_ascii_lowercase();
                let is_plural_acronym_tail = next_lower
                    && chars[i + 1] == 's'
                    && (i + 2 == chars.len() || !chars[i + 2].is_ascii_lowercase())
                    && prev.is_ascii_uppercase()
                    && ((i >= 2 && chars[i - 2].is_ascii_uppercase()) || (prev == 'I' && c == 'D'));
                if (prev_lower_or_digit
                    || (next_lower && prev.is_ascii_uppercase() && !is_plural_acronym_tail))
                    && !result.ends_with('_')
                    && !result.is_empty()
                {
                    result.push('_');
                }
            }
            result.push(c.to_ascii_lowercase());
        } else {
            result.push(c.to_ascii_lowercase());
        }
    }
    result.trim_matches('_').to_string()
}

pub(crate) fn is_py_keyword(name: &str) -> bool {
    matches!(
        name,
        "False"
            | "None"
            | "True"
            | "and"
            | "as"
            | "assert"
            | "async"
            | "await"
            | "break"
            | "class"
            | "continue"
            | "def"
            | "del"
            | "elif"
            | "else"
            | "except"
            | "finally"
            | "for"
            | "from"
            | "global"
            | "if"
            | "import"
            | "in"
            | "is"
            | "lambda"
            | "nonlocal"
            | "not"
            | "or"
            | "pass"
            | "raise"
            | "return"
            | "try"
            | "while"
            | "with"
            | "yield"
    )
}

pub(crate) fn is_py_annotation_builtin(name: &str) -> bool {
    matches!(
        name,
        "bool"
            | "int"
            | "float"
            | "str"
            | "bytes"
            | "bytearray"
            | "memoryview"
            | "tuple"
            | "list"
            | "dict"
            | "set"
            | "frozenset"
            | "object"
            | "type"
    )
}

fn is_py_reserved_param(name: &str) -> bool {
    is_py_keyword(name)
        || is_py_annotation_builtin(name)
        || matches!(
            name,
            "self"
                | "cls"
                | "subsystem"
                | "ValueError"
                | "TypeError"
                | "OverflowError"
                | "RuntimeError"
        )
}

pub(crate) const PY_RESERVED_AND_GLOBAL_NAMES: &[&str] = &[
    // Python keywords
    "False",
    "None",
    "True",
    "and",
    "as",
    "assert",
    "async",
    "await",
    "break",
    "class",
    "continue",
    "def",
    "del",
    "elif",
    "else",
    "except",
    "finally",
    "for",
    "from",
    "global",
    "if",
    "import",
    "in",
    "is",
    "lambda",
    "nonlocal",
    "not",
    "or",
    "pass",
    "raise",
    "return",
    "try",
    "while",
    "with",
    "yield",
    // Builtins used in generated code & annotations
    "bool",
    "int",
    "float",
    "str",
    "bytes",
    "bytearray",
    "memoryview",
    "tuple",
    "list",
    "dict",
    "set",
    "frozenset",
    "object",
    "type",
    "isinstance",
    "getattr",
    "len",
    "ValueError",
    "TypeError",
    "OverflowError",
    "RuntimeError",
    // Module metadata
    "apis",
    "sys",
    "__all__",
    "__name__",
    "__doc__",
    "__file__",
];

fn ensure_valid_identifier(mut name: String, fallback: &str) -> String {
    if name.is_empty() {
        return fallback.to_string();
    }
    if name.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        name.insert(0, '_');
    }
    name
}

pub(crate) fn py_function_name(raw: &str) -> String {
    let snake = ensure_valid_identifier(to_snake_case(raw), "func");
    if is_py_keyword(&snake) || is_py_annotation_builtin(&snake) || snake == "apis" {
        format!("{snake}_")
    } else {
        snake
    }
}

pub fn py_module_segment(raw: &str) -> String {
    let snake = ensure_valid_identifier(to_snake_case(raw), "module");
    if is_py_keyword(&snake) {
        format!("{snake}_")
    } else {
        snake
    }
}

pub(crate) fn py_subsystem_initializer_name(subsystem: Subsystem) -> &'static str {
    match subsystem {
        Subsystem::Winsock => "init_winsock",
        Subsystem::GdiPlus => "init_gdi_plus",
        Subsystem::MediaFoundation => "init_media_foundation",
    }
}

pub(crate) fn py_enum_member_name(raw: &str) -> String {
    let name = ensure_valid_identifier(raw.to_string(), "MEMBER");
    if is_py_keyword(&name) || matches!(name.as_str(), "mro" | "name" | "value") {
        format!("{name}_")
    } else {
        name
    }
}

pub(crate) fn py_input_name(raw: &str, index: usize) -> String {
    let stripped = strip_prefix(raw);
    let candidate = if stripped.is_empty() {
        format!("arg_{index}")
    } else {
        ensure_valid_identifier(to_snake_case(stripped), &format!("arg_{index}"))
    };
    if is_py_reserved_param(&candidate) {
        format!("{candidate}_")
    } else {
        candidate
    }
}

pub(crate) fn py_output_name(parameter: &ParameterContract) -> String {
    if let Some(name) = parameter.typ.com_output_name() {
        return escape_output_field(to_snake_case(name));
    }
    if matches!(parameter.typ, ValueType::OwnedStringOut(_)) {
        for prefix in ["lplpsz", "ppsz", "lpsz", "psz"] {
            if let Some(rest) = parameter.name.strip_prefix(prefix) {
                if rest.is_empty() {
                    return "value".into();
                }
                if rest.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
                    let candidate = ensure_valid_identifier(to_snake_case(rest), "value");
                    let candidate = if candidate == "result" {
                        "value".into()
                    } else {
                        candidate
                    };
                    return escape_output_field(candidate);
                }
            }
        }
    }
    if let ValueType::Handle { name, .. } = &parameter.typ
        && parameter.name.to_ascii_lowercase().ends_with("result")
    {
        let stripped = name.trim_start_matches('H');
        if !stripped.is_empty() {
            return escape_output_field(ensure_valid_identifier(to_snake_case(stripped), "handle"));
        }
    }
    let mut name = strip_prefix(&parameter.name).to_string();
    let lower = parameter.name.to_ascii_lowercase();
    if lower.contains("cb") {
        name.push_str("Size");
    } else if lower.contains("cch") || lower.contains("ch") {
        name.push_str("Length");
    }
    if name.eq_ignore_ascii_case("result") {
        name = "value".into();
    }
    escape_output_field(ensure_valid_identifier(to_snake_case(&name), "value"))
}

fn escape_output_field(candidate: String) -> String {
    if is_py_keyword(&candidate)
        || is_py_annotation_builtin(&candidate)
        || matches!(candidate.as_str(), "status" | "result" | "last_error")
    {
        format!("{candidate}_")
    } else {
        candidate
    }
}

pub(crate) fn py_builder_field_name(stripped: &str, used: &mut BTreeSet<String>) -> String {
    let mut candidate = ensure_valid_identifier(to_snake_case(stripped), "field");
    if is_py_reserved_param(&candidate) || candidate == "value" {
        candidate.push('_');
    }
    unique_name(candidate, used)
}

pub(crate) fn py_pod_field_name(raw: &str, used: &mut BTreeSet<String>) -> String {
    let mut candidate = ensure_valid_identifier(to_snake_case(raw), "field");
    const RESERVED: &[&str] = &[
        "self",
        "cls",
        "native",
        "native_struct",
        "byte_size",
        "alignment",
        "descriptor",
        "to_bytes",
        "from_bytes",
        "from_native",
        "zeroed",
        "clone",
        "read_utf16_field",
        "write_utf16_field",
        "read_ansi_field",
        "write_ansi_field",
        "SIZE",
        "ALIGNMENT",
        "DESCRIPTOR",
        "_struct",
        "data",
    ];
    while is_py_keyword(&candidate)
        || is_py_annotation_builtin(&candidate)
        || RESERVED.contains(&candidate.as_str())
        || used.contains(&candidate)
    {
        candidate.push('_');
    }
    used.insert(candidate.clone());
    candidate
}

pub(crate) fn unique_name(mut name: String, used: &mut BTreeSet<String>) -> String {
    while !used.insert(name.clone()) {
        name.push('_');
    }
    name
}

fn strip_prefix(value: &str) -> &str {
    for prefix in [
        "lpp", "lpcb", "lpch", "lpcch", "lpdw", "lp", "pp", "phk", "ph", "pcb", "pdw", "pcch",
        "pch", "p",
    ] {
        if let Some(rest) = value.strip_prefix(prefix)
            && rest
                .chars()
                .next()
                .is_some_and(|character| character.is_ascii_uppercase())
        {
            return rest;
        }
    }
    value
}

pub(crate) fn py_string_literal(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0' => out.push_str("\\x00"),
            c if (c as u32) < 0x20 || c == '\x7f' => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win32_snake_case_naming_is_idiomatic() {
        assert_eq!(py_function_name("RegOpenKeyExW"), "reg_open_key_ex_w");
        assert_eq!(py_function_name("GetSystemTime"), "get_system_time");
        assert_eq!(py_function_name("PtInRect"), "pt_in_rect");
        assert_eq!(
            py_function_name("SHGetKnownFolderPath"),
            "sh_get_known_folder_path"
        );
        assert_eq!(py_function_name("CreateProcessW"), "create_process_w");
        assert_eq!(py_function_name("CryptProtectData"), "crypt_protect_data");
        assert_eq!(py_function_name("From"), "from_");
        assert_eq!(py_function_name("Type"), "type_");
        assert_eq!(py_function_name("Bytes"), "bytes_");
        assert_eq!(py_input_name("lpIn", 0), "in_");
        assert_eq!(py_input_name("class", 0), "class_");
        assert_eq!(py_input_name("dwFlags", 0), "dw_flags");
        assert_eq!(py_input_name("lpSubKey", 0), "sub_key");
    }
}
