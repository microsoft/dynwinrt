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

use crate::output_tx::OutputView;

pub(crate) const MANIFEST: &str = ".dynwinrt-native-dlls.json";
const CONFIG: &str = "_native_dlls.json";
const ROOT_MARKER: &str = " # dynwinrt: native component DLL registration";
const JS_MARKER: &str = " // dynwinrt: native component DLL registration";
const MAX_DLL_SIZE: u64 = 128 * 1024 * 1024;
const NPM_VERSION_ENV: &str = "DYNWINRT_CODEGEN_NPM_VERSION";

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    runtime_import: Option<String>,
    configuration: Configuration,
    files: BTreeMap<String, String>,
}

fn manifest_language(manifest: &Manifest) -> &str {
    manifest.language.as_deref().unwrap_or("py")
}

fn producer_version(language: &str) -> Result<String, String> {
    if language != "js" {
        return Ok(env!("CARGO_PKG_VERSION").into());
    }
    let version = match std::env::var(NPM_VERSION_ENV) {
        Ok(version) => version,
        Err(std::env::VarError::NotPresent) => return Ok(env!("CARGO_PKG_VERSION").into()),
        Err(error) => return Err(format!("Invalid npm codegen version: {error}")),
    };
    semver::Version::parse(&version)
        .map_err(|error| format!("Invalid {NPM_VERSION_ENV} {version:?}: {error}"))?;
    Ok(version)
}

fn is_npm_package_name(name: &str) -> bool {
    fn component(name: &str) -> bool {
        !name.is_empty()
            && !name.starts_with(['.', '_'])
            && name.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~')
            })
    }
    if name.len() > 214
        || name.eq_ignore_ascii_case("node_modules")
        || name.eq_ignore_ascii_case("favicon.ico")
    {
        return false;
    }
    if let Some(scoped) = name.strip_prefix('@') {
        scoped
            .split_once('/')
            .is_some_and(|(scope, package)| component(scope) && component(package))
    } else {
        component(name)
    }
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

fn from_inputs(
    paths: Vec<PathBuf>,
    language: &str,
    runtime_import: &str,
) -> Result<Bundle, String> {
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
            generator_version: producer_version(language)?,
            language: (language != "py").then(|| language.to_string()),
            runtime_import: (language != "py").then(|| runtime_import.to_string()),
            configuration,
            files: BTreeMap::new(),
        },
        contents,
    })
}

fn read_output_bytes(
    output: &OutputView<'_>,
    relative: &str,
    limit: u64,
) -> Result<Vec<u8>, String> {
    let display = output.display_path(relative);
    let metadata = output.symlink_metadata(relative).map_err(|error| {
        format!(
            "Cannot inspect native DLL input {}: {error}",
            display.display()
        )
    })?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > limit {
        return Err(format!(
            "Native DLL input {} must be a nonempty file no larger than {limit} bytes",
            display.display()
        ));
    }
    let bytes = output.read(relative).map_err(|error| {
        format!(
            "Cannot read native DLL input {}: {error}",
            display.display()
        )
    })?;
    if bytes.is_empty() || bytes.len() as u64 > limit {
        return Err(format!(
            "Native DLL input changed size: {}",
            display.display()
        ));
    }
    Ok(bytes)
}

fn resource_path(
    output: &OutputView<'_>,
    language: &str,
    relative: &str,
) -> Result<String, String> {
    if language != "py" {
        return Ok(relative.into());
    }
    let layout = super::python_output_layout_view(output)?;
    Ok(format!("src/{}/{relative}", layout.import_name))
}

fn allowed_files(
    output: &OutputView<'_>,
    language: &str,
    config: &Configuration,
) -> Result<BTreeSet<String>, String> {
    let mut files = if language == "py" {
        vec![
            CONFIG.to_string(),
            "_native_dlls.py".to_string(),
            "_native_dlls.pyi".to_string(),
        ]
    } else {
        vec![
            CONFIG.to_string(),
            "_native_dlls.cjs".to_string(),
            "_native_dlls.js".to_string(),
        ]
    };
    for (arch, entries) in &config.dlls {
        for filename in entries.keys() {
            files.push(dll_path(arch, filename));
        }
    }
    files
        .into_iter()
        .map(|relative| resource_path(output, language, &relative))
        .collect()
}

fn read_manifest(output: &OutputView<'_>) -> Result<Option<Manifest>, String> {
    let metadata = match output.symlink_metadata(MANIFEST) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "Cannot inspect {}: {error}",
                output.display_path(MANIFEST).display()
            ));
        }
    };
    if super::is_link_or_reparse_point(&metadata) || !metadata.is_file() || metadata.len() > 262144
    {
        return Err(regeneration_error("Invalid native component DLL manifest"));
    }
    let content = output.read(MANIFEST).map_err(|error| {
        format!(
            "Cannot read {}: {error}",
            output.display_path(MANIFEST).display()
        )
    })?;
    let manifest: Manifest = serde_json::from_slice(&content).map_err(|error| {
        regeneration_error(format!("Invalid native component DLL manifest: {error}"))
    })?;
    let language = manifest_language(&manifest);
    let config = &manifest.configuration;
    if manifest.schema_version != 1
        || config.schema_version != 1
        || !matches!(language, "py" | "js")
        || manifest.generator_version != producer_version(language)?
        || (language == "js"
            && manifest
                .runtime_import
                .as_deref()
                .is_none_or(|value| value.trim().is_empty()))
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
    let mut allowed = allowed_files(output, language, config)?;
    if language == "py" {
        // Tolerate legacy setuptools build-hook files recorded by older manifests
        // so regeneration cleanly removes them when rewriting the bundle.
        allowed.insert("MANIFEST.in".into());
        allowed.insert("src/_dynwinrt_build/wheel.py".into());
    }
    let mapped = |path: &str| resource_path(output, language, path);
    let has_required_registrar = if language == "py" {
        mapped("_native_dlls.py").is_ok_and(|path| manifest.files.contains_key(&path))
    } else {
        manifest.files.contains_key("_native_dlls.cjs")
            ^ manifest.files.contains_key("_native_dlls.js")
    };
    if manifest
        .files
        .iter()
        .any(|(path, hash)| !allowed.contains(path) || !valid_hash(hash))
        || !mapped(CONFIG).is_ok_and(|path| manifest.files.contains_key(&path))
        || !has_required_registrar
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

pub(crate) fn python_platform_tags(output: &OutputView<'_>) -> Result<Vec<String>, String> {
    let Some(manifest) = read_manifest(output)? else {
        return Ok(Vec::new());
    };
    Ok(manifest
        .configuration
        .dlls
        .keys()
        .map(|arch| {
            if arch == "x64" {
                "win_amd64".to_string()
            } else {
                "win_arm64".to_string()
            }
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect())
}

fn inspect_owned_path(output: &OutputView<'_>, relative: &str) -> Result<(), String> {
    let mut current = PathBuf::new();
    for component in Path::new(relative).components() {
        if !matches!(component, std::path::Component::Normal(_)) {
            return Err(regeneration_error(
                "Invalid native component DLL resource path",
            ));
        }
        current.push(component);
        match output.symlink_metadata(&current) {
            Ok(metadata) if super::is_link_or_reparse_point(&metadata) => {
                return Err(regeneration_error(format!(
                    "Native component DLL resource is linked: {}",
                    output.display_path(&current).display()
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "Cannot inspect {}: {error}",
                    output.display_path(&current).display()
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn relocate_python_package(
    output: &OutputView<'_>,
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
    output.write_str(
        MANIFEST,
        &format!(
            "{}\n",
            serde_json::to_string_pretty(&manifest)
                .map_err(|error| format!("Cannot serialize native DLL manifest: {error}"))?
        ),
    )?;
    Ok(())
}

pub(crate) fn prepare(
    output: &OutputView<'_>,
    language: &str,
    runtime_import: &str,
    inputs: Option<Vec<PathBuf>>,
) -> Result<Option<Bundle>, String> {
    let existing = read_manifest(output)?;
    if language == "py"
        && (inputs.is_some() || existing.is_some())
        && super::python_output_layout_view(output)?.import_name == "_dynwinrt_build"
    {
        return Err("Python native DLL output name `_dynwinrt_build` conflicts with the build-only helper; choose a different --output leaf name".into());
    }
    if existing.is_none()
        && inputs.is_none()
        && [
            CONFIG,
            "_native_dlls.py",
            "_native_dlls.cjs",
            "_native_dlls.js",
            "_native/components",
        ]
        .iter()
        .map(|name| resource_path(output, language, name))
        .collect::<Result<Vec<_>, _>>()?
        .iter()
        .any(|name| output.exists(name))
    {
        return Err(regeneration_error(
            "Native component DLL bundle artifacts have no ownership manifest",
        ));
    }

    let mut retained = BTreeMap::new();
    if let Some(manifest) = &existing {
        let existing_language = manifest_language(manifest);
        if existing_language != language
            || (language == "js" && manifest.runtime_import.as_deref() != Some(runtime_import))
        {
            return Err(regeneration_error(
                "Conflicting native component DLL language/runtime import",
            ));
        }
        let prefix = if language == "py" {
            Some(format!(
                "src/{}/",
                super::python_output_layout_view(output)?.import_name
            ))
        } else {
            None
        };
        for (relative, hash) in &manifest.files {
            inspect_owned_path(output, relative)?;
            let bytes = read_output_bytes(output, relative, MAX_DLL_SIZE)?;
            if digest(&bytes) != *hash {
                return Err(regeneration_error(format!(
                    "Native component DLL generated resource was modified: {}",
                    output.display_path(relative).display()
                )));
            }
            if relative.ends_with(".dll") {
                let logical = if let Some(prefix) = &prefix {
                    relative
                        .strip_prefix(prefix)
                        .ok_or("Invalid Python native DLL resource prefix")?
                        .to_string()
                } else {
                    relative.clone()
                };
                retained.insert(logical, bytes);
            }
        }
    }

    let mut bundle = if let Some(inputs) = inputs {
        let requested = from_inputs(inputs, language, runtime_import)?;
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

    let reservations = allowed_files(output, language, &bundle.manifest.configuration)?;
    let prior = read_manifest(output)?;
    for relative in reservations {
        inspect_owned_path(output, &relative)?;
        if output.exists(&relative)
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

pub(crate) fn owned_files(output: &OutputView<'_>) -> Result<Vec<PathBuf>, String> {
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

pub(crate) fn owns(output: &OutputView<'_>, relative: &Path) -> Result<bool, String> {
    Ok(owned_files(output)?.iter().any(|path| path == relative))
}

impl Bundle {
    pub(crate) fn architectures(&self) -> BTreeSet<String> {
        self.manifest.configuration.dlls.keys().cloned().collect()
    }

    pub(crate) fn write(mut self, output: &OutputView<'_>, pyi: bool) -> Result<(), String> {
        let language = manifest_language(&self.manifest).to_string();
        self.contents.insert(
            CONFIG.into(),
            format!(
                "{}\n",
                serde_json::to_string_pretty(&self.manifest.configuration)
                    .map_err(|error| format!("Cannot serialize native DLL config: {error}"))?
            )
            .into_bytes(),
        );
        if language == "py" {
            self.contents
                .insert("_native_dlls.py".into(), python_registrar().into_bytes());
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
        } else {
            let runtime_import = self
                .manifest
                .runtime_import
                .as_deref()
                .unwrap_or("@microsoft/dynwinrt");
            if package_uses_esm(output) {
                self.contents.insert(
                    "_native_dlls.js".into(),
                    javascript_esm_registrar(runtime_import, &self.manifest.configuration)?
                        .into_bytes(),
                );
            } else {
                self.contents.insert(
                    "_native_dlls.cjs".into(),
                    javascript_registrar(runtime_import)?.into_bytes(),
                );
            }
        }
        self.contents = self
            .contents
            .into_iter()
            .map(|(relative, bytes)| Ok((resource_path(output, &language, &relative)?, bytes)))
            .collect::<Result<_, String>>()?;

        for relative in allowed_files(output, &language, &self.manifest.configuration)? {
            inspect_owned_path(output, &relative)?;
            match output.symlink_metadata(&relative) {
                Ok(_) => {
                    let bytes = read_output_bytes(output, &relative, MAX_DLL_SIZE)?;
                    if self.manifest.files.get(&relative) != Some(&digest(&bytes)) {
                        return Err(format!(
                            "Refusing to overwrite native component DLL destination `{relative}` \
                             created or modified by another generator"
                        ));
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(format!(
                        "Cannot inspect {}: {error}",
                        output.display_path(&relative).display()
                    ));
                }
            }
        }

        let mut removed_legacy_wheel_hook = false;
        for relative in self.manifest.files.keys() {
            if !self.contents.contains_key(relative) {
                output.remove_file(relative)?;
                if relative == "src/_dynwinrt_build/wheel.py" {
                    removed_legacy_wheel_hook = true;
                }
            }
        }
        if removed_legacy_wheel_hook {
            let _ = output.remove_dir_if_empty("src/_dynwinrt_build");
        }

        for (relative, bytes) in &self.contents {
            output.ensure_safe_destination(relative)?;
            output.write_bytes(relative, bytes)?;
        }

        self.manifest.files = self
            .contents
            .iter()
            .map(|(path, bytes)| (path.clone(), digest(bytes)))
            .collect();
        output.ensure_safe_destination(MANIFEST)?;
        output.write_str(
            MANIFEST,
            &format!(
                "{}\n",
                serde_json::to_string_pretty(&self.manifest)
                    .map_err(|error| format!("Cannot serialize native DLL manifest: {error}"))?
            ),
        )?;
        if language == "py" {
            wire_root_init(output)?;
        } else {
            wire_javascript(output, Path::new(""))?;
            decorate_javascript_package(output, &self.manifest)?;
        }
        Ok(())
    }
}

fn wire_root_init(output: &OutputView<'_>) -> Result<(), String> {
    let layout = super::python_output_layout_view(output)?;
    let init_rel = layout.package_prefix().join("__init__.py");
    if !output.is_file(&init_rel) {
        return Ok(());
    }
    let existing = output.read_to_string(&init_rel).map_err(|error| {
        format!(
            "Failed to read {}: {error}",
            output.display_path(&init_rel).display()
        )
    })?;
    let mut lines: Vec<String> = existing
        .lines()
        .filter(|line| !line.ends_with(ROOT_MARKER))
        .map(str::to_string)
        .collect();
    let insert_at = lines
        .iter()
        .position(|line| line.trim() == "_check_runtime_contract()")
        .or_else(|| {
            lines
                .iter()
                .position(|line| line.starts_with("from importlib import "))
        })
        .map_or(1.min(lines.len()), |index| index + 1);
    lines.insert(
        insert_at,
        format!("_import_module(\"._native_dlls\", __name__).register_native_dlls(){ROOT_MARKER}"),
    );
    output.write_str(&init_rel, &format!("{}\n", lines.join("\n")))?;
    Ok(())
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

fn javascript_registrar(runtime_import: &str) -> Result<String, String> {
    let import = serde_json::to_string(runtime_import)
        .map_err(|error| format!("Invalid runtime import: {error}"))?;
    Ok(format!(
        "// Generated by dynwinrt-codegen - do not edit\n\
         'use strict';\n\
         const {{ createHash }} = require('node:crypto');\n\
         const fs = require('node:fs');\n\
         const {{ createRequire }} = require('node:module');\n\
         const {{ join }} = require('node:path');\n\
         const runtime = require({import});\n\
         const config = require('./{CONFIG}');\n\
         \n\
         let cachedRealFs = null;\n\
         let registeredDir = null;\n\
         \n\
         function getRealFs() {{\n\
           if (cachedRealFs) return cachedRealFs;\n\
           if (process.versions && process.versions.electron && typeof __filename === 'string') {{\n\
             try {{\n\
               cachedRealFs = createRequire(__filename)('original-fs');\n\
               return cachedRealFs;\n\
             }} catch {{}}\n\
           }}\n\
           cachedRealFs = fs;\n\
           return cachedRealFs;\n\
         }}\n\
         \n\
         function findAsarUnpackedPath(targetPath) {{\n\
           if (typeof targetPath !== 'string') return null;\n\
           const stat = getRealFs().statSync;\n\
           const pattern = /(^|[\\\\/])([^\\\\/]+\\.asar)(?=[\\\\/]|$)/gi;\n\
           let match;\n\
           while ((match = pattern.exec(targetPath)) !== null) {{\n\
             const end = match.index + match[1].length + match[2].length;\n\
             const archivePath = targetPath.slice(0, end);\n\
             try {{\n\
               if (stat(archivePath).isFile()) {{\n\
                 return archivePath + '.unpacked' + targetPath.slice(end);\n\
               }}\n\
             }} catch {{}}\n\
           }}\n\
           return null;\n\
         }}\n\
         \n\
         function resolveComponentDir(baseDir, arch) {{\n\
           const rawDir = join(baseDir, '_native', 'components', arch);\n\
           const unpackedDir = findAsarUnpackedPath(rawDir);\n\
           if (!unpackedDir) return rawDir;\n\
           try {{\n\
             if (fs.statSync(unpackedDir).isDirectory()) return unpackedDir;\n\
           }} catch {{}}\n\
           throw new Error(\n\
             `Bundled native component DLLs cannot be loaded from inside an Electron ASAR archive (${{rawDir}}). ` +\n\
               `Configure asarUnpack (for example \"**/_native/components/**/*.dll\") so the unpacked directory exists at ${{unpackedDir}}.`,\n\
           );\n\
         }}\n\
         \n\
         function registerNativeDlls() {{\n\
           if (registeredDir !== null) return registeredDir;\n\
           if (!config || config.schema_version !== 1 || !config.dlls || typeof config.dlls !== 'object') {{\n\
             throw new Error('Unsupported native component DLL schema_version');\n\
           }}\n\
           if (process.platform !== 'win32' || !['x64', 'arm64'].includes(process.arch)) {{\n\
             throw new Error(\n\
               `Unsupported Node platform ${{process.platform}}/${{process.arch}} for bundled native DLLs; use Windows x64 or ARM64 Node.js.`,\n\
             );\n\
           }}\n\
           const archDlls = config.dlls[process.arch];\n\
           if (!archDlls || typeof archDlls !== 'object' || !Object.keys(archDlls).length) {{\n\
             throw new Error(`Bundled native component DLL configuration has no ${{process.arch}} DLLs.`);\n\
           }}\n\
           if (typeof runtime.addComponentDllDirectory !== 'function') {{\n\
             throw new TypeError(\n\
               'Bundled native component DLL registration requires a matching @microsoft/dynwinrt runtime with addComponentDllDirectory().',\n\
             );\n\
           }}\n\
           const baseDir = __dirname;\n\
           const dllDir = resolveComponentDir(baseDir, process.arch);\n\
           for (const filename of Object.keys(archDlls).sort()) {{\n\
             const expectedDigest = archDlls[filename];\n\
             const dllPath = join(dllDir, filename);\n\
             let bytes;\n\
             try {{\n\
               bytes = fs.readFileSync(dllPath);\n\
             }} catch (error) {{\n\
               if (error && error.code === 'ENOENT') {{\n\
                 throw new Error(\n\
                   `Bundled native component DLL is missing: ${{dllPath}}. Reinstall the complete generated bindings package. ` +\n\
                     `If you bundled this generated package with a JS bundler (esbuild/Vite/Rollup/webpack), externalize the ` +\n\
                     `generated package (required for Node ESM bundles), or for Node CJS bundles copy its _native/ directory ` +\n\
                     `next to the emitted bundle (${{baseDir}}).`,\n\
                   {{ cause: error }},\n\
                 );\n\
               }}\n\
               throw error;\n\
             }}\n\
             const actualDigest = createHash('sha256').update(bytes).digest('hex');\n\
             if (actualDigest !== expectedDigest) {{\n\
               throw new Error(\n\
                 `Bundled native component DLL digest mismatch: ${{dllPath}}. Reinstall the complete generated bindings package.`,\n\
               );\n\
             }}\n\
           }}\n\
           runtime.addComponentDllDirectory(dllDir);\n\
           registeredDir = dllDir;\n\
           return dllDir;\n\
         }}\n\
         \n\
         registerNativeDlls();\n\
         module.exports.registerNativeDlls = registerNativeDlls;\n"
    ))
}

fn javascript_esm_registrar(
    runtime_import: &str,
    configuration: &Configuration,
) -> Result<String, String> {
    let import = serde_json::to_string(runtime_import)
        .map_err(|error| format!("Invalid runtime import: {error}"))?;
    let config_json = serde_json::to_string(configuration)
        .map_err(|error| format!("Cannot serialize native DLL config: {error}"))?;
    Ok(format!(
        "// Generated by dynwinrt-codegen - do not edit\n\
         import {{ createHash }} from 'node:crypto';\n\
         import fs from 'node:fs';\n\
         import {{ createRequire }} from 'node:module';\n\
         import {{ dirname, join }} from 'node:path';\n\
         import {{ fileURLToPath }} from 'node:url';\n\
         import * as runtime from {import};\n\
         \n\
         const __filename = fileURLToPath(import.meta.url);\n\
         const __dirname = dirname(__filename);\n\
         const config = {config_json};\n\
         const addComponentDllDirectory = runtime.addComponentDllDirectory ?? runtime.default?.addComponentDllDirectory;\n\
         \n\
         let cachedRealFs = null;\n\
         let registeredDir = null;\n\
         \n\
         function getRealFs() {{\n\
           if (cachedRealFs) return cachedRealFs;\n\
           if (process.versions && process.versions.electron && typeof __filename === 'string') {{\n\
             try {{\n\
               cachedRealFs = createRequire(__filename)('original-fs');\n\
               return cachedRealFs;\n\
             }} catch {{}}\n\
           }}\n\
           cachedRealFs = fs;\n\
           return cachedRealFs;\n\
         }}\n\
         \n\
         function findAsarUnpackedPath(targetPath) {{\n\
           if (typeof targetPath !== 'string') return null;\n\
           const stat = getRealFs().statSync;\n\
           const pattern = /(^|[\\\\/])([^\\\\/]+\\.asar)(?=[\\\\/]|$)/gi;\n\
           let match;\n\
           while ((match = pattern.exec(targetPath)) !== null) {{\n\
             const end = match.index + match[1].length + match[2].length;\n\
             const archivePath = targetPath.slice(0, end);\n\
             try {{\n\
               if (stat(archivePath).isFile()) {{\n\
                 return archivePath + '.unpacked' + targetPath.slice(end);\n\
               }}\n\
             }} catch {{}}\n\
           }}\n\
           return null;\n\
         }}\n\
         \n\
         function resolveComponentDir(baseDir, arch) {{\n\
           const rawDir = join(baseDir, '_native', 'components', arch);\n\
           const unpackedDir = findAsarUnpackedPath(rawDir);\n\
           if (!unpackedDir) return rawDir;\n\
           try {{\n\
             if (fs.statSync(unpackedDir).isDirectory()) return unpackedDir;\n\
           }} catch {{}}\n\
           throw new Error(\n\
             `Bundled native component DLLs cannot be loaded from inside an Electron ASAR archive (${{rawDir}}). ` +\n\
               `Configure asarUnpack (for example \"**/_native/components/**/*.dll\") so the unpacked directory exists at ${{unpackedDir}}.`,\n\
           );\n\
         }}\n\
         \n\
         function registerNativeDlls() {{\n\
           if (registeredDir !== null) return registeredDir;\n\
           if (!config || config.schema_version !== 1 || !config.dlls || typeof config.dlls !== 'object') {{\n\
             throw new Error('Unsupported native component DLL schema_version');\n\
           }}\n\
           if (process.platform !== 'win32' || !['x64', 'arm64'].includes(process.arch)) {{\n\
             throw new Error(\n\
               `Unsupported Node platform ${{process.platform}}/${{process.arch}} for bundled native DLLs; use Windows x64 or ARM64 Node.js.`,\n\
             );\n\
           }}\n\
           const archDlls = config.dlls[process.arch];\n\
           if (!archDlls || typeof archDlls !== 'object' || !Object.keys(archDlls).length) {{\n\
             throw new Error(`Bundled native component DLL configuration has no ${{process.arch}} DLLs.`);\n\
           }}\n\
           if (typeof addComponentDllDirectory !== 'function') {{\n\
             throw new TypeError(\n\
               'Bundled native component DLL registration requires a matching @microsoft/dynwinrt runtime with addComponentDllDirectory().',\n\
             );\n\
           }}\n\
           const baseDir = __dirname;\n\
           const dllDir = resolveComponentDir(baseDir, process.arch);\n\
           for (const filename of Object.keys(archDlls).sort()) {{\n\
             const expectedDigest = archDlls[filename];\n\
             const dllPath = join(dllDir, filename);\n\
             let bytes;\n\
             try {{\n\
               bytes = fs.readFileSync(dllPath);\n\
             }} catch (error) {{\n\
               if (error && error.code === 'ENOENT') {{\n\
                 throw new Error(\n\
                   `Bundled native component DLL is missing: ${{dllPath}}. Reinstall the complete generated bindings package. ` +\n\
                     `If you bundled this generated package with a JS bundler (esbuild/Vite/Rollup/webpack), copy its _native/ ` +\n\
                     `directory next to the emitted bundle (${{baseDir}}) or externalize the generated package.`,\n\
                   {{ cause: error }},\n\
                 );\n\
               }}\n\
               throw error;\n\
             }}\n\
             const actualDigest = createHash('sha256').update(bytes).digest('hex');\n\
             if (actualDigest !== expectedDigest) {{\n\
               throw new Error(\n\
                 `Bundled native component DLL digest mismatch: ${{dllPath}}. Reinstall the complete generated bindings package.`,\n\
               );\n\
             }}\n\
           }}\n\
           addComponentDllDirectory(dllDir);\n\
           registeredDir = dllDir;\n\
           return dllDir;\n\
         }}\n\
         \n\
         registerNativeDlls();\n\
         export {{ registerNativeDlls }};\n"
    ))
}

fn javascript_registration_with_mode(relative: &Path, text: &str, esm_js: bool) -> String {
    let extension = relative
        .extension()
        .and_then(|extension| extension.to_str());
    if !matches!(extension, Some("js" | "mjs"))
        || !text.starts_with("// Generated by dynwinrt-codegen")
    {
        return text.into();
    }
    let depth = relative
        .parent()
        .map_or(0, |parent| parent.components().count());
    let import = if depth == 0 {
        "./".into()
    } else {
        "../".repeat(depth)
    };
    let use_import = extension == Some("mjs") || (esm_js && extension == Some("js"));
    let target_file = if esm_js {
        "_native_dlls.js"
    } else {
        "_native_dlls.cjs"
    };
    let hook = if use_import {
        format!("import '{import}{target_file}';{JS_MARKER}")
    } else {
        format!("require('{import}{target_file}');{JS_MARKER}")
    };
    let mut lines = text
        .lines()
        .filter(|line| !line.ends_with(JS_MARKER))
        .map(str::to_string)
        .collect::<Vec<_>>();
    let offset = if lines.get(1).is_some_and(|line| {
        matches!(
            line.trim(),
            "'use strict';" | "\"use strict\";" | "'use strict'"
        )
    }) {
        2
    } else {
        1
    };
    lines.insert(offset, hook);
    format!("{}\n", lines.join("\n"))
}

fn package_uses_esm(output: &OutputView<'_>) -> bool {
    output
        .read_to_string("package.json")
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .is_some_and(|pkg| pkg.get("type").and_then(|v| v.as_str()) == Some("module"))
}

fn wire_javascript(output: &OutputView<'_>, current: &Path) -> Result<(), String> {
    wire_javascript_with_mode(output, current, package_uses_esm(output))
}

fn wire_javascript_with_mode(
    output: &OutputView<'_>,
    current: &Path,
    esm_js: bool,
) -> Result<(), String> {
    let entries = output.read_dir(current).map_err(|error| {
        format!(
            "Cannot inspect {}: {error}",
            output.display_path(current).display()
        )
    })?;
    let at_root = current.as_os_str().is_empty();
    for entry in entries {
        if entry.is_link {
            continue;
        }
        if entry.is_dir {
            let name = entry.file_name.to_string_lossy();
            let is_top_level_domain = at_root
                && ((name == "com" && output.is_file("com/.dynwinrt-com-manifest.json"))
                    || (name == "win32" && output.is_file("win32/.dynwinrt-win32-manifest.json"))
                    || name == "_native");
            if !name.starts_with('.') && name != "node_modules" && !is_top_level_domain {
                wire_javascript_with_mode(output, &entry.relative_path, esm_js)?;
            }
            continue;
        }
        let extension = entry
            .relative_path
            .extension()
            .and_then(|extension| extension.to_str());
        if !matches!(extension, Some("js" | "mjs")) {
            continue;
        }
        if at_root
            && matches!(
                entry.file_name.to_str(),
                Some("_winappsdk.js" | "_native_dlls.js")
            )
        {
            continue;
        }
        let text = output
            .read_to_string(&entry.relative_path)
            .map_err(|error| {
                format!(
                    "Cannot read {}: {error}",
                    output.display_path(&entry.relative_path).display()
                )
            })?;
        if !text.starts_with("// Generated by dynwinrt-codegen") {
            continue;
        }
        let registered = javascript_registration_with_mode(&entry.relative_path, &text, esm_js);
        if registered != text {
            output.write_str(&entry.relative_path, &registered)?;
        }
    }
    Ok(())
}

fn decorate_javascript_package(output: &OutputView<'_>, manifest: &Manifest) -> Result<(), String> {
    if !output.is_file("package.json") {
        return Ok(());
    }
    let bytes = output.read("package.json").map_err(|error| {
        format!(
            "Cannot read {}: {error}",
            output.display_path("package.json").display()
        )
    })?;
    let mut package: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("Invalid generated package.json: {error}"))?;
    package["version"] = manifest.generator_version.clone().into();
    let registrar = if package.get("type").and_then(|v| v.as_str()) == Some("module") {
        "./_native_dlls.js"
    } else {
        "./_native_dlls.cjs"
    };
    super::winappsdk_output::mark_javascript_side_effect(output, &mut package, registrar);
    package["os"] = serde_json::json!(["win32"]);

    let bundle_cpus: BTreeSet<String> = manifest.configuration.dlls.keys().cloned().collect();
    let merged_cpus: Vec<String> = if let Some(existing) = package["cpu"].as_array() {
        let existing_set: BTreeSet<String> = existing
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect();
        existing_set.intersection(&bundle_cpus).cloned().collect()
    } else {
        bundle_cpus.into_iter().collect()
    };
    package["cpu"] = serde_json::json!(merged_cpus);

    if let Some(runtime_import) = manifest.runtime_import.as_deref()
        && is_npm_package_name(runtime_import)
    {
        package["peerDependencies"][runtime_import] = manifest.generator_version.clone().into();
    }

    let mut files: Vec<String> = package["files"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_else(|| {
            vec![
                "**/*.js".into(),
                "**/*.mjs".into(),
                "**/*.cjs".into(),
                "**/*.d.ts".into(),
            ]
        });
    for entry in [CONFIG, "_native/components"] {
        if !files.iter().any(|existing| existing == entry) {
            files.push(entry.into());
        }
    }
    package["files"] = serde_json::json!(files);

    output.write_str(
        "package.json",
        &format!(
            "{}\n",
            serde_json::to_string_pretty(&super::winappsdk_output::TypesFirst(&package))
                .map_err(|error| format!("Cannot serialize package.json: {error}"))?
        ),
    )?;
    Ok(())
}
