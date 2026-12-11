// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Idiomatic Python `snake_case` naming, Hungarian prefix stripping, and
//! keyword/builtin escaping for Classic COM projections.

use std::collections::HashMap;

/// Acronym-aware PascalCase / camelCase -> `snake_case` conversion.
///
/// Preserves existing underscores without doubling them so Win32 names such as
/// `WIN32_FIND_DATAW` normalize to `win32_find_dataw`, while `ITaskbarList3`
/// becomes `i_taskbar_list3`, `IShellLinkW` becomes `i_shell_link_w`, and
/// `GetUIObjectOf` becomes `get_ui_object_of`.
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

fn is_py_reserved_param(name: &str) -> bool {
    is_py_keyword(name)
        || matches!(
            name,
            "self"
                | "cls"
                | "type"
                | "object"
                | "bool"
                | "int"
                | "float"
                | "str"
                | "bytes"
                | "bytearray"
                | "memoryview"
                | "list"
                | "tuple"
                | "dict"
                | "set"
                | "frozenset"
                | "None"
                | "True"
                | "False"
        )
}

fn ensure_valid_identifier(mut name: String, fallback: &str) -> String {
    if name.is_empty() {
        return fallback.to_string();
    }
    if name.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        name.insert(0, '_');
    }
    name
}

/// Convert a COM method name to an idiomatic Python `snake_case` identifier,
/// escaping Python keywords with a trailing underscore.
pub(crate) fn py_method_name(raw: &str) -> String {
    let snake = ensure_valid_identifier(to_snake_case(raw), "method");
    if is_py_keyword(&snake) {
        format!("{snake}_")
    } else {
        snake
    }
}

/// Convert a COM parameter name to an idiomatic Python `snake_case` identifier,
/// stripping Win32 Hungarian prefixes and escaping Python keywords and
/// annotation-shadowing builtins (`self_`, `cls_`, `type_`, `bytes_`, etc.).
pub(crate) fn py_param_name(raw: &str, index: usize) -> String {
    if raw.is_empty() {
        return format!("arg_{index}");
    }
    let stripped = strip_hungarian(raw);
    let snake = ensure_valid_identifier(to_snake_case(stripped), &format!("arg_{index}"));
    if is_py_reserved_param(&snake) {
        format!("{snake}_")
    } else {
        snake
    }
}

/// Deduplicate a method's parameter names after Hungarian stripping / escaping
/// so two distinct COM parameters never collide in a Python `def` signature.
pub(crate) fn py_unique_param_names<'a>(
    raw_names: impl IntoIterator<Item = &'a str>,
) -> Vec<String> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut out = Vec::new();
    for (index, raw) in raw_names.into_iter().enumerate() {
        let base = py_param_name(raw, index);
        let entry = counts.entry(base.clone()).or_insert(0);
        *entry += 1;
        if *entry == 1 {
            out.push(base);
        } else {
            let mut suffix = *entry;
            let mut candidate = format!("{base}_{suffix}");
            while counts.contains_key(&candidate) {
                suffix += 1;
                candidate = format!("{base}_{suffix}");
            }
            counts.insert(candidate.clone(), 1);
            out.push(candidate);
        }
    }
    out
}

/// Convert a Win32 namespace segment or type name to a safe Python module
/// segment (`snake_case`, escaping Python keywords).
pub(crate) fn py_module_segment(raw: &str) -> String {
    let snake = ensure_valid_identifier(to_snake_case(raw), "module");
    if is_py_keyword(&snake) {
        format!("{snake}_")
    } else {
        snake
    }
}

/// Escape a COM enum member name so it is always a valid Python `Enum` member.
pub(crate) fn py_enum_member_name(raw: &str) -> String {
    let name = ensure_valid_identifier(raw.to_string(), "MEMBER");
    if is_py_keyword(&name) || matches!(name.as_str(), "mro" | "name" | "value") {
        format!("{name}_")
    } else {
        name
    }
}

pub(super) fn strip_hungarian(s: &str) -> &str {
    let prefixes = [
        "lpwsz", "pwsz", "lpsz", "psz", "pwstr", "pcwstr", "hwnd", "dw", "sz", "cb", "cx", "cy",
        "cw", "ch", "cn", "cc", "lp", "np", "ph", "pd", "pf", "pv", "ppv", "pp", "wsz",
    ];
    for p in prefixes {
        if let Some(rest) = s.strip_prefix(p)
            && rest.chars().next().is_some_and(|c| c.is_ascii_uppercase())
        {
            return rest;
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acronym_aware_snake_case_handles_com_names() {
        assert_eq!(to_snake_case("ITaskbarList3"), "i_taskbar_list3");
        assert_eq!(to_snake_case("IShellLinkW"), "i_shell_link_w");
        assert_eq!(to_snake_case("IPersistFile"), "i_persist_file");
        assert_eq!(to_snake_case("GetUIObjectOf"), "get_ui_object_of");
        assert_eq!(to_snake_case("WIN32_FIND_DATAW"), "win32_find_dataw");
        assert_eq!(to_snake_case("TBPFLAG"), "tbpflag");
        assert_eq!(to_snake_case("HrInit"), "hr_init");
        assert_eq!(to_snake_case("SetTabActive"), "set_tab_active");
        assert_eq!(to_snake_case("GetIDsOfNames"), "get_ids_of_names");
        assert_eq!(to_snake_case("GUIDs"), "guids");
        assert_eq!(to_snake_case("IMsTscAx"), "i_ms_tsc_ax");
        assert_eq!(to_snake_case("URL"), "url");
        assert_eq!(
            to_snake_case("IDataTransferManagerInterop"),
            "i_data_transfer_manager_interop"
        );
    }

    #[test]
    fn param_naming_strips_hungarian_and_escapes_keywords_and_builtins() {
        assert_eq!(py_param_name("hwndMDI", 0), "mdi");
        assert_eq!(py_param_name("hwndTab", 0), "tab");
        assert_eq!(py_param_name("pszFile", 0), "file");
        assert_eq!(py_param_name("dwFlags", 0), "flags");
        assert_eq!(py_param_name("", 2), "arg_2");

        for kw in [
            "from", "class", "async", "in", "as", "del", "return", "import", "global", "lambda",
            "pass", "yield", "await", "self", "cls", "type", "bytes", "int", "str", "object",
        ] {
            assert_eq!(py_param_name(kw, 0), format!("{kw}_"), "keyword `{kw}`");
        }
        assert_eq!(py_param_name("None", 0), "none");
        assert_eq!(py_enum_member_name("None"), "None_");
        assert_eq!(py_enum_member_name("False"), "False_");
        assert_eq!(py_enum_member_name("True"), "True_");
        assert_eq!(py_enum_member_name("from"), "from_");
    }

    #[test]
    fn method_names_escape_python_keywords_only() {
        assert_eq!(py_method_name("From"), "from_");
        assert_eq!(py_method_name("Import"), "import_");
        assert_eq!(py_method_name("Async"), "async_");
        assert_eq!(py_method_name("In"), "in_");
        assert_eq!(py_method_name("Class"), "class_");
        assert_eq!(py_method_name("Next"), "next");
        assert_eq!(py_method_name("Format"), "format");
    }

    #[test]
    fn duplicate_param_names_are_disambiguated_deterministically() {
        assert_eq!(
            py_unique_param_names(["hwndTab", "dwTab", "tab"]),
            vec!["tab", "tab_2", "tab_3"]
        );
    }
}
