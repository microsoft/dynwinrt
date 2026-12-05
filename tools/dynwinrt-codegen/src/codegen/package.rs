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
];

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
}

impl PythonDistributionMetadata {
    pub fn new(
        input: &PythonPackageManifestInput<'_>,
        winappsdk: bool,
        platform_tags: &[String],
    ) -> Self {
        let mut entry_points = Vec::new();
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
        entry_points.sort();
        Self {
            distribution_name: input.distribution_name.to_string(),
            import_name: input.import_name.to_string(),
            package_version: input.package_version.to_string(),
            requires_python: PYTHON_REQUIRES_PYTHON,
            runtime_dependency: python_runtime_dependency_spec(input.runtime_version),
            platform_tags: platform_tags.to_vec(),
            entry_points,
        }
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
        let platform_line = if self.platform_tags.is_empty() {
            String::new()
        } else {
            let quoted = self
                .platform_tags
                .iter()
                .map(|tag| format!("\"{tag}\""))
                .collect::<Vec<_>>()
                .join(", ");
            format!("platform-tags = [{quoted}]\n")
        };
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
             import-name = \"{import_name}\"\n\
             package-dir = \"src\"\n\
             {platform_line}",
            distribution_name = self.distribution_name,
            package_version = self.package_version,
            requires_python = self.requires_python,
            runtime_dep = self.runtime_dependency,
            import_name = self.import_name,
        )
    }
}

/// Compute a PEP 440 compatible runtime version range (`dynwinrt>={floor},<{next_breaking}`).
///
/// Pre-1.0 versions (`0.x.y`) treat minor bumps as breaking (`<0.{x+1}.0`);
/// 1.0+ versions treat major bumps as breaking (`<{major+1}.0.0`).
pub fn python_runtime_dependency_spec(runtime_version: &str) -> String {
    let core = runtime_version
        .split(['-', '+', 'a', 'b', 'r', 'p', 'd'])
        .next()
        .unwrap_or(runtime_version);
    let mut parts = core.split('.');
    let major = parts.next().and_then(|part| part.parse::<u64>().ok());
    let minor = parts.next().and_then(|part| part.parse::<u64>().ok());
    match (major, minor) {
        (Some(0), Some(minor)) => format!("dynwinrt>={runtime_version},<0.{}.0", minor + 1),
        (Some(major), Some(_)) => format!("dynwinrt>={runtime_version},<{}.0.0", major + 1),
        _ => format!("dynwinrt=={runtime_version}"),
    }
}

/// Preserve the existing WinRT-only renderer API and byte-for-byte output.
pub fn render_package_json(input: &PackageManifestInput<'_>) -> String {
    render_bindings_package_json(&BindingsPackageManifestInput {
        has_winrt_root: true,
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

pub fn render_python_build_backend() -> String {
    r#"# Generated by dynwinrt-codegen — do not edit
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
import tarfile
import tomllib
from typing import Any
import zipfile


_FIXED_TIME = (2020, 1, 1, 0, 0, 0)
_PRERELEASE_RE = re.compile(
    r"^(\d+(?:\.\d+)*)-(alpha|beta|preview|pre|rc)\.(\d+)$", re.IGNORECASE
)
_PRERELEASE_MAP = {
    "alpha": "a",
    "beta": "b",
    "preview": "rc",
    "pre": "rc",
    "rc": "rc",
}


def _fs_path(path: Path | str) -> str:
    text = os.path.abspath(os.fspath(path))
    if os.name == "nt" and len(text) >= 248 and not text.startswith("\\\\?\\"):
        if text.startswith("\\\\"):
            return "\\\\?\\UNC\\" + text[2:]
        return "\\\\?\\" + text
    return text


def _normalize_dist(name: str) -> str:
    return re.sub(r"[-_.]+", "_", name).lower()


def _normalize_version(version: str) -> str:
    match = _PRERELEASE_RE.match(version)
    if match:
        base, kind, number = match.groups()
        return f"{base}{_PRERELEASE_MAP[kind.lower()]}{number}"
    return version


def _load_config() -> dict[str, Any]:
    root = Path.cwd().resolve()
    with open(_fs_path(root / "pyproject.toml"), "rb") as stream:
        data = tomllib.load(stream)
    project = data["project"]
    tool = data.get("tool", {}).get("dynwinrt", {})
    name = str(project["name"])
    version = _normalize_version(str(project["version"]))
    import_name = str(tool.get("import-name") or _normalize_dist(name))
    package_dir = str(tool.get("package-dir", "src"))
    platform_tags = [str(tag) for tag in tool.get("platform-tags", ())]
    return {
        "root": root,
        "name": name,
        "dist": _normalize_dist(name),
        "version": version,
        "requires_python": str(project.get("requires-python", ">=3.11,<3.16")),
        "dependencies": [str(dep) for dep in project.get("dependencies", ())],
        "entry_points": dict(project.get("entry-points", {})),
        "import_name": import_name,
        "package_dir": package_dir,
        "platform_tags": platform_tags,
    }


def _wheel_tags(cfg: dict[str, Any]) -> tuple[bool, list[str], str]:
    platforms: list[str] = cfg["platform_tags"]
    if platforms:
        return False, [f"py3-none-{p}" for p in platforms], f"py3-none-{'.'.join(platforms)}"
    return True, ["py3-none-any"], "py3-none-any"


def _dist_info_files(cfg: dict[str, Any]) -> dict[str, bytes]:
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
    entry_points: dict[str, dict[str, str]] = cfg["entry_points"]
    if entry_points:
        ep_lines: list[str] = []
        for group in sorted(entry_points):
            ep_lines.append(f"[{group}]")
            for key, value in sorted(entry_points[group].items()):
                ep_lines.append(f"{key} = {value}")
            ep_lines.append("")
        files["entry_points.txt"] = ("\n".join(ep_lines)).encode("utf-8")
    return files


def _iter_package_files(cfg: dict[str, Any]) -> list[tuple[str, str]]:
    pkg_dir = cfg["root"] / cfg["package_dir"] / cfg["import_name"]
    pkg_fs = _fs_path(pkg_dir)
    entries: list[tuple[str, str]] = []
    for dirpath, dirnames, filenames in os.walk(pkg_fs):
        dirnames[:] = sorted(d for d in dirnames if d != "__pycache__")
        rel_dir = os.path.relpath(dirpath, pkg_fs)
        for filename in sorted(filenames):
            if filename.endswith((".pyc", ".pyo")):
                continue
            full = os.path.join(dirpath, filename)
            rel = filename if rel_dir == "." else f"{rel_dir}/{filename}"
            arc = f"{cfg['import_name']}/{rel.replace(os.sep, '/')}"
            entries.append((arc, full))
    entries.sort(key=lambda item: item[0])
    return entries


def _write_wheel(wheel_path: Path, cfg: dict[str, Any], payload: list[tuple[str, bytes]]) -> None:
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
    payload = []
    for arcname, full in _iter_package_files(cfg):
        with open(full, "rb") as stream:
            payload.append((arcname, stream.read()))
    _write_wheel(Path(wheel_directory) / filename, cfg, payload)
    return filename


def build_editable(
    wheel_directory: str,
    config_settings: dict[str, Any] | None = None,
    metadata_directory: str | None = None,
) -> str:
    cfg = _load_config()
    _, _, tag = _wheel_tags(cfg)
    filename = f"{cfg['dist']}-{cfg['version']}-{tag}.whl"
    src_dir = (cfg["root"] / cfg["package_dir"]).resolve()
    pth = f"{src_dir}\n".encode("utf-8")
    _write_wheel(Path(wheel_directory) / filename, cfg, [(f"{cfg['import_name']}.pth", pth)])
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
        with open(_fs_path(cfg["root"] / root_file), "rb") as stream:
            members.append((root_file, stream.read()))
    for arcname, full in _iter_package_files(cfg):
        with open(full, "rb") as stream:
            members.append((f"{cfg['package_dir']}/{arcname}", stream.read()))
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
"#
    .to_string()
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
        assert!(!out.contains("    },\n  }"), "must not emit trailing comma");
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
            has_com_output: true,
            winrt_subpath_names: &winrt,
        });

        assert!(out.contains("\"./Uri\""));
        assert!(out.contains("\"./com\""));
        assert!(out.contains("\"./com/*\""));
        assert!(out.contains("\"types\": \"./com/*.d.ts\""));
        assert!(out.contains("\"import\": \"./com/*.js\""));
        assert!(out.contains("\"require\": \"./com/index.js\""));
        assert!(out.contains("\"require\": \"./com/*.js\""));
    }

    #[test]
    fn win32_package_preserves_root_isolation_and_namespace_exports() {
        let namespaces = BTreeSet::from(["windows/win32/system/registry".to_string()]);
        for has_winrt_root in [false, true] {
            for has_com_output in [false, true] {
                let names = BTreeSet::from(["windows/foundation/Uri".to_string()]);
                let input = BindingsPackageManifestInput {
                    has_winrt_root,
                    has_com_output,
                    winrt_subpath_names: &names,
                };
                let output = render_bindings_package_json_with_win32(&input, &namespaces);
                let output: serde_json::Value = serde_json::from_str(&output).unwrap();
                let exports = output["exports"].as_object().unwrap();
                assert_eq!(exports.contains_key("."), has_winrt_root);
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
            python_runtime_dependency_spec("0.1.0-rc.24"),
            "dynwinrt>=0.1.0-rc.24,<0.2.0"
        );
        assert_eq!(
            python_runtime_dependency_spec("0.1.0rc24"),
            "dynwinrt>=0.1.0rc24,<0.2.0"
        );
        assert_eq!(
            python_runtime_dependency_spec("1.4.2"),
            "dynwinrt>=1.4.2,<2.0.0"
        );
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
