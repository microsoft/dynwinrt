// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Optional, transaction-owned third-party WinRT component DLL bundle for
//! generated Python packages. No native input is executed during generation.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use object::{Object, ObjectSection};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub(crate) const MANIFEST: &str = ".dynwinrt-native-dlls.json";
const CONFIG: &str = "_native_dlls.json";
const WHEEL_HOOK: &str = "_dynwinrt_build/wheel.py";
const ROOT_MARKER: &str = " # dynwinrt: native component DLL registration";
const MAX_DLL_SIZE: u64 = 128 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Configuration {
    schema_version: u32,
    dlls: BTreeMap<String, BTreeMap<String, String>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    generator_version: String,
    configuration: Configuration,
    files: BTreeMap<String, String>,
}

pub(crate) struct Bundle {
    manifest: Manifest,
    contents: BTreeMap<String, Vec<u8>>,
}

fn regeneration_error(reason: impl std::fmt::Display) -> String {
    format!(
        "{reason}. Clean the dedicated output directory and regenerate the complete bindings \
         package with matching native DLL inputs. Existing output has not been changed."
    )
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn valid_hash(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn valid_dll_filename(name: &str) -> bool {
    !name.is_empty()
        && name.len() > 4
        && name.to_ascii_lowercase().ends_with(".dll")
        && !name.contains(['/', '\\', ':', '\0'])
        && name != "."
        && name != ".."
}

fn dll_path(architecture: &str, filename: &str) -> String {
    format!("_native/components/{architecture}/{filename}")
}

pub(crate) fn parse_inputs(paths: &[String]) -> Result<Option<Vec<PathBuf>>, String> {
    if paths.is_empty() {
        return Ok(None);
    }
    if paths
        .iter()
        .any(|path| path.trim().is_empty() || path.contains('\0'))
    {
        return Err(
            "Each --native-dll-path must be a nonempty file or directory path without NUL".into(),
        );
    }
    Ok(Some(paths.iter().map(PathBuf::from).collect()))
}

fn read_input(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    let metadata = fs::metadata(path).map_err(|error| {
        format!(
            "Cannot inspect native DLL input {}: {error}",
            path.display()
        )
    })?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > limit {
        return Err(format!(
            "Native DLL input {} must be a nonempty file no larger than {limit} bytes",
            path.display()
        ));
    }
    let bytes = fs::read(path)
        .map_err(|error| format!("Cannot read native DLL input {}: {error}", path.display()))?;
    if bytes.is_empty() || bytes.len() as u64 > limit {
        return Err(format!("Native DLL input changed size: {}", path.display()));
    }
    Ok(bytes)
}

enum DllArchitecture {
    Supported(&'static str),
    Unsupported(u16),
}

fn validate_pe(bytes: &[u8]) -> Result<DllArchitecture, String> {
    let file =
        object::File::parse(bytes).map_err(|error| format!("Invalid native DLL PE: {error}"))?;
    if file.format() != object::BinaryFormat::Pe {
        return Err("Native DLL input must be a PE DLL, not an object file or executable".into());
    }
    let characteristics = match file.flags() {
        object::FileFlags::Coff { characteristics } => characteristics,
        _ => return Err("Native DLL input has no PE characteristics".into()),
    };
    if characteristics & object::pe::IMAGE_FILE_DLL == 0 {
        return Err("Native DLL PE input is not marked as a DLL".into());
    }
    let offset = bytes
        .get(0x3c..0x40)
        .map(|value| u32::from_le_bytes(value.try_into().unwrap()) as usize)
        .ok_or("Truncated native DLL DOS header")?;
    let machine_start = offset
        .checked_add(4)
        .ok_or("Invalid native DLL PE offset")?;
    let machine_end = offset
        .checked_add(6)
        .ok_or("Invalid native DLL PE offset")?;
    let machine = bytes
        .get(machine_start..machine_end)
        .map(|value| u16::from_le_bytes(value.try_into().unwrap()))
        .ok_or("Truncated native DLL PE header")?;
    for section in file.sections() {
        section
            .data()
            .map_err(|error| format!("Invalid native DLL PE section bounds: {error}"))?;
    }
    Ok(match (machine, file.architecture()) {
        (0x8664, object::Architecture::X86_64) => DllArchitecture::Supported("x64"),
        (0xaa64, object::Architecture::Aarch64) => DllArchitecture::Supported("arm64"),
        _ => DllArchitecture::Unsupported(machine),
    })
}

fn inspect_directory_entry(root: &Path, path: &Path) -> Result<(fs::Metadata, PathBuf), String> {
    let metadata = fs::symlink_metadata(path).map_err(|error| {
        format!(
            "Cannot inspect native DLL directory entry {}: {error}",
            path.display()
        )
    })?;
    if super::is_link_or_reparse_point(&metadata) {
        return Err(format!(
            "Refusing linked native DLL directory entry {}; directory searches do not follow links or reparse points",
            path.display()
        ));
    }
    let resolved = fs::canonicalize(path).map_err(|error| {
        format!(
            "Cannot resolve native DLL directory entry {}: {error}",
            path.display()
        )
    })?;
    if !resolved.starts_with(root) {
        return Err(format!(
            "Native DLL directory entry {} resolves outside {}",
            path.display(),
            root.display()
        ));
    }
    Ok((metadata, resolved))
}

fn directory_dlls(input: &Path) -> Result<Vec<PathBuf>, String> {
    let metadata = fs::symlink_metadata(input).map_err(|error| {
        format!(
            "Cannot inspect native DLL directory {}: {error}",
            input.display()
        )
    })?;
    if super::is_link_or_reparse_point(&metadata) {
        return Err(format!(
            "Refusing linked native DLL directory {}",
            input.display()
        ));
    }
    let root = fs::canonicalize(input).map_err(|error| {
        format!(
            "Cannot resolve native DLL directory {}: {error}",
            input.display()
        )
    })?;
    let mut pending = vec![root.clone()];
    let mut visited = BTreeSet::new();
    let mut files = BTreeSet::new();
    while let Some(directory) = pending.pop() {
        let (metadata, resolved) = inspect_directory_entry(&root, &directory)?;
        if !metadata.is_dir() {
            return Err(format!(
                "Native DLL search directory is no longer a directory: {}",
                directory.display()
            ));
        }
        if !visited.insert(resolved) {
            continue;
        }
        let mut entries = fs::read_dir(&directory)
            .map_err(|error| {
                format!(
                    "Cannot read native DLL directory {}: {error}",
                    directory.display()
                )
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| {
                format!(
                    "Cannot read native DLL directory {}: {error}",
                    directory.display()
                )
            })?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path).map_err(|error| {
                format!(
                    "Cannot inspect native DLL directory entry {}: {error}",
                    path.display()
                )
            })?;
            if super::is_link_or_reparse_point(&metadata) {
                return Err(format!(
                    "Refusing linked native DLL directory entry {}; directory searches do not follow links or reparse points",
                    path.display()
                ));
            }
            if metadata.is_dir() {
                pending.push(path);
            } else if entry
                .file_name()
                .to_string_lossy()
                .to_ascii_lowercase()
                .ends_with(".dll")
            {
                let (metadata, resolved) = inspect_directory_entry(&root, &path)?;
                if !metadata.is_file() {
                    return Err(format!(
                        "Native DLL directory match is not a file: {}",
                        path.display()
                    ));
                }
                files.insert(resolved);
            }
        }
    }
    Ok(files.into_iter().collect())
}

fn from_inputs(paths: Vec<PathBuf>) -> Result<Bundle, String> {
    let mut contents = BTreeMap::new();
    let mut dlls: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut sources: BTreeMap<(String, String), (String, PathBuf)> = BTreeMap::new();
    let mut ignored = BTreeSet::new();

    for input in paths.iter().collect::<BTreeSet<_>>() {
        let metadata = fs::metadata(input).map_err(|error| {
            format!(
                "Cannot inspect native DLL input {}: {error}",
                input.display()
            )
        })?;
        let directory = metadata.is_dir();
        let candidates = if directory {
            directory_dlls(input)?
        } else {
            vec![input.clone()]
        };
        let mut supported = false;
        for path in candidates {
            let filename = path
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| format!("Invalid native DLL filename: {}", path.display()))?
                .to_string();
            if !valid_dll_filename(&filename) {
                return Err(format!(
                    "Native DLL input must have a valid .dll filename: {}",
                    path.display()
                ));
            }
            let bytes = read_input(&path, MAX_DLL_SIZE)?;
            let architecture = match validate_pe(&bytes)
                .map_err(|error| format!("{}: {error}", path.display()))?
            {
                DllArchitecture::Supported(architecture) => architecture,
                DllArchitecture::Unsupported(machine) if directory => {
                    if ignored.insert(path.clone()) {
                        eprintln!(
                            "warning: ignoring unsupported native DLL PE machine 0x{machine:04x} discovered in {}",
                            path.display()
                        );
                    }
                    continue;
                }
                DllArchitecture::Unsupported(machine) => {
                    return Err(format!(
                        "Unsupported native DLL PE machine 0x{machine:04x} in explicit file {}",
                        path.display()
                    ));
                }
            };
            supported = true;
            let key = (architecture.to_string(), filename.to_ascii_lowercase());
            if let Some((existing_name, existing_source)) = sources.get(&key) {
                let relative = dll_path(architecture, existing_name);
                if contents
                    .get(&relative)
                    .is_some_and(|existing| existing != &bytes)
                {
                    return Err(format!(
                        "Conflicting native DLL inputs for {architecture}/{existing_name}: {} and {} have different contents",
                        existing_source.display(),
                        path.display()
                    ));
                }
            } else {
                let relative = dll_path(architecture, &filename);
                let hash = digest(&bytes);
                sources.insert(key, (filename.clone(), path.clone()));
                dlls.entry(architecture.to_string())
                    .or_default()
                    .insert(filename, hash);
                contents.insert(relative, bytes);
            }
        }
        if !supported {
            return Err(format!(
                "No supported native component DLLs found in directory {}; searched recursively for *.dll (x64 or ARM64)",
                input.display()
            ));
        }
    }

    let configuration = Configuration {
        schema_version: 1,
        dlls,
    };
    Ok(Bundle {
        manifest: Manifest {
            schema_version: 1,
            generator_version: env!("CARGO_PKG_VERSION").into(),
            configuration,
            files: BTreeMap::new(),
        },
        contents,
    })
}

fn resource_path(output: &Path, relative: &str) -> Result<String, String> {
    if relative == "MANIFEST.in" {
        return Ok(relative.into());
    }
    if relative == WHEEL_HOOK {
        return Ok(format!("src/{WHEEL_HOOK}"));
    }
    let layout = super::python_output_layout(output)?;
    Ok(format!("src/{}/{relative}", layout.import_name))
}

fn allowed_files(
    output: &Path,
    config: &Configuration,
    include_wheel_hook: bool,
) -> Result<BTreeSet<String>, String> {
    let mut files = vec![
        CONFIG.to_string(),
        "_native_dlls.py".to_string(),
        "_native_dlls.pyi".to_string(),
    ];
    if include_wheel_hook {
        files.push(WHEEL_HOOK.to_string());
        files.push("MANIFEST.in".to_string());
    }
    for (arch, entries) in &config.dlls {
        for filename in entries.keys() {
            files.push(dll_path(arch, filename));
        }
    }
    files
        .into_iter()
        .map(|relative| resource_path(output, &relative))
        .collect()
}

fn read_manifest(output: &Path) -> Result<Option<Manifest>, String> {
    let path = output.join(MANIFEST);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("Cannot inspect {}: {error}", path.display())),
    };
    if super::is_link_or_reparse_point(&metadata) || !metadata.is_file() || metadata.len() > 262144
    {
        return Err(regeneration_error("Invalid native component DLL manifest"));
    }
    let content =
        fs::read(&path).map_err(|error| format!("Cannot read {}: {error}", path.display()))?;
    let manifest: Manifest = serde_json::from_slice(&content).map_err(|error| {
        regeneration_error(format!("Invalid native component DLL manifest: {error}"))
    })?;
    let config = &manifest.configuration;
    if manifest.schema_version != 1
        || config.schema_version != 1
        || manifest.generator_version != env!("CARGO_PKG_VERSION")
        || config.dlls.is_empty()
        || config.dlls.iter().any(|(arch, entries)| {
            !matches!(arch.as_str(), "x64" | "arm64")
                || entries.is_empty()
                || entries
                    .iter()
                    .any(|(name, hash)| !valid_dll_filename(name) || !valid_hash(hash))
        })
    {
        return Err(regeneration_error(
            "Unsupported native component DLL manifest",
        ));
    }
    let has_wheel_hook = manifest
        .files
        .contains_key(&resource_path(output, WHEEL_HOOK)?);
    let allowed = allowed_files(output, config, has_wheel_hook)?;
    let mapped = |path: &str| resource_path(output, path);
    if manifest
        .files
        .iter()
        .any(|(path, hash)| !allowed.contains(path) || !valid_hash(hash))
        || ![CONFIG, "_native_dlls.py"]
            .iter()
            .all(|path| mapped(path).is_ok_and(|path| manifest.files.contains_key(&path)))
        || config.dlls.iter().any(|(arch, entries)| {
            entries.iter().any(|(name, hash)| {
                !mapped(&dll_path(arch, name))
                    .is_ok_and(|path| manifest.files.get(&path) == Some(hash))
            })
        })
    {
        return Err(regeneration_error(
            "Invalid native component DLL file inventory",
        ));
    }
    Ok(Some(manifest))
}

fn inspect_owned_path(output: &Path, relative: &str) -> Result<(), String> {
    let mut current = output.to_path_buf();
    for component in Path::new(relative).components() {
        if !matches!(component, std::path::Component::Normal(_)) {
            return Err(regeneration_error(
                "Invalid native component DLL resource path",
            ));
        }
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if super::is_link_or_reparse_point(&metadata) => {
                return Err(regeneration_error(format!(
                    "Native component DLL resource is linked: {}",
                    current.display()
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("Cannot inspect {}: {error}", current.display())),
        }
    }
    Ok(())
}

pub(super) fn relocate_python_package(
    output: &Path,
    previous: &super::PythonOutputLayout,
    layout: &super::PythonOutputLayout,
) -> Result<(), String> {
    let Some(mut manifest) = read_manifest(output)? else {
        return Ok(());
    };
    let old = format!("src/{}/", previous.import_name);
    let new = format!("src/{}/", layout.import_name);
    manifest.files = manifest
        .files
        .into_iter()
        .map(|(path, hash)| {
            (
                path.strip_prefix(&old)
                    .map(|suffix| format!("{new}{suffix}"))
                    .unwrap_or(path),
                hash,
            )
        })
        .collect();
    super::write_file(
        &output.join(MANIFEST),
        &format!(
            "{}\n",
            serde_json::to_string_pretty(&manifest)
                .map_err(|error| format!("Cannot serialize native DLL manifest: {error}"))?
        ),
    )
}

pub(crate) fn prepare(
    output: &Path,
    inputs: Option<Vec<PathBuf>>,
    owns_wheel_hook: bool,
) -> Result<Option<Bundle>, String> {
    let existing = read_manifest(output)?;
    if (inputs.is_some() || existing.is_some())
        && super::python_output_layout(output)?.import_name == "_dynwinrt_build"
    {
        return Err("Python native DLL output name `_dynwinrt_build` conflicts with the build-only helper; choose a different --output leaf name".into());
    }
    if existing.is_none()
        && inputs.is_none()
        && [CONFIG, "_native_dlls.py", "_native/components"]
            .iter()
            .map(|name| resource_path(output, name))
            .collect::<Result<Vec<_>, _>>()?
            .iter()
            .any(|name| super::path_entry_exists(&output.join(name)))
    {
        return Err(regeneration_error(
            "Native component DLL bundle artifacts have no ownership manifest",
        ));
    }

    let mut retained = BTreeMap::new();
    if let Some(manifest) = &existing {
        let prefix = format!("src/{}/", super::python_output_layout(output)?.import_name);
        for (relative, hash) in &manifest.files {
            inspect_owned_path(output, relative)?;
            let path = output.join(relative);
            let bytes = read_input(&path, MAX_DLL_SIZE)?;
            if digest(&bytes) != *hash {
                return Err(regeneration_error(format!(
                    "Native component DLL generated resource was modified: {}",
                    path.display()
                )));
            }
            if relative.ends_with(".dll") {
                let logical = relative
                    .strip_prefix(&prefix)
                    .ok_or("Invalid Python native DLL resource prefix")?
                    .to_string();
                retained.insert(logical, bytes);
            }
        }
    }

    let mut bundle = if let Some(inputs) = inputs {
        let requested = from_inputs(inputs)?;
        if let Some(existing) = &existing
            && existing.configuration != requested.manifest.configuration
        {
            return Err(regeneration_error(
                "Conflicting native component DLL payload",
            ));
        }
        requested
    } else if let Some(manifest) = existing {
        Bundle {
            manifest,
            contents: retained,
        }
    } else {
        return Ok(None);
    };

    let reservations = allowed_files(output, &bundle.manifest.configuration, owns_wheel_hook)?;
    let prior = read_manifest(output)?;
    for relative in reservations {
        inspect_owned_path(output, &relative)?;
        if super::path_entry_exists(&output.join(&relative))
            && !prior
                .as_ref()
                .is_some_and(|manifest| manifest.files.contains_key(&relative))
        {
            return Err(format!(
                "Refusing to overwrite non-generated native component DLL resource `{relative}`"
            ));
        }
    }
    bundle.manifest.files = prior.map(|manifest| manifest.files).unwrap_or_default();
    Ok(Some(bundle))
}

pub(crate) fn owned_files(output: &Path) -> Result<Vec<PathBuf>, String> {
    Ok(read_manifest(output)?
        .map(|manifest| {
            manifest
                .files
                .keys()
                .map(PathBuf::from)
                .chain(std::iter::once(PathBuf::from(MANIFEST)))
                .collect()
        })
        .unwrap_or_default())
}

pub(crate) fn owns(output: &Path, relative: &Path) -> Result<bool, String> {
    Ok(owned_files(output)?.iter().any(|path| path == relative))
}

pub(crate) fn owned_file_digest(output: &Path, relative: &str) -> Result<Option<String>, String> {
    Ok(read_manifest(output)?.and_then(|manifest| manifest.files.get(relative).cloned()))
}

impl Bundle {
    pub(crate) fn architectures(&self) -> BTreeSet<String> {
        self.manifest.configuration.dlls.keys().cloned().collect()
    }

    pub(crate) fn write(
        mut self,
        output: &Path,
        pyi: bool,
        owns_wheel_hook: bool,
    ) -> Result<(), String> {
        self.contents.insert(
            CONFIG.into(),
            format!(
                "{}\n",
                serde_json::to_string_pretty(&self.manifest.configuration)
                    .map_err(|error| format!("Cannot serialize native DLL config: {error}"))?
            )
            .into_bytes(),
        );
        self.contents
            .insert("_native_dlls.py".into(), python_registrar().into_bytes());
        if owns_wheel_hook {
            self.contents.insert(
                WHEEL_HOOK.into(),
                super::winappsdk_output::render_python_wheel_hook(&self.architectures())
                    .into_bytes(),
            );
            self.contents.insert(
                "MANIFEST.in".into(),
                format!(
                    "{}include src/{WHEEL_HOOK}\n",
                    super::GENERATED_PYTHON_HEADER
                )
                .into_bytes(),
            );
        }
        if pyi {
            self.contents.insert(
                "_native_dlls.pyi".into(),
                format!(
                    "{}from pathlib import Path\n\ndef register_native_dlls() -> Path: ...\n",
                    super::GENERATED_PYTHON_HEADER
                )
                .into_bytes(),
            );
        }
        self.contents = self
            .contents
            .into_iter()
            .map(|(relative, bytes)| Ok((resource_path(output, &relative)?, bytes)))
            .collect::<Result<_, String>>()?;

        // When winappsdk_output has taken over the shared wheel hook and
        // MANIFEST.in, relinquish ownership in this manifest without removing
        // the newly written files on disk.
        if !owns_wheel_hook {
            self.manifest
                .files
                .remove(&resource_path(output, WHEEL_HOOK)?);
            self.manifest
                .files
                .remove(&resource_path(output, "MANIFEST.in")?);
        }

        for relative in allowed_files(output, &self.manifest.configuration, owns_wheel_hook)? {
            inspect_owned_path(output, &relative)?;
            let path = output.join(&relative);
            match fs::symlink_metadata(&path) {
                Ok(_) => {
                    let bytes = read_input(&path, MAX_DLL_SIZE)?;
                    if self.manifest.files.get(&relative) != Some(&digest(&bytes)) {
                        return Err(format!(
                            "Refusing to overwrite native component DLL destination `{relative}` \
                             created or modified by another generator"
                        ));
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("Cannot inspect {}: {error}", path.display())),
            }
        }

        for relative in self.manifest.files.keys() {
            if !self.contents.contains_key(relative) {
                let path = output.join(relative);
                match fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(format!("Cannot remove {}: {error}", path.display())),
                }
            }
        }

        for (relative, bytes) in &self.contents {
            let path = output.join(relative);
            super::ensure_safe_generated_destination(output, &path)?;
            fs::write(&path, bytes)
                .map_err(|error| format!("Cannot write {}: {error}", path.display()))?;
        }

        self.manifest.files = self
            .contents
            .iter()
            .map(|(path, bytes)| (path.clone(), digest(bytes)))
            .collect();
        let path = output.join(MANIFEST);
        super::ensure_safe_generated_destination(output, &path)?;
        super::write_file(
            &path,
            &format!(
                "{}\n",
                serde_json::to_string_pretty(&self.manifest)
                    .map_err(|error| format!("Cannot serialize native DLL manifest: {error}"))?
            ),
        )?;
        wire_root_init(output)?;
        Ok(())
    }
}

fn wire_root_init(output: &Path) -> Result<(), String> {
    let layout = super::python_output_layout(output)?;
    let init_path = layout.package_root().join("__init__.py");
    if !init_path.is_file() {
        return Ok(());
    }
    let existing = fs::read_to_string(&init_path)
        .map_err(|error| format!("Failed to read {}: {error}", init_path.display()))?;
    let mut lines: Vec<String> = existing
        .lines()
        .filter(|line| !line.ends_with(ROOT_MARKER))
        .map(str::to_string)
        .collect();
    let insert_at = lines
        .iter()
        .position(|line| line.starts_with("from importlib import "))
        .map_or(1.min(lines.len()), |index| index + 1);
    lines.insert(
        insert_at,
        format!("_import_module(\"._native_dlls\", __name__).register_native_dlls(){ROOT_MARKER}"),
    );
    super::write_file(&init_path, &format!("{}\n", lines.join("\n")))
}

fn python_registrar() -> String {
    format!(
        "{}\
\"\"\"Generated native component DLL verification and registration.\"\"\"
from __future__ import annotations

import hashlib
import json
from pathlib import Path
import sys
import sysconfig
import threading

import dynwinrt

_registered_dir: Path | None = None
_register_lock = threading.Lock()


def _package_root() -> Path:
    root = Path(__file__).resolve().parent
    if (root / '{CONFIG}').is_file():
        return root
    meipass = getattr(sys, '_MEIPASS', None)
    if meipass is not None:
        candidate = Path(meipass) / (__package__ or root.name)
        if (candidate / '{CONFIG}').is_file():
            return candidate
    return root


def register_native_dlls() -> Path:
    global _registered_dir
    cached = _registered_dir
    if cached is not None:
        return cached
    with _register_lock:
        cached = _registered_dir
        if cached is not None:
            return cached
        root = _package_root()
        config_path = root / '{CONFIG}'
        config = json.loads(config_path.read_text(encoding='utf-8'))
        if config.get('schema_version') != 1:
            raise ValueError('Unsupported native component DLL schema_version')
        platform = sysconfig.get_platform().lower().replace('_', '-')
        architecture = {{'win-amd64': 'x64', 'win-arm64': 'arm64'}}.get(platform)
        if architecture is None:
            raise RuntimeError(
                f'Unsupported Python platform {{platform!r}} for bundled native DLLs; '
                'use Windows x64 or ARM64 Python.'
            )
        arch_dlls = config.get('dlls', {{}}).get(architecture)
        if not isinstance(arch_dlls, dict) or not arch_dlls:
            raise RuntimeError(
                f'Bundled native component DLL configuration has no {{architecture}} DLLs.'
            )
        dll_dir = root / '_native' / 'components' / architecture
        for filename, expected_digest in sorted(arch_dlls.items()):
            dll_path = dll_dir / filename
            try:
                data = dll_path.read_bytes()
            except FileNotFoundError as error:
                raise FileNotFoundError(
                    f'Bundled native component DLL is missing: {{dll_path}}. '
                    'Reinstall the complete generated bindings package.'
                ) from error
            actual_digest = hashlib.sha256(data).hexdigest()
            if actual_digest != expected_digest:
                raise ValueError(
                    f'Bundled native component DLL digest mismatch: {{dll_path}}. '
                    'Reinstall the complete generated bindings package.'
                )
        dynwinrt.add_component_dll_directory(dll_dir)
        _registered_dir = dll_dir
        return dll_dir
",
        super::GENERATED_PYTHON_HEADER
    )
}
