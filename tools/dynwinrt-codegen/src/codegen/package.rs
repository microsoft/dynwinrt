// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Emit `package.json` for a generated bindings package containing WinRT,
//! Classic COM, and flat Win32 domains.

use std::collections::BTreeSet;

pub struct PackageManifestInput<'a> {
    pub subpath_names: &'a BTreeSet<String>,
}

pub struct BindingsPackageManifestInput<'a> {
    pub has_winrt_root: bool,
    pub has_winrt_runtime: bool,
    pub has_com_output: bool,
    pub winrt_subpath_names: &'a BTreeSet<String>,
}

pub const PYTHON_REQUIRES_PYTHON: &str = ">=3.11,<3.16";
pub const PYTHON_RUNTIME_ABI_VERSION: u32 = 1;
pub const PYTHON_RUNTIME_ABI_MAX_EXCLUSIVE: u32 = PYTHON_RUNTIME_ABI_VERSION + 1;
pub const PYTHON_REQUIRED_RUNTIME_CAPABILITIES: &[&str] = &[
    "winrt-core",
    "projected-lifetime-scope",
    "interface-implementations",
    "try-query-interface",
    "collection-views",
    "projection-support-v1",
];
pub const PYTHON_COMPOSABLE_OVERRIDES_CAPABILITY: &str = "composable-overrides";

pub struct PythonPackageManifestInput<'a> {
    pub distribution_name: &'a str,
    pub import_name: &'a str,
    pub package_version: &'a str,
    pub runtime_version: &'a str,
    pub namespace_packages: &'a [String],
}

/// Shared distribution metadata used by both `pyproject.toml` generation
/// (`_dynwinrt_build.py`) and direct wheel emission (`--emit-wheel`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PythonDistributionMetadata {
    pub distribution_name: String,
    pub import_name: String,
    pub package_version: String,
    pub requires_python: &'static str,
    pub runtime_dependency: String,
    pub platform_tags: Vec<String>,
    /// Sorted `(group, key, value)` entry points.
    pub entry_points: Vec<(String, String, String)>,
    pub has_winrt_package: bool,
    pub include_com_package: bool,
    pub include_win32_package: bool,
}

impl PythonDistributionMetadata {
    pub fn new(
        input: &PythonPackageManifestInput<'_>,
        winappsdk: bool,
        platform_tags: &[String],
    ) -> Self {
        Self::with_all_packages(input, winappsdk, platform_tags, true, false, false)
    }

    pub fn with_packages(
        input: &PythonPackageManifestInput<'_>,
        winappsdk: bool,
        platform_tags: &[String],
        has_winrt_package: bool,
        include_com_package: bool,
    ) -> Self {
        Self::with_all_packages(
            input,
            winappsdk,
            platform_tags,
            has_winrt_package,
            include_com_package,
            false,
        )
    }

    pub fn with_all_packages(
        input: &PythonPackageManifestInput<'_>,
        winappsdk: bool,
        platform_tags: &[String],
        has_winrt_package: bool,
        include_com_package: bool,
        include_win32_package: bool,
    ) -> Self {
        let mut entry_points = Vec::new();
        if has_winrt_package {
            if winappsdk {
                entry_points.push((
                    "dynwinrt.winappsdk".to_string(),
                    "configuration".to_string(),
                    format!("{}._winappsdk:get_config", input.import_name),
                ));
            }
            entry_points.push((
                "pyinstaller40".to_string(),
                "hook-dirs".to_string(),
                format!("{}._pyinstaller:get_hook_dirs", input.import_name),
            ));
        }
        entry_points.sort();
        Self {
            distribution_name: input.distribution_name.to_string(),
            import_name: input.import_name.to_string(),
            package_version: input.package_version.to_string(),
            requires_python: PYTHON_REQUIRES_PYTHON,
            runtime_dependency: python_runtime_dependency_spec(input.runtime_version),
            platform_tags: platform_tags.to_vec(),
            entry_points,
            has_winrt_package,
            include_com_package,
            include_win32_package,
        }
    }

    pub fn top_level_packages(&self) -> Result<Vec<String>, String> {
        if !self.has_winrt_package && !self.include_com_package && !self.include_win32_package {
            return Err(
                "Cannot determine Python top-level packages: neither WinRT, Classic COM, nor Flat Win32 package is present"
                    .into(),
            );
        }
        Ok(vec![self.import_name.clone()])
    }

    pub fn render_entry_points_txt(&self) -> String {
        let mut by_group: std::collections::BTreeMap<&str, Vec<(&str, &str)>> =
            std::collections::BTreeMap::new();
        for (group, key, value) in &self.entry_points {
            by_group
                .entry(group.as_str())
                .or_default()
                .push((key.as_str(), value.as_str()));
        }
        let mut lines = Vec::new();
        for (group, entries) in by_group {
            lines.push(format!("[{group}]"));
            for (key, value) in entries {
                lines.push(format!("{key} = {value}"));
            }
            lines.push(String::new());
        }
        lines.join("\n")
    }

    pub fn render_pyproject(&self) -> String {
        let mut by_group: std::collections::BTreeMap<&str, Vec<(&str, &str)>> =
            std::collections::BTreeMap::new();
        for (group, key, value) in &self.entry_points {
            by_group
                .entry(group.as_str())
                .or_default()
                .push((key.as_str(), value.as_str()));
        }
        let mut entry_points = String::new();
        for (group, entries) in by_group {
            let section = if group.contains('.') {
                format!("[project.entry-points.\"{group}\"]")
            } else {
                format!("[project.entry-points.{group}]")
            };
            entry_points.push_str(&section);
            entry_points.push('\n');
            for (key, value) in entries {
                entry_points.push_str(&format!("{key} = \"{value}\"\n"));
            }
            entry_points.push('\n');
        }
        let mut tool_lines = format!("import-name = \"{}\"\n", self.import_name);
        if self.has_winrt_package {
            tool_lines.push_str("package-dir = \"src\"\n");
        }
        if self.include_com_package {
            tool_lines.push_str("com-package-dir = \"com\"\n");
        }
        if self.include_win32_package {
            tool_lines.push_str("win32-package-dir = \"win32\"\n");
        }
        if !self.platform_tags.is_empty() {
            let quoted = self
                .platform_tags
                .iter()
                .map(|tag| format!("\"{tag}\""))
                .collect::<Vec<_>>()
                .join(", ");
            tool_lines.push_str(&format!("platform-tags = [{quoted}]\n"));
        }
        format!(
            "[build-system]\n\
             requires = []\n\
             build-backend = \"_dynwinrt_build\"\n\
             backend-path = [\".\"]\n\
             \n\
             [project]\n\
             name = \"{distribution_name}\"\n\
             version = \"{package_version}\"\n\
             requires-python = \"{requires_python}\"\n\
             dependencies = [\"{runtime_dep}\"]\n\
             \n\
             {entry_points}\
             [tool.dynwinrt]\n\
             {tool_lines}",
            distribution_name = self.distribution_name,
            package_version = self.package_version,
            requires_python = self.requires_python,
            runtime_dep = self.runtime_dependency,
        )
    }
}

/// Compute a PEP 440 compatible runtime version range (`dynwinrt>={floor},<{next_breaking}`).
///
/// Normalizes Cargo SemVer / PEP 440 inputs to their canonical public PEP 440
/// version (stripping any `+local` segment forbidden by ordered `>=` specifiers).
/// Pre-1.0 versions (`0.x.y`) treat minor bumps as breaking (`<0.{x+1}.0`);
/// 1.0+ versions treat major bumps as breaking (`<{major+1}.0.0`).
pub fn python_runtime_dependency_spec(runtime_version: &str) -> String {
    let normalized = normalize_pep440_version(runtime_version);
    let public_floor = normalized
        .as_deref()
        .map(|v| v.split_once('+').map_or(v, |(public, _)| public))
        .unwrap_or(runtime_version);
    let core = public_floor
        .split(['-', '+', 'a', 'b', 'r', 'p', 'd'])
        .next()
        .unwrap_or(public_floor);
    let mut parts = core.split('.');
    let major = parts.next().and_then(|part| part.parse::<u64>().ok());
    let minor = parts.next().and_then(|part| part.parse::<u64>().ok());
    match (major, minor) {
        (Some(0), Some(minor)) => format!("dynwinrt>={public_floor},<0.{}.0", minor + 1),
        (Some(major), Some(_)) => format!("dynwinrt>={public_floor},<{}.0.0", major + 1),
        _ => format!("dynwinrt=={public_floor}"),
    }
}

/// Normalize a PEP 440 / Cargo SemVer version string into its canonical PEP 440
/// wheel version tag, matching `packaging.version.Version` used by
/// `eng/release/python/prepare_python_release.py`. Fails closed if the input is
/// not a valid PEP 440 version.
pub fn normalize_pep440_version(version: &str) -> Result<String, String> {
    static PEP440_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)^v?(?:(?P<epoch>[0-9]+)!)?(?P<release>[0-9]+(?:\.[0-9]+)*)(?:[-_.]?(?P<pre_l>alpha|a|beta|b|preview|pre|c|rc)[-_.]?(?P<pre_n>[0-9]+)?)?(?:(?:-(?P<post_n1>[0-9]+))|(?:[-_.]?(?P<post_l>post|rev|r)[-_.]?(?P<post_n2>[0-9]+)?))?(?:[-_.]?(?P<dev_l>dev)[-_.]?(?P<dev_n>[0-9]+)?)?(?:\+(?P<local>[a-z0-9]+(?:[-_.][a-z0-9]+)*))?$",
        )
        .expect("valid PEP 440 regex")
    });

    fn trim_numeric(s: &str) -> String {
        let trimmed = s.trim_start_matches('0');
        if trimmed.is_empty() {
            "0".to_string()
        } else {
            trimmed.to_string()
        }
    }

    let trimmed = version.trim();
    let Some(caps) = PEP440_RE.captures(trimmed) else {
        return Err(format!(
            "Invalid PEP 440 version for wheel emission: {version:?}"
        ));
    };
    let mut out = String::new();
    if let Some(epoch) = caps.name("epoch") {
        let e = trim_numeric(epoch.as_str());
        if e != "0" {
            out.push_str(&e);
            out.push('!');
        }
    }
    let release = caps["release"]
        .split('.')
        .map(trim_numeric)
        .collect::<Vec<_>>()
        .join(".");
    out.push_str(&release);

    if let Some(pre_l) = caps.name("pre_l") {
        let tag = match pre_l.as_str().to_ascii_lowercase().as_str() {
            "alpha" | "a" => "a",
            "beta" | "b" => "b",
            "preview" | "pre" | "c" | "rc" => "rc",
            _ => unreachable!(),
        };
        let num = caps
            .name("pre_n")
            .map_or_else(|| "0".to_string(), |m| trim_numeric(m.as_str()));
        out.push_str(tag);
        out.push_str(&num);
    }

    if let Some(post_n1) = caps.name("post_n1") {
        out.push_str(".post");
        out.push_str(&trim_numeric(post_n1.as_str()));
    } else if caps.name("post_l").is_some() {
        let num = caps
            .name("post_n2")
            .map_or_else(|| "0".to_string(), |m| trim_numeric(m.as_str()));
        out.push_str(".post");
        out.push_str(&num);
    }

    if caps.name("dev_l").is_some() {
        let num = caps
            .name("dev_n")
            .map_or_else(|| "0".to_string(), |m| trim_numeric(m.as_str()));
        out.push_str(".dev");
        out.push_str(&num);
    }

    if let Some(local) = caps.name("local") {
        out.push('+');
        let normalized_local = local
            .as_str()
            .split(['-', '_', '.'])
            .map(|seg| {
                if seg.bytes().all(|b| b.is_ascii_digit()) {
                    trim_numeric(seg)
                } else {
                    seg.to_ascii_lowercase()
                }
            })
            .collect::<Vec<_>>()
            .join(".");
        out.push_str(&normalized_local);
    }

    if out.contains('-') {
        return Err(format!(
            "Invalid PEP 440 wheel version segment: {version:?}"
        ));
    }
    Ok(out)
}

/// Preserve the existing WinRT-only renderer API and byte-for-byte output.
pub fn render_package_json(input: &PackageManifestInput<'_>) -> String {
    render_bindings_package_json(&BindingsPackageManifestInput {
        has_winrt_root: true,
        has_winrt_runtime: true,
        has_com_output: false,
        winrt_subpath_names: input.subpath_names,
    })
}

pub fn render_bindings_package_json(input: &BindingsPackageManifestInput<'_>) -> String {
    render_bindings_package_json_with_win32(input, &BTreeSet::new())
}

pub fn render_bindings_package_json_with_win32(
    input: &BindingsPackageManifestInput<'_>,
    win32_namespaces: &BTreeSet<String>,
) -> String {
    if input.has_winrt_root {
        render_winrt_package(input, win32_namespaces)
    } else {
        render_native_package(input.has_com_output, win32_namespaces)
    }
}

/// Render a pure native ESM WinRT `package.json` (`"type": "module"`,
/// `"sideEffects": false`, clean conditional `exports` with `"types"` first).
pub fn render_winrt_esm_package_json(
    winrt_subpath_names: &BTreeSet<String>,
    has_winrt_runtime: bool,
) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    out.push_str("  \"name\": \"@winapp/bindings\",\n");
    out.push_str("  \"type\": \"module\",\n");
    out.push_str("  \"sideEffects\": false,\n");
    out.push_str("  \"main\": \"./index.js\",\n");
    out.push_str("  \"types\": \"./index.d.ts\",\n");
    out.push_str("  \"exports\": {\n");

    out.push_str("    \".\": {\n");
    out.push_str("      \"types\": \"./index.d.ts\",\n");
    out.push_str("      \"import\": \"./index.js\",\n");
    out.push_str("      \"default\": \"./index.js\"\n");
    out.push_str("    }");

    if has_winrt_runtime {
        out.push_str(",\n");
        out.push_str("    \"./runtime\": {\n");
        out.push_str("      \"types\": \"./_runtime.d.ts\",\n");
        out.push_str("      \"import\": \"./_runtime.js\",\n");
        out.push_str("      \"default\": \"./_runtime.js\"\n");
        out.push_str("    }");
    }

    for name in winrt_subpath_names {
        out.push_str(",\n");
        out.push_str(&format!("    \"./{}\": {{\n", name));
        out.push_str(&format!("      \"types\": \"./{}.d.ts\",\n", name));
        out.push_str(&format!("      \"import\": \"./{}.js\",\n", name));
        out.push_str(&format!("      \"default\": \"./{}.js\"\n", name));
        out.push_str("    }");
    }

    out.push_str("\n  }\n");
    out.push_str("}\n");
    out
}

pub fn render_python_pyproject(input: &PythonPackageManifestInput<'_>) -> String {
    render_python_pyproject_with_platforms(input, false, &[])
}

pub fn render_python_pyproject_with_winappsdk(
    input: &PythonPackageManifestInput<'_>,
    winappsdk: bool,
) -> String {
    render_python_pyproject_with_platforms(input, winappsdk, &[])
}

pub fn render_python_pyproject_with_platforms(
    input: &PythonPackageManifestInput<'_>,
    winappsdk: bool,
    platform_tags: &[String],
) -> String {
    PythonDistributionMetadata::new(input, winappsdk, platform_tags).render_pyproject()
}

pub const PYTHON_COM_ROOT_INIT_PY: &str = concat!(
    "# Generated by dynwinrt-codegen — do not edit\n",
    "from __future__ import annotations\n",
    "\n",
    "from importlib import import_module as _import_module\n",
    "from typing import TYPE_CHECKING, Any as _Any\n",
    "\n",
    "if TYPE_CHECKING:\n",
    "    from . import com as com\n",
    "\n",
    "__all__ = [\"com\"]\n",
    "\n",
    "\n",
    "def __getattr__(name: str) -> _Any:\n",
    "    if name == \"com\":\n",
    "        sub = _import_module(\".com\", __name__)\n",
    "        globals()[name] = sub\n",
    "        return sub\n",
    "    raise AttributeError(f\"module {__name__!r} has no attribute {name!r}\")\n",
    "\n",
    "\n",
    "def __dir__() -> list[str]:\n",
    "    return sorted(set(globals()) | set(__all__))\n",
);

pub const PYTHON_COM_ROOT_INIT_PYI: &str = concat!(
    "# Generated by dynwinrt-codegen — do not edit\n",
    "from __future__ import annotations\n",
    "\n",
    "from . import com as com\n",
    "\n",
    "__all__ = [\"com\"]\n",
);

pub fn render_python_native_root_init_py(include_com: bool, include_win32: bool) -> String {
    if include_com && !include_win32 {
        return PYTHON_COM_ROOT_INIT_PY.to_string();
    }
    let mut subpackages = Vec::new();
    if include_com {
        subpackages.push("com");
    }
    if include_win32 {
        subpackages.push("win32");
    }
    let type_checking_imports = subpackages
        .iter()
        .map(|s| format!("    from . import {s} as {s}"))
        .collect::<Vec<_>>()
        .join("\n");
    let all_items = subpackages
        .iter()
        .map(|s| format!("\"{s}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let cond = if subpackages.len() == 1 {
        format!("name == {:?}", subpackages[0])
    } else {
        format!("name in ({all_items})")
    };
    format!(
        "# Generated by dynwinrt-codegen — do not edit\n\
         from __future__ import annotations\n\n\
         from importlib import import_module as _import_module\n\
         from typing import TYPE_CHECKING, Any as _Any\n\n\
         if TYPE_CHECKING:\n\
         {type_checking_imports}\n\n\
         __all__ = [{all_items}]\n\n\n\
         def __getattr__(name: str) -> _Any:\n\
         \x20   if {cond}:\n\
         \x20       sub = _import_module(f\".{{name}}\", __name__)\n\
         \x20       globals()[name] = sub\n\
         \x20       return sub\n\
         \x20   raise AttributeError(f\"module {{__name__!r}} has no attribute {{name!r}}\")\n\n\n\
         def __dir__() -> list[str]:\n\
         \x20   return sorted(set(globals()) | set(__all__))\n"
    )
}

pub fn render_python_native_root_init_pyi(include_com: bool, include_win32: bool) -> String {
    if include_com && !include_win32 {
        return PYTHON_COM_ROOT_INIT_PYI.to_string();
    }
    let mut subpackages = Vec::new();
    if include_com {
        subpackages.push("com");
    }
    if include_win32 {
        subpackages.push("win32");
    }
    let imports = subpackages
        .iter()
        .map(|s| format!("from . import {s} as {s}"))
        .collect::<Vec<_>>()
        .join("\n");
    let all_items = subpackages
        .iter()
        .map(|s| format!("\"{s}\""))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "# Generated by dynwinrt-codegen — do not edit\n\
         from __future__ import annotations\n\n\
         {imports}\n\n\
         __all__ = [{all_items}]\n"
    )
}

pub fn render_python_build_backend() -> String {
    r##"# Generated by dynwinrt-codegen — do not edit
"""Zero-dependency stdlib PEP 517 / PEP 660 build backend for dynwinrt Python bindings."""

from __future__ import annotations

import base64
import csv
import gzip
import hashlib
import io
import os
from pathlib import Path
import re
import stat
import tarfile
import tomllib
from typing import Any, TypedDict
import zipfile


_FIXED_TIME = (2020, 1, 1, 0, 0, 0)
_PEP440_RE = re.compile(
    r"^v?"
    r"(?:(?P<epoch>[0-9]+)!)?"
    r"(?P<release>[0-9]+(?:\.[0-9]+)*)"
    r"(?:[-_.]?(?P<pre_l>alpha|a|beta|b|preview|pre|c|rc)[-_.]?(?P<pre_n>[0-9]+)?)?"
    r"(?:(?:-(?P<post_n1>[0-9]+))|(?:[-_.]?(?P<post_l>post|rev|r)[-_.]?(?P<post_n2>[0-9]+)?))?"
    r"(?:[-_.]?(?P<dev_l>dev)[-_.]?(?P<dev_n>[0-9]+)?)?"
    r"(?:\+(?P<local>[a-z0-9]+(?:[-_.][a-z0-9]+)*))?$",
    re.IGNORECASE,
)
_PRE_MAP = {
    "alpha": "a",
    "a": "a",
    "beta": "b",
    "b": "b",
    "preview": "rc",
    "pre": "rc",
    "c": "rc",
    "rc": "rc",
}
_FILE_ATTRIBUTE_REPARSE_POINT = getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0x0400)
_COM_ROOT_INIT_PY = (
    "# Generated by dynwinrt-codegen — do not edit\n"
    "from __future__ import annotations\n"
    "\n"
    "from importlib import import_module as _import_module\n"
    "from typing import TYPE_CHECKING, Any as _Any\n"
    "\n"
    "if TYPE_CHECKING:\n"
    "    from . import com as com\n"
    "\n"
    "__all__ = [\"com\"]\n"
    "\n"
    "\n"
    "def __getattr__(name: str) -> _Any:\n"
    "    if name == \"com\":\n"
    "        sub = _import_module(\".com\", __name__)\n"
    "        globals()[name] = sub\n"
    "        return sub\n"
    "    raise AttributeError(f\"module {__name__!r} has no attribute {name!r}\")\n"
    "\n"
    "\n"
    "def __dir__() -> list[str]:\n"
    "    return sorted(set(globals()) | set(__all__))\n"
)
_COM_ROOT_INIT_PYI = (
    "# Generated by dynwinrt-codegen — do not edit\n"
    "from __future__ import annotations\n"
    "\n"
    "from . import com as com\n"
    "\n"
    "__all__ = [\"com\"]\n"
)


def _render_native_root_init_py(include_com: bool, include_win32: bool) -> str:
    subs: list[str] = []
    if include_com:
        subs.append("com")
    if include_win32:
        subs.append("win32")
    if subs == ["com"]:
        return _COM_ROOT_INIT_PY
    tc = "\n".join(f"    from . import {s} as {s}" for s in subs)
    all_items = ", ".join(f'"{s}"' for s in subs)
    cond = f'name == "{subs[0]}"' if len(subs) == 1 else f"name in ({all_items})"
    return (
        "# Generated by dynwinrt-codegen — do not edit\n"
        "from __future__ import annotations\n\n"
        "from importlib import import_module as _import_module\n"
        "from typing import TYPE_CHECKING, Any as _Any\n\n"
        "if TYPE_CHECKING:\n"
        f"{tc}\n\n"
        f"__all__ = [{all_items}]\n\n\n"
        "def __getattr__(name: str) -> _Any:\n"
        f"    if {cond}:\n"
        "        sub = _import_module(f\".{name}\", __name__)\n"
        "        globals()[name] = sub\n"
        "        return sub\n"
        "    raise AttributeError(f\"module {__name__!r} has no attribute {name!r}\")\n\n\n"
        "def __dir__() -> list[str]:\n"
        "    return sorted(set(globals()) | set(__all__))\n"
    )


def _render_native_root_init_pyi(include_com: bool, include_win32: bool) -> str:
    subs: list[str] = []
    if include_com:
        subs.append("com")
    if include_win32:
        subs.append("win32")
    if subs == ["com"]:
        return _COM_ROOT_INIT_PYI
    imports = "\n".join(f"from . import {s} as {s}" for s in subs)
    all_items = ", ".join(f'"{s}"' for s in subs)
    return (
        "# Generated by dynwinrt-codegen — do not edit\n"
        "from __future__ import annotations\n\n"
        f"{imports}\n\n"
        f"__all__ = [{all_items}]\n"
    )


class _Config(TypedDict):
    root: Path
    name: str
    dist: str
    version: str
    requires_python: str
    dependencies: list[str]
    entry_points: dict[str, dict[str, str]]
    import_name: str
    package_dir: str | None
    com_package_dir: str | None
    win32_package_dir: str | None
    platform_tags: list[str]


def _fs_path(path: Path | str, *, always_extended: bool = False) -> str:
    text = os.fspath(path)
    if os.name == "nt" and text.startswith("\\\\?\\"):
        return text
    text = os.path.abspath(text)
    if os.name == "nt" and (always_extended or len(text) >= 240):
        if text.startswith("\\\\"):
            return "\\\\?\\UNC\\" + text[2:]
        return "\\\\?\\" + text
    return text


def _lstat_no_link(path: Path | str, role: str) -> os.stat_result:
    st = os.lstat(_fs_path(path))
    is_link = stat.S_ISLNK(st.st_mode)
    if os.name == "nt":
        attrs = getattr(st, "st_file_attributes", 0)
        is_link = is_link or bool(attrs & _FILE_ATTRIBUTE_REPARSE_POINT)
    if is_link:
        raise ValueError(f"Refusing to package linked {role}: {path}")
    return st


def _normalize_dist(name: str) -> str:
    return re.sub(r"[-_.]+", "_", name).lower()


def _normalize_version(version: str) -> str:
    match = _PEP440_RE.match(version.strip())
    if not match:
        raise ValueError(f"Invalid PEP 440 version for wheel emission: {version!r}")
    parts: list[str] = []
    epoch = match.group("epoch")
    if epoch is not None and int(epoch) != 0:
        parts.append(f"{int(epoch)}!")
    parts.append(".".join(str(int(seg)) for seg in match.group("release").split(".")))
    pre_l = match.group("pre_l")
    if pre_l is not None:
        pre_n = match.group("pre_n")
        parts.append(f"{_PRE_MAP[pre_l.lower()]}{int(pre_n) if pre_n is not None else 0}")
    post_n1 = match.group("post_n1")
    post_l = match.group("post_l")
    if post_n1 is not None:
        parts.append(f".post{int(post_n1)}")
    elif post_l is not None:
        post_n2 = match.group("post_n2")
        parts.append(f".post{int(post_n2) if post_n2 is not None else 0}")
    if match.group("dev_l") is not None:
        dev_n = match.group("dev_n")
        parts.append(f".dev{int(dev_n) if dev_n is not None else 0}")
    local = match.group("local")
    if local is not None:
        local_segs = [
            str(int(seg)) if seg.isdigit() else seg.lower()
            for seg in re.split(r"[-_.]", local)
        ]
        parts.append("+" + ".".join(local_segs))
    result = "".join(parts)
    if "-" in result:
        raise ValueError(f"Invalid PEP 440 wheel version segment: {version!r}")
    return result


def _load_config() -> _Config:
    root = Path.cwd().resolve()
    manifest_path = root / "pyproject.toml"
    manifest_st = _lstat_no_link(manifest_path, "manifest")
    if not stat.S_ISREG(manifest_st.st_mode):
        raise ValueError(f"Refusing to read non-regular manifest: {manifest_path}")
    with open(_fs_path(manifest_path), "rb") as stream:
        data: dict[str, Any] = tomllib.load(stream)
    project: dict[str, Any] = data["project"]
    tool: dict[str, Any] = data.get("tool", {}).get("dynwinrt", {})
    name = str(project["name"])
    version = _normalize_version(str(project["version"]))
    import_name = str(tool.get("import-name") or _normalize_dist(name))
    if not import_name.isidentifier():
        raise ValueError(f"Invalid import-name: {import_name!r}")
    raw_com_dir = tool.get("com-package-dir")
    com_package_dir: str | None = None
    if raw_com_dir is not None:
        com_package_dir = str(raw_com_dir)
        if com_package_dir != "com":
            raise ValueError(f"Invalid com-package-dir: {com_package_dir!r}")
    raw_win32_dir = tool.get("win32-package-dir")
    win32_package_dir: str | None = None
    if raw_win32_dir is not None:
        win32_package_dir = str(raw_win32_dir)
        if win32_package_dir != "win32":
            raise ValueError(f"Invalid win32-package-dir: {win32_package_dir!r}")
    package_dir: str | None
    if com_package_dir is None and win32_package_dir is None:
        package_dir = str(tool.get("package-dir", "src"))
    elif "package-dir" in tool:
        package_dir = str(tool["package-dir"])
    else:
        package_dir = None
    raw_entry_points = project.get("entry-points", {})
    entry_points: dict[str, dict[str, str]] = {
        str(group): {str(k): str(v) for k, v in dict(mapping).items()}
        for group, mapping in dict(raw_entry_points).items()
    }
    platform_tags = [str(tag) for tag in tool.get("platform-tags", ())]
    return {
        "root": root,
        "name": name,
        "dist": _normalize_dist(name),
        "version": version,
        "requires_python": str(project.get("requires-python", ">=3.11,<3.16")),
        "dependencies": [str(dep) for dep in project.get("dependencies", ())],
        "entry_points": entry_points,
        "import_name": import_name,
        "package_dir": package_dir,
        "com_package_dir": com_package_dir,
        "win32_package_dir": win32_package_dir,
        "platform_tags": platform_tags,
    }


def _wheel_tags(cfg: _Config) -> tuple[bool, list[str], str]:
    platforms = cfg["platform_tags"]
    if platforms:
        return False, [f"py3-none-{p}" for p in platforms], f"py3-none-{'.'.join(platforms)}"
    return True, ["py3-none-any"], "py3-none-any"


def _dist_info_files(cfg: _Config) -> dict[str, bytes]:
    lines = [
        "Metadata-Version: 2.1",
        f"Name: {cfg['name']}",
        f"Version: {cfg['version']}",
        f"Requires-Python: {cfg['requires_python']}",
    ]
    for dep in cfg["dependencies"]:
        lines.append(f"Requires-Dist: {dep}")
    metadata = ("\n".join(lines) + "\n").encode("utf-8")

    pure, tags, _ = _wheel_tags(cfg)
    wheel_lines = [
        "Wheel-Version: 1.0",
        "Generator: dynwinrt-codegen",
        f"Root-Is-Purelib: {'true' if pure else 'false'}",
    ]
    for tag in tags:
        wheel_lines.append(f"Tag: {tag}")
    wheel = ("\n".join(wheel_lines) + "\n").encode("utf-8")

    files = {
        "METADATA": metadata,
        "WHEEL": wheel,
        "top_level.txt": f"{cfg['import_name']}\n".encode("utf-8"),
    }
    entry_points = cfg["entry_points"]
    if entry_points:
        ep_lines: list[str] = []
        for group in sorted(entry_points):
            ep_lines.append(f"[{group}]")
            for key, value in sorted(entry_points[group].items()):
                ep_lines.append(f"{key} = {value}")
            ep_lines.append("")
        files["entry_points.txt"] = ("\n".join(ep_lines)).encode("utf-8")
    return files


def _validate_package_dir(cfg: _Config) -> tuple[Path, Path]:
    package_dir = cfg["package_dir"]
    if package_dir is None:
        raise ValueError("WinRT package-dir is not configured")
    pkg_parent = cfg["root"] / package_dir
    parent_st = _lstat_no_link(pkg_parent, "package directory")
    if not stat.S_ISDIR(parent_st.st_mode):
        raise NotADirectoryError(f"Package directory is not a directory: {pkg_parent}")
    pkg_dir = pkg_parent / cfg["import_name"]
    pkg_st = _lstat_no_link(pkg_dir, "package directory")
    if not stat.S_ISDIR(pkg_st.st_mode):
        raise NotADirectoryError(f"Package source directory is not a directory: {pkg_dir}")
    init_py = pkg_dir / "__init__.py"
    init_st = _lstat_no_link(init_py, "package entrypoint")
    if not stat.S_ISREG(init_st.st_mode):
        raise ValueError(f"Package entrypoint is not a regular file: {init_py}")
    return pkg_parent, pkg_dir


def _validate_com_dir(cfg: _Config) -> Path:
    com_package_dir = cfg["com_package_dir"]
    if com_package_dir is None:
        raise ValueError("COM com-package-dir is not configured")
    com_dir = cfg["root"] / com_package_dir
    com_st = _lstat_no_link(com_dir, "COM package directory")
    if not stat.S_ISDIR(com_st.st_mode):
        raise NotADirectoryError(f"COM package directory is not a directory: {com_dir}")
    init_py = com_dir / "__init__.py"
    init_st = _lstat_no_link(init_py, "COM package entrypoint")
    if not stat.S_ISREG(init_st.st_mode):
        raise ValueError(f"COM package entrypoint is not a regular file: {init_py}")
    manifest_path = com_dir / ".dynwinrt-com-py-manifest.json"
    if os.path.lexists(_fs_path(manifest_path)):
        manifest_st = _lstat_no_link(manifest_path, "COM manifest")
        if not stat.S_ISREG(manifest_st.st_mode):
            raise ValueError(f"COM manifest is not a regular file: {manifest_path}")
    return com_dir


def _validate_win32_dir(cfg: _Config) -> Path:
    win32_package_dir = cfg["win32_package_dir"]
    if win32_package_dir is None:
        raise ValueError("Win32 win32-package-dir is not configured")
    win32_dir = cfg["root"] / win32_package_dir
    win32_st = _lstat_no_link(win32_dir, "Win32 package directory")
    if not stat.S_ISDIR(win32_st.st_mode):
        raise NotADirectoryError(f"Win32 package directory is not a directory: {win32_dir}")
    init_py = win32_dir / "__init__.py"
    init_st = _lstat_no_link(init_py, "Win32 package entrypoint")
    if not stat.S_ISREG(init_st.st_mode):
        raise ValueError(f"Win32 package entrypoint is not a regular file: {init_py}")
    manifest_path = win32_dir / ".dynwinrt-win32-py-manifest.json"
    if os.path.lexists(_fs_path(manifest_path)):
        manifest_st = _lstat_no_link(manifest_path, "Win32 manifest")
        if not stat.S_ISREG(manifest_st.st_mode):
            raise ValueError(f"Win32 manifest is not a regular file: {manifest_path}")
    return win32_dir


def _check_mixed_com_collision(pkg_dir: Path, import_name: str) -> None:
    for entry in os.listdir(_fs_path(pkg_dir, always_extended=True)):
        if entry.lower() in ("com", "com.py", "com.pyi"):
            raise ValueError(
                f"Cannot package mixed WinRT + Classic COM bindings: '{pkg_dir}' already contains "
                f"'{entry}', colliding with '{import_name}.com'"
            )


def _check_mixed_win32_collision(pkg_dir: Path, import_name: str) -> None:
    for entry in os.listdir(_fs_path(pkg_dir, always_extended=True)):
        if entry.lower() in ("win32", "win32.py", "win32.pyi"):
            raise ValueError(
                f"Cannot package mixed WinRT + Flat Win32 bindings: '{pkg_dir}' already contains "
                f"'{entry}', colliding with '{import_name}.win32'"
            )


def _walk_package_tree(
    pkg_dir: Path,
    top_prefix: str,
    *,
    exclude_root_files: frozenset[str] = frozenset(),
    exclude_root_dirs: frozenset[str] = frozenset(),
) -> list[tuple[str, str]]:
    pkg_fs = _fs_path(pkg_dir, always_extended=True)

    def _raise_walk_error(err: OSError) -> None:
        raise err

    entries: list[tuple[str, str]] = []
    for dirpath, dirnames, filenames in os.walk(
        pkg_fs, followlinks=False, onerror=_raise_walk_error
    ):
        rel_dir = os.path.relpath(dirpath, pkg_fs)
        at_root = rel_dir == "."
        kept_dirs: list[str] = []
        for dirname in sorted(dirnames):
            if dirname == "__pycache__":
                continue
            child_dir = _fs_path(os.path.join(dirpath, dirname))
            _lstat_no_link(child_dir, "directory")
            if at_root and dirname in exclude_root_dirs:
                continue
            kept_dirs.append(dirname)
        dirnames[:] = kept_dirs
        for filename in sorted(filenames):
            if filename.endswith((".pyc", ".pyo")):
                continue
            full = _fs_path(os.path.join(dirpath, filename))
            file_st = _lstat_no_link(full, "file")
            if at_root and filename in exclude_root_files:
                continue
            if not stat.S_ISREG(file_st.st_mode):
                raise ValueError(f"Refusing to package non-regular entry: {full}")
            rel = filename if at_root else f"{rel_dir}/{filename}"
            arc = f"{top_prefix}/{rel.replace(os.sep, '/')}"
            entries.append((arc, full))
    return entries


def _iter_package_files(cfg: _Config) -> list[tuple[str, str]]:
    entries: list[tuple[str, str]] = []
    import_name = cfg["import_name"]
    if cfg["package_dir"] is not None:
        _, pkg_dir = _validate_package_dir(cfg)
        if cfg["com_package_dir"] is not None:
            _check_mixed_com_collision(pkg_dir, import_name)
        if cfg["win32_package_dir"] is not None:
            _check_mixed_win32_collision(pkg_dir, import_name)
        entries.extend(_walk_package_tree(pkg_dir, import_name))
    if cfg["com_package_dir"] is not None:
        com_dir = _validate_com_dir(cfg)
        entries.extend(
            _walk_package_tree(
                com_dir,
                f"{import_name}/com",
                exclude_root_files=frozenset({".dynwinrt-com-py-manifest.json"}),
            )
        )
    if cfg["win32_package_dir"] is not None:
        win32_dir = _validate_win32_dir(cfg)
        entries.extend(
            _walk_package_tree(
                win32_dir,
                f"{import_name}/win32",
                exclude_root_files=frozenset({".dynwinrt-win32-py-manifest.json"}),
            )
        )
    if not entries:
        raise ValueError("No package files found to emit")
    seen: set[str] = set()
    for arc, _ in entries:
        key = arc.lower()
        if key in seen:
            raise ValueError(f"Duplicate wheel archive path: {arc}")
        seen.add(key)
    entries.sort(key=lambda item: item[0])
    return entries


def _wheel_payload(cfg: _Config) -> list[tuple[str, bytes]]:
    import_name = cfg["import_name"]
    payload: list[tuple[str, bytes]] = []
    seen_names: set[str] = set()
    for arcname, full in _iter_package_files(cfg):
        with open(full, "rb") as stream:
            payload.append((arcname, stream.read()))
        seen_names.add(arcname)
    include_com = cfg["com_package_dir"] is not None
    include_win32 = cfg["win32_package_dir"] is not None
    if cfg["package_dir"] is None and (include_com or include_win32):
        payload.append(
            (
                f"{import_name}/__init__.py",
                _render_native_root_init_py(include_com, include_win32).encode("utf-8"),
            )
        )
        has_pyi = (
            (include_com and f"{import_name}/com/__init__.pyi" in seen_names)
            or (include_win32 and f"{import_name}/win32/__init__.pyi" in seen_names)
        )
        if has_pyi:
            payload.append(
                (
                    f"{import_name}/__init__.pyi",
                    _render_native_root_init_pyi(include_com, include_win32).encode("utf-8"),
                )
            )
        has_py_typed = (
            (include_com and f"{import_name}/com/py.typed" in seen_names)
            or (include_win32 and f"{import_name}/win32/py.typed" in seen_names)
        )
        if has_py_typed:
            payload.append((f"{import_name}/py.typed", b""))
    payload.sort(key=lambda item: item[0])
    return payload


def _editable_finder_source(
    import_name: str,
    com_dir: Path | None,
    win32_dir: Path | None,
    has_winrt: bool,
) -> bytes:
    subpackages: dict[str, str] = {}
    if com_dir is not None:
        subpackages[f"{import_name}.com"] = str(com_dir.resolve())
    if win32_dir is not None:
        subpackages[f"{import_name}.win32"] = str(win32_dir.resolve())
    root_init_source = _render_native_root_init_py(com_dir is not None, win32_dir is not None)
    source = (
        "# Generated by dynwinrt-codegen — do not edit\n"
        "from __future__ import annotations\n"
        "\n"
        "from collections.abc import Sequence\n"
        "from importlib.abc import Loader, MetaPathFinder\n"
        "from importlib.machinery import ModuleSpec\n"
        "from importlib.util import spec_from_file_location\n"
        "import os\n"
        "import sys\n"
        "from types import ModuleType\n"
        "\n"
        f"_IMPORT_NAME = {import_name!r}\n"
        f"_SUBPACKAGES = {subpackages!r}\n"
        f"_HAS_WINRT = {has_winrt!r}\n"
        f"_ROOT_INIT_SOURCE = {root_init_source!r}\n"
        "\n"
        "\n"
        "class _NativeRootLoader(Loader):\n"
        "    def create_module(self, spec: ModuleSpec) -> ModuleType | None:\n"
        "        return None\n"
        "\n"
        "    def exec_module(self, module: ModuleType) -> None:\n"
        "        exec(_ROOT_INIT_SOURCE, module.__dict__)\n"
        "\n"
        "\n"
        "class _EditableFinder(MetaPathFinder):\n"
        "    def find_spec(\n"
        "        self,\n"
        "        fullname: str,\n"
        "        path: Sequence[str] | None = None,\n"
        "        target: ModuleType | None = None,\n"
        "    ) -> ModuleSpec | None:\n"
        "        if not _HAS_WINRT and fullname == _IMPORT_NAME:\n"
        "            spec = ModuleSpec(_IMPORT_NAME, _NativeRootLoader(), is_package=True)\n"
        "            spec.submodule_search_locations = []\n"
        "            return spec\n"
        "        sub_dir = _SUBPACKAGES.get(fullname)\n"
        "        if sub_dir is not None:\n"
        "            return spec_from_file_location(\n"
        "                fullname,\n"
        "                os.path.join(sub_dir, \"__init__.py\"),\n"
        "                submodule_search_locations=[sub_dir],\n"
        "            )\n"
        "        return None\n"
        "\n"
        "\n"
        "def install() -> None:\n"
        "    for finder in sys.meta_path:\n"
        "        if isinstance(finder, _EditableFinder):\n"
        "            return\n"
        "    sys.meta_path.append(_EditableFinder())\n"
    )
    return source.encode("utf-8")


def _write_wheel(wheel_path: Path, cfg: _Config, payload: list[tuple[str, bytes]]) -> None:
    dist_info = f"{cfg['dist']}-{cfg['version']}.dist-info"
    records: list[tuple[str, str, str]] = []
    with zipfile.ZipFile(_fs_path(wheel_path), "w", compression=zipfile.ZIP_DEFLATED) as zf:
        def add_bytes(arcname: str, data: bytes) -> None:
            info = zipfile.ZipInfo(arcname, date_time=_FIXED_TIME)
            info.compress_type = zipfile.ZIP_DEFLATED
            info.external_attr = 0o100644 << 16
            zf.writestr(info, data)
            digest = base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b"=").decode("ascii")
            records.append((arcname, f"sha256={digest}", str(len(data))))

        for arcname, data in payload:
            add_bytes(arcname, data)
        for name, data in _dist_info_files(cfg).items():
            add_bytes(f"{dist_info}/{name}", data)
        buf = io.StringIO()
        writer = csv.writer(buf, lineterminator="\n")
        writer.writerows(records)
        writer.writerow((f"{dist_info}/RECORD", "", ""))
        info = zipfile.ZipInfo(f"{dist_info}/RECORD", date_time=_FIXED_TIME)
        info.compress_type = zipfile.ZIP_DEFLATED
        info.external_attr = 0o100644 << 16
        zf.writestr(info, buf.getvalue().encode("utf-8"))


def get_requires_for_build_wheel(config_settings: dict[str, Any] | None = None) -> list[str]:
    return []


def get_requires_for_build_editable(config_settings: dict[str, Any] | None = None) -> list[str]:
    return []


def get_requires_for_build_sdist(config_settings: dict[str, Any] | None = None) -> list[str]:
    return []


def prepare_metadata_for_build_wheel(
    metadata_directory: str, config_settings: dict[str, Any] | None = None
) -> str:
    cfg = _load_config()
    dist_info = f"{cfg['dist']}-{cfg['version']}.dist-info"
    target = Path(metadata_directory) / dist_info
    os.makedirs(_fs_path(target), exist_ok=True)
    for name, data in _dist_info_files(cfg).items():
        with open(_fs_path(target / name), "wb") as stream:
            stream.write(data)
    return dist_info


prepare_metadata_for_build_editable = prepare_metadata_for_build_wheel


def build_wheel(
    wheel_directory: str,
    config_settings: dict[str, Any] | None = None,
    metadata_directory: str | None = None,
) -> str:
    cfg = _load_config()
    _, _, tag = _wheel_tags(cfg)
    filename = f"{cfg['dist']}-{cfg['version']}-{tag}.whl"
    _write_wheel(Path(wheel_directory) / filename, cfg, _wheel_payload(cfg))
    return filename


def build_editable(
    wheel_directory: str,
    config_settings: dict[str, Any] | None = None,
    metadata_directory: str | None = None,
) -> str:
    cfg = _load_config()
    import_name = cfg["import_name"]
    _, _, tag = _wheel_tags(cfg)
    filename = f"{cfg['dist']}-{cfg['version']}-{tag}.whl"
    has_winrt = cfg["package_dir"] is not None
    if cfg["com_package_dir"] is None and cfg["win32_package_dir"] is None:
        pkg_parent, _ = _validate_package_dir(cfg)
        pth = f"{pkg_parent.resolve()}\n".encode("utf-8")
        _write_wheel(Path(wheel_directory) / filename, cfg, [(f"{import_name}.pth", pth)])
        return filename

    com_dir = _validate_com_dir(cfg) if cfg["com_package_dir"] is not None else None
    win32_dir = _validate_win32_dir(cfg) if cfg["win32_package_dir"] is not None else None
    pth_lines: list[str] = []
    if has_winrt:
        pkg_parent, pkg_dir = _validate_package_dir(cfg)
        if com_dir is not None:
            _check_mixed_com_collision(pkg_dir, import_name)
        if win32_dir is not None:
            _check_mixed_win32_collision(pkg_dir, import_name)
        pth_lines.append(str(pkg_parent.resolve()))
    helper_mod = f"_dynwinrt_editable_{import_name}"
    pth_lines.append(f"import {helper_mod}; {helper_mod}.install()")
    payload = [
        (f"{helper_mod}.py", _editable_finder_source(import_name, com_dir, win32_dir, has_winrt)),
        (f"{import_name}.pth", ("\n".join(pth_lines) + "\n").encode("utf-8")),
    ]
    _write_wheel(Path(wheel_directory) / filename, cfg, payload)
    return filename


def build_sdist(
    sdist_directory: str, config_settings: dict[str, Any] | None = None
) -> str:
    cfg = _load_config()
    stem = f"{cfg['dist']}-{cfg['version']}"
    filename = f"{stem}.tar.gz"
    out_path = Path(sdist_directory) / filename
    members: list[tuple[str, bytes]] = [
        ("PKG-INFO", _dist_info_files(cfg)["METADATA"]),
    ]
    for root_file in ("pyproject.toml", "_dynwinrt_build.py"):
        root_path = cfg["root"] / root_file
        root_st = _lstat_no_link(root_path, "file")
        if not stat.S_ISREG(root_st.st_mode):
            raise ValueError(f"Refusing to package non-regular entry: {root_path}")
        with open(_fs_path(root_path), "rb") as stream:
            members.append((root_file, stream.read()))
    if cfg["package_dir"] is not None:
        _, pkg_dir = _validate_package_dir(cfg)
        if cfg["com_package_dir"] is not None:
            _check_mixed_com_collision(pkg_dir, cfg["import_name"])
        if cfg["win32_package_dir"] is not None:
            _check_mixed_win32_collision(pkg_dir, cfg["import_name"])
        for arcname, full in _walk_package_tree(pkg_dir, cfg["import_name"]):
            with open(full, "rb") as stream:
                members.append((f"{cfg['package_dir']}/{arcname}", stream.read()))
    if cfg["com_package_dir"] is not None:
        com_dir = _validate_com_dir(cfg)
        com_prefix = cfg["com_package_dir"]
        for arcname, full in _walk_package_tree(
            com_dir,
            com_prefix,
            exclude_root_files=frozenset({".dynwinrt-com-py-manifest.json"}),
        ):
            with open(full, "rb") as stream:
                members.append((arcname, stream.read()))
        manifest_path = com_dir / ".dynwinrt-com-py-manifest.json"
        if os.path.lexists(_fs_path(manifest_path)):
            with open(_fs_path(manifest_path), "rb") as stream:
                members.append((f"{com_prefix}/.dynwinrt-com-py-manifest.json", stream.read()))
    if cfg["win32_package_dir"] is not None:
        win32_dir = _validate_win32_dir(cfg)
        win32_prefix = cfg["win32_package_dir"]
        for arcname, full in _walk_package_tree(
            win32_dir,
            win32_prefix,
            exclude_root_files=frozenset({".dynwinrt-win32-py-manifest.json"}),
        ):
            with open(full, "rb") as stream:
                members.append((arcname, stream.read()))
        manifest_path = win32_dir / ".dynwinrt-win32-py-manifest.json"
        if os.path.lexists(_fs_path(manifest_path)):
            with open(_fs_path(manifest_path), "rb") as stream:
                members.append((f"{win32_prefix}/.dynwinrt-win32-py-manifest.json", stream.read()))
    members.sort(key=lambda item: item[0])
    with open(_fs_path(out_path), "wb") as raw:
        with gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=0) as gz:
            with tarfile.open(fileobj=gz, mode="w") as tf:
                for rel, data in members:
                    info = tarfile.TarInfo(f"{stem}/{rel}")
                    info.size = len(data)
                    info.mtime = 1577836800
                    info.mode = 0o644
                    tf.addfile(info, io.BytesIO(data))
    return filename
"##
    .to_string()
}

pub fn render_winrt_runtime_js(runtime_import: &str) -> String {
    let spec =
        serde_json::to_string(runtime_import).expect("serializing JS module specifier cannot fail");
    format!(
        "// Generated by dynwinrt-codegen \u{2014} do not edit\n\
         'use strict';\n\
         module.exports = require({spec});\n"
    )
}

pub fn render_winrt_runtime_mjs(runtime_import: &str) -> String {
    let spec =
        serde_json::to_string(runtime_import).expect("serializing JS module specifier cannot fail");
    format!(
        "// Generated by dynwinrt-codegen \u{2014} do not edit\n\
         export * from {spec};\n"
    )
}

pub fn render_winrt_runtime_dts(runtime_import: &str) -> String {
    let spec =
        serde_json::to_string(runtime_import).expect("serializing JS module specifier cannot fail");
    format!(
        "// Generated by dynwinrt-codegen \u{2014} do not edit\n\
         export * from {spec};\n"
    )
}

fn render_winrt_package(
    input: &BindingsPackageManifestInput<'_>,
    win32_namespaces: &BTreeSet<String>,
) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    out.push_str("  \"name\": \"@winapp/bindings\",\n");
    out.push_str("  \"type\": \"commonjs\",\n");
    out.push_str("  \"sideEffects\": false,\n");
    out.push_str("  \"main\": \"./index.js\",\n");
    out.push_str("  \"types\": \"./index.d.ts\",\n");
    out.push_str("  \"exports\": {\n");

    out.push_str("    \".\": {\n");
    out.push_str("      \"types\": \"./index.d.ts\",\n");
    out.push_str("      \"import\": \"./index.mjs\",\n");
    out.push_str("      \"require\": \"./index.js\"\n");
    out.push_str("    },\n");

    out.push_str("    \"./proxy\": {\n");
    out.push_str("      \"types\": \"./index.d.ts\",\n");
    out.push_str("      \"require\": \"./index.proxy.js\"\n");
    out.push_str("    }");

    if input.has_winrt_runtime {
        out.push_str(",\n");
        out.push_str("    \"./runtime\": {\n");
        out.push_str("      \"types\": \"./_runtime.d.ts\",\n");
        out.push_str("      \"import\": \"./_runtime.mjs\",\n");
        out.push_str("      \"require\": \"./_runtime.js\"\n");
        out.push_str("    }");
    }

    for name in input.winrt_subpath_names {
        out.push_str(",\n");
        out.push_str(&format!("    \"./{}\": {{\n", name));
        out.push_str(&format!("      \"types\": \"./{}.d.ts\",\n", name));
        out.push_str(&format!("      \"default\": \"./{}.js\"\n", name));
        out.push_str("    }");
    }

    append_com_exports(&mut out, input.has_com_output, true);
    append_win32_exports(&mut out, win32_namespaces, true);
    out.push_str("\n  }\n");
    out.push_str("}\n");
    out
}

fn render_native_package(has_com_output: bool, win32_namespaces: &BTreeSet<String>) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    out.push_str("  \"name\": \"@winapp/bindings\",\n");
    out.push_str("  \"type\": \"commonjs\",\n");
    out.push_str("  \"sideEffects\": false,\n");
    out.push_str("  \"exports\": {\n");
    append_com_exports(&mut out, has_com_output, false);
    append_win32_exports(&mut out, win32_namespaces, has_com_output);
    out.push_str("\n  }\n");
    out.push_str("}\n");
    out
}

fn append_com_exports(out: &mut String, include_com: bool, has_previous: bool) {
    if !include_com {
        return;
    }

    if has_previous {
        out.push_str(",\n");
    }
    out.push_str("    \"./com\": {\n");
    out.push_str("      \"types\": \"./com/index.d.ts\",\n");
    out.push_str("      \"import\": \"./com/index.mjs\",\n");
    out.push_str("      \"require\": \"./com/index.js\"\n");
    out.push_str("    },\n");
    out.push_str("    \"./com/*\": {\n");
    out.push_str("      \"types\": \"./com/*.d.ts\",\n");
    out.push_str("      \"import\": \"./com/*.js\",\n");
    out.push_str("      \"require\": \"./com/*.js\"\n");
    out.push_str("    }");
}

fn append_win32_exports(out: &mut String, namespaces: &BTreeSet<String>, has_previous: bool) {
    if namespaces.is_empty() {
        return;
    }
    if has_previous {
        out.push_str(",\n");
    }
    out.push_str("    \"./win32\": {\n");
    out.push_str("      \"types\": \"./win32/index.d.ts\",\n");
    out.push_str("      \"import\": \"./win32/index.mjs\",\n");
    out.push_str("      \"require\": \"./win32/index.js\"\n");
    out.push_str("    },\n");
    out.push_str("    \"./win32/*\": {\n");
    out.push_str("      \"types\": \"./win32/*.d.ts\",\n");
    out.push_str("      \"import\": \"./win32/*.js\",\n");
    out.push_str("      \"require\": \"./win32/*.js\"\n");
    out.push_str("    }");
    for namespace in namespaces {
        out.push_str(&format!(",\n    \"./win32/{namespace}\": {{\n"));
        out.push_str(&format!(
            "      \"types\": \"./win32/{namespace}/index.d.ts\",\n"
        ));
        out.push_str(&format!(
            "      \"import\": \"./win32/{namespace}/index.mjs\",\n"
        ));
        out.push_str(&format!(
            "      \"require\": \"./win32/{namespace}/index.js\"\n"
        ));
        out.push_str("    }");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_bindings_produces_root_only() {
        let names: BTreeSet<String> = BTreeSet::new();
        let out = render_package_json(&PackageManifestInput {
            subpath_names: &names,
        });
        assert!(
            out.contains("\"name\": \"@winapp/bindings\""),
            "should set package name"
        );
        assert!(
            out.contains("\"type\": \"commonjs\""),
            "should set commonjs"
        );
        assert!(
            out.contains("\"sideEffects\": false"),
            "should set sideEffects: false"
        );
        assert!(out.contains("\"./index.mjs\""), "should point ESM at .mjs");
        assert!(out.contains("\"./index.js\""), "should point CJS at .js");
        assert!(
            out.contains("\"./index.proxy.js\""),
            "should expose proxy barrel"
        );
        assert!(
            out.contains("\"./runtime\""),
            "should expose runtime subpath"
        );
        assert!(out.contains("\"./_runtime.d.ts\""));
        assert!(out.contains("\"./_runtime.mjs\""));
        assert!(out.contains("\"./_runtime.js\""));
        assert!(!out.contains("    },\n  }"), "must not emit trailing comma");
    }

    #[test]
    fn winrt_runtime_reexport_renders_configured_import() {
        let default_js = render_winrt_runtime_js("@microsoft/dynwinrt");
        let default_mjs = render_winrt_runtime_mjs("@microsoft/dynwinrt");
        let default_dts = render_winrt_runtime_dts("@microsoft/dynwinrt");
        assert!(default_js.contains("module.exports = require(\"@microsoft/dynwinrt\");"));
        assert!(default_mjs.contains("export * from \"@microsoft/dynwinrt\";"));
        assert!(default_dts.contains("export * from \"@microsoft/dynwinrt\";"));

        let custom_js = render_winrt_runtime_js("../dist/winrt.js");
        let custom_mjs = render_winrt_runtime_mjs("../dist/winrt.js");
        let custom_dts = render_winrt_runtime_dts("../dist/winrt.js");
        assert!(custom_js.contains("module.exports = require(\"../dist/winrt.js\");"));
        assert!(custom_mjs.contains("export * from \"../dist/winrt.js\";"));
        assert!(custom_dts.contains("export * from \"../dist/winrt.js\";"));
    }

    #[test]
    fn subpath_exports_are_alphabetical() {
        let mut names: BTreeSet<String> = BTreeSet::new();
        names.insert("Uri".into());
        names.insert("AppWindow".into());
        names.insert("LanguageModel".into());
        let out = render_package_json(&PackageManifestInput {
            subpath_names: &names,
        });
        let a = out.find("\"./AppWindow\"").expect("AppWindow present");
        let l = out
            .find("\"./LanguageModel\"")
            .expect("LanguageModel present");
        let u = out.find("\"./Uri\"").expect("Uri present");
        assert!(a < l && l < u, "subpaths must be alphabetically ordered");
        for name in ["AppWindow", "LanguageModel", "Uri"] {
            assert!(
                out.contains(&format!("\"./{}.js\"", name)),
                "subpath {} must reference its .js",
                name
            );
            assert!(
                out.contains(&format!("\"./{}.d.ts\"", name)),
                "subpath {} must reference its .d.ts",
                name
            );
        }
    }

    #[test]
    fn mixed_package_keeps_duplicate_names_in_separate_domains() {
        let winrt = BTreeSet::from(["Uri".to_string()]);
        let out = render_bindings_package_json(&BindingsPackageManifestInput {
            has_winrt_root: true,
            has_winrt_runtime: true,
            has_com_output: true,
            winrt_subpath_names: &winrt,
        });

        assert!(out.contains("\"./Uri\""));
        assert!(out.contains("\"./runtime\""));
        assert!(out.contains("\"./com\""));
        assert!(out.contains("\"./com/*\""));
        assert!(out.contains("\"types\": \"./com/*.d.ts\""));
        assert!(out.contains("\"import\": \"./com/*.js\""));
        assert!(out.contains("\"require\": \"./com/index.js\""));
        assert!(out.contains("\"require\": \"./com/*.js\""));
    }

    #[test]
    fn winrt_root_without_runtime_files_omits_runtime_export() {
        let winrt = BTreeSet::from(["windows/foundation/Uri".to_string()]);
        let out = render_bindings_package_json(&BindingsPackageManifestInput {
            has_winrt_root: true,
            has_winrt_runtime: false,
            has_com_output: true,
            winrt_subpath_names: &winrt,
        });
        let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
        let exports = parsed["exports"].as_object().unwrap();
        assert!(exports.contains_key("."));
        assert!(exports.contains_key("./proxy"));
        assert!(!exports.contains_key("./runtime"));
        assert!(exports.contains_key("./windows/foundation/Uri"));
        assert!(exports.contains_key("./com"));
    }

    #[test]
    fn win32_package_preserves_root_isolation_and_namespace_exports() {
        let namespaces = BTreeSet::from(["windows/win32/system/registry".to_string()]);
        for has_winrt_root in [false, true] {
            for has_com_output in [false, true] {
                let names = BTreeSet::from(["windows/foundation/Uri".to_string()]);
                let input = BindingsPackageManifestInput {
                    has_winrt_root,
                    has_winrt_runtime: has_winrt_root,
                    has_com_output,
                    winrt_subpath_names: &names,
                };
                let output = render_bindings_package_json_with_win32(&input, &namespaces);
                let output: serde_json::Value = serde_json::from_str(&output).unwrap();
                let exports = output["exports"].as_object().unwrap();
                assert_eq!(exports.contains_key("."), has_winrt_root);
                assert_eq!(exports.contains_key("./runtime"), has_winrt_root);
                assert_eq!(exports.contains_key("./com"), has_com_output);
                assert!(exports.contains_key("./win32"));
                assert_eq!(
                    exports["./win32/windows/win32/system/registry"]["import"],
                    "./win32/windows/win32/system/registry/index.mjs"
                );
                if has_winrt_root {
                    let baseline: serde_json::Value =
                        serde_json::from_str(&render_bindings_package_json(&input)).unwrap();
                    for (key, value) in baseline["exports"].as_object().unwrap() {
                        assert_eq!(&exports[key], value);
                    }
                }
            }
        }
    }

    #[test]
    fn com_only_package_exposes_only_explicit_com_subpaths() {
        let module = "windows/win32/ui/shell/ITaskbarList3";
        let winrt = BTreeSet::new();
        let out = render_bindings_package_json(&BindingsPackageManifestInput {
            has_winrt_root: false,
            has_winrt_runtime: false,
            has_com_output: true,
            winrt_subpath_names: &winrt,
        });

        assert!(out.contains("\"type\": \"commonjs\""));
        assert!(!out.contains("\"main\""));
        assert!(!out.contains("\n  \"types\":"));
        assert!(!out.contains("\".\":"));
        assert!(!out.contains(&format!("\"./{module}\"")));
        assert!(out.contains("\"import\": \"./com/index.mjs\""));
        assert!(out.contains("\"require\": \"./com/index.js\""));
        assert!(out.contains("\"./com/*\""));
    }

    #[test]
    fn python_manifest_uses_abi_range_and_zero_dep_backend() {
        let out = render_python_pyproject(&PythonPackageManifestInput {
            distribution_name: "contoso-winrt",
            import_name: "contoso_winrt",
            package_version: "1.2.3",
            runtime_version: "0.4.5",
            namespace_packages: &[
                "_pyinstaller".into(),
                "windows".into(),
                "windows.foundation".into(),
            ],
        });

        assert!(out.contains("requires = []"));
        assert!(out.contains("build-backend = \"_dynwinrt_build\""));
        assert!(out.contains("backend-path = [\".\"]"));
        assert!(out.contains("name = \"contoso-winrt\""));
        assert!(out.contains("requires-python = \">=3.11,<3.16\""));
        assert!(out.contains("dependencies = [\"dynwinrt>=0.4.5,<0.5.0\"]"));
        assert!(out.contains("[project.entry-points.pyinstaller40]"));
        assert!(out.contains("hook-dirs = \"contoso_winrt._pyinstaller:get_hook_dirs\""));
        assert!(out.contains("import-name = \"contoso_winrt\""));
        assert!(out.contains("package-dir = \"src\""));
        assert!(!out.contains("setuptools"));
        assert!(!out.contains("platform-tags"));

        let winappsdk = render_python_pyproject_with_platforms(
            &PythonPackageManifestInput {
                distribution_name: "contoso-winrt",
                import_name: "contoso_winrt",
                package_version: "1.2.3",
                runtime_version: "1.2.3",
                namespace_packages: &[],
            },
            true,
            &["win_amd64".into(), "win_arm64".into()],
        );
        assert!(winappsdk.contains("dependencies = [\"dynwinrt>=1.2.3,<2.0.0\"]"));
        assert!(winappsdk.contains("[project.entry-points.\"dynwinrt.winappsdk\"]"));
        assert!(winappsdk.contains("[project.entry-points.pyinstaller40]"));
        assert!(winappsdk.contains("platform-tags = [\"win_amd64\", \"win_arm64\"]"));
    }

    #[test]
    fn python_runtime_dependency_spec_handles_pre_1_and_post_1_versions() {
        assert_eq!(
            python_runtime_dependency_spec("0.1.0"),
            "dynwinrt>=0.1.0,<0.2.0"
        );
        assert_eq!(
            python_runtime_dependency_spec("0.1.0-alpha.1"),
            "dynwinrt>=0.1.0a1,<0.2.0"
        );
        assert_eq!(
            python_runtime_dependency_spec("0.1.0-rc.24"),
            "dynwinrt>=0.1.0rc24,<0.2.0"
        );
        assert_eq!(
            python_runtime_dependency_spec("0.1.0rc24"),
            "dynwinrt>=0.1.0rc24,<0.2.0"
        );
        assert_eq!(
            python_runtime_dependency_spec("0.1.0-dev.1"),
            "dynwinrt>=0.1.0.dev1,<0.2.0"
        );
        assert_eq!(
            python_runtime_dependency_spec("0.1.0+build-1"),
            "dynwinrt>=0.1.0,<0.2.0"
        );
        assert_eq!(
            python_runtime_dependency_spec("0.1.0-alpha.2+local.9"),
            "dynwinrt>=0.1.0a2,<0.2.0"
        );
        assert_eq!(
            python_runtime_dependency_spec("1.4.2"),
            "dynwinrt>=1.4.2,<2.0.0"
        );
        assert_eq!(
            python_runtime_dependency_spec("1.4.2+local.1"),
            "dynwinrt>=1.4.2,<2.0.0"
        );
    }

    #[test]
    fn pep440_version_normalization_matches_release_rules_and_fails_closed() {
        for (input, expected) in [
            ("0.1.0", "0.1.0"),
            ("1.2.3", "1.2.3"),
            ("0.1.0-alpha.1", "0.1.0a1"),
            ("0.1.0-a.1", "0.1.0a1"),
            ("0.1.0-alpha1", "0.1.0a1"),
            ("0.1.0-beta.2", "0.1.0b2"),
            ("0.1.0-rc.2", "0.1.0rc2"),
            ("0.1.0-pre.3", "0.1.0rc3"),
            ("0.1.0-preview.24", "0.1.0rc24"),
            ("0.1.0-dev.1", "0.1.0.dev1"),
            ("0.1.0-dev1", "0.1.0.dev1"),
            ("0.1.0-post.5", "0.1.0.post5"),
            ("0.1.0-1", "0.1.0.post1"),
            ("0.1.0a1", "0.1.0a1"),
            ("0.1.0b2", "0.1.0b2"),
            ("0.1.0rc3", "0.1.0rc3"),
            ("0.1.0.dev4", "0.1.0.dev4"),
            ("0.1.0.post5", "0.1.0.post5"),
            ("0.1.0-alpha.1.dev.2", "0.1.0a1.dev2"),
            ("0.1.0-rc.1.post.2", "0.1.0rc1.post2"),
            ("0.1.0+build-1", "0.1.0+build.1"),
        ] {
            assert_eq!(
                normalize_pep440_version(input).unwrap(),
                expected,
                "version {input}"
            );
        }
        for invalid in [
            "0.1.0-foo.1",
            "0.1.0-snapshot",
            "0.1.0-rc.1-extra",
            "not-a-version",
            "",
        ] {
            assert!(
                normalize_pep440_version(invalid).is_err(),
                "expected error for invalid PEP 440 version {invalid:?}"
            );
        }
    }

    #[test]
    fn winrt_esm_package_sets_module_type_side_effects_false_and_clean_exports() {
        let subpaths = BTreeSet::from([
            "_runtime_classes".to_string(),
            "lifetime".to_string(),
            "windows/foundation/Uri".to_string(),
        ]);
        let rendered = render_winrt_esm_package_json(&subpaths, true);
        let parsed: serde_json::Value = serde_json::from_str(&rendered).expect("valid JSON");
        assert_eq!(parsed["type"], "module");
        assert_eq!(parsed["sideEffects"], false);
        assert_eq!(parsed["main"], "./index.js");
        assert_eq!(parsed["types"], "./index.d.ts");
        assert_eq!(parsed["exports"]["."]["types"], "./index.d.ts");
        assert_eq!(parsed["exports"]["."]["import"], "./index.js");
        assert_eq!(parsed["exports"]["."]["default"], "./index.js");
        assert_eq!(
            parsed["exports"]["./runtime"],
            serde_json::json!({
                "types": "./_runtime.d.ts",
                "import": "./_runtime.js",
                "default": "./_runtime.js"
            })
        );
        assert!(parsed["exports"].get("./proxy").is_none());
        assert_eq!(
            parsed["exports"]["./windows/foundation/Uri"]["import"],
            "./windows/foundation/Uri.js"
        );
        assert_eq!(
            parsed["exports"]["./windows/foundation/Uri"]["types"],
            "./windows/foundation/Uri.d.ts"
        );

        let without_runtime = render_winrt_esm_package_json(&subpaths, false);
        let parsed_without_runtime: serde_json::Value =
            serde_json::from_str(&without_runtime).expect("valid JSON");
        assert!(parsed_without_runtime["exports"].get("./runtime").is_none());
    }

    #[test]
    fn python_build_backend_has_all_pep517_and_pep660_hooks() {
        let backend = render_python_build_backend();
        for hook in [
            "def get_requires_for_build_wheel(",
            "def get_requires_for_build_editable(",
            "def get_requires_for_build_sdist(",
            "def prepare_metadata_for_build_wheel(",
            "prepare_metadata_for_build_editable",
            "def build_wheel(",
            "def build_editable(",
            "def build_sdist(",
        ] {
            assert!(backend.contains(hook), "missing hook {hook}");
        }
    }
}
