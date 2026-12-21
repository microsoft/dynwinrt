// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Optional, transaction-owned Bootstrap resources. No native input is executed.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use object::{Object, ObjectSection};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::output_tx::OutputView;

pub(crate) const MANIFEST: &str = ".dynwinrt-winappsdk.json";
const CONFIG: &str = "_winappsdk.json";
const DLL_NAME: &str = "Microsoft.WindowsAppRuntime.Bootstrap.dll";
const NOTICE: &str = "_native/winappsdk/NOTICE.txt";
const LICENSE: &str = "_native/winappsdk/LICENSE.txt";
const JS_MARKER: &str = " // dynwinrt: Windows App SDK configuration";
const MAX_DLL_SIZE: u64 = 64 * 1024 * 1024;
const NPM_VERSION_ENV: &str = "DYNWINRT_CODEGEN_NPM_VERSION";

const NOTICE_TEXT: &str = "\
Microsoft Windows App SDK Bootstrap redistributable

The DLLs in this directory were copied unchanged from inputs selected by this
application package's producer. They are NOT licensed under dynwinrt's MIT
license. The Microsoft Software License Terms supplied with the original
Windows App SDK NuGet package govern them.

Redistribution is permitted only in applications satisfying those terms,
including significant primary application functionality and protective
distributor/end-user terms. This bundle does not grant standalone SDK
distribution rights. The application producer must preserve and provide the
applicable SDK license and notices when redistributing their application.
If LICENSE.txt is present, it is an unmodified copy found beside the supplied
inputs or in their standard NuGet package. Otherwise obtain the terms from
the same SDK package used to restore the inputs before distribution.

The Bootstrap DLL is not the complete Windows App Runtime. Deploy the matching
Windows App Runtime separately for framework-dependent applications.
https://learn.microsoft.com/windows/apps/windows-app-sdk/deploy-unpackaged-apps
";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Configuration {
    schema_version: u32,
    major: u16,
    minor: u16,
    dlls: BTreeMap<String, String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    generator_version: String,
    language: String,
    runtime_import: String,
    configuration: Configuration,
    files: BTreeMap<String, String>,
}

pub(crate) struct Bundle {
    manifest: Manifest,
    contents: BTreeMap<String, Vec<u8>>,
}

pub(crate) struct Inputs {
    major: u16,
    minor: u16,
    dll_paths: Vec<PathBuf>,
}

fn regeneration_error(reason: impl std::fmt::Display) -> String {
    format!(
        "{reason}. Clean the dedicated output directory and regenerate the complete bindings \
         package with matching Windows App SDK inputs. Existing output has not been changed."
    )
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn producer_version(language: &str) -> Result<String, String> {
    if language != "js" {
        return Ok(env!("CARGO_PKG_VERSION").into());
    }
    // npm releases stamp their package.json after compiling the native executable.
    let version = match std::env::var(NPM_VERSION_ENV) {
        Ok(version) => version,
        Err(std::env::VarError::NotPresent) => return Ok(env!("CARGO_PKG_VERSION").into()),
        Err(error) => return Err(format!("Invalid npm codegen version: {error}")),
    };
    semver::Version::parse(&version)
        .map_err(|error| format!("Invalid {NPM_VERSION_ENV} {version:?}: {error}"))?;
    Ok(version)
}

fn dll_path(architecture: &str) -> String {
    format!("_native/winappsdk/{architecture}/{DLL_NAME}")
}

pub(crate) fn parse_inputs(
    version: Option<&str>,
    paths: &[String],
) -> Result<Option<Inputs>, String> {
    let version = match (version, paths.is_empty()) {
        (None, true) => return Ok(None),
        (Some(version), false) => version,
        _ => {
            return Err(
                "--winappsdk-version and --winappsdk-bootstrap-path must be supplied together"
                    .into(),
            );
        }
    };
    let components = version.split('.').collect::<Vec<_>>();
    if components.len() != 2
        || components.iter().any(|part| {
            part.is_empty()
                || !part.bytes().all(|byte| byte.is_ascii_digit())
                || (part.len() > 1 && part.starts_with('0'))
                || part.parse::<u16>().is_err()
        })
    {
        return Err(
            "--winappsdk-version requires a stable product MAJOR.MINOR (each 0..65535), \
             not a NuGet servicing version or a preview/experimental channel"
                .into(),
        );
    }
    if paths
        .iter()
        .any(|path| path.trim().is_empty() || path.contains('\0'))
    {
        return Err(
            "Each --winappsdk-bootstrap-path must be a nonempty file or directory path without NUL"
                .into(),
        );
    }
    Ok(Some(Inputs {
        major: components[0].parse().unwrap(),
        minor: components[1].parse().unwrap(),
        dll_paths: paths.iter().map(PathBuf::from).collect(),
    }))
}

fn read_input(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    let metadata = fs::metadata(path)
        .map_err(|error| format!("Cannot inspect Bootstrap input {}: {error}", path.display()))?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > limit {
        return Err(format!(
            "Bootstrap input {} must be a nonempty file no larger than {limit} bytes",
            path.display()
        ));
    }
    let bytes = fs::read(path)
        .map_err(|error| format!("Cannot read Bootstrap input {}: {error}", path.display()))?;
    if bytes.is_empty() || bytes.len() as u64 > limit {
        return Err(format!("Bootstrap input changed size: {}", path.display()));
    }
    Ok(bytes)
}

enum BootstrapArchitecture {
    Supported(&'static str),
    Unsupported(u16),
}

fn validate_pe(bytes: &[u8]) -> Result<BootstrapArchitecture, String> {
    let file =
        object::File::parse(bytes).map_err(|error| format!("Invalid Bootstrap PE: {error}"))?;
    if file.format() != object::BinaryFormat::Pe {
        return Err("Bootstrap input must be a PE DLL, not an object file or executable".into());
    }
    let characteristics = match file.flags() {
        object::FileFlags::Coff { characteristics } => characteristics,
        _ => return Err("Bootstrap input has no PE characteristics".into()),
    };
    if characteristics & object::pe::IMAGE_FILE_DLL == 0 {
        return Err("Bootstrap PE input is not marked as a DLL".into());
    }
    let offset = bytes
        .get(0x3c..0x40)
        .map(|value| u32::from_le_bytes(value.try_into().unwrap()) as usize)
        .ok_or("Truncated Bootstrap DOS header")?;
    let machine_start = offset.checked_add(4).ok_or("Invalid Bootstrap PE offset")?;
    let machine_end = offset.checked_add(6).ok_or("Invalid Bootstrap PE offset")?;
    let machine = bytes
        .get(machine_start..machine_end)
        .map(|value| u16::from_le_bytes(value.try_into().unwrap()))
        .ok_or("Truncated Bootstrap PE header")?;
    for section in file.sections() {
        section
            .data()
            .map_err(|error| format!("Invalid Bootstrap PE section bounds: {error}"))?;
    }
    let exports = file
        .exports()
        .map_err(|error| format!("Invalid Bootstrap PE export table: {error}"))?;
    if !exports
        .iter()
        .any(|export| export.name() == b"MddBootstrapInitialize2")
    {
        return Err("Bootstrap DLL does not export MddBootstrapInitialize2".into());
    }
    // Validate unsupported DLLs too: a damaged matching file is not an ignorable architecture.
    Ok(match (machine, file.architecture()) {
        (0x8664, object::Architecture::X86_64) => BootstrapArchitecture::Supported("x64"),
        (0xaa64, object::Architecture::Aarch64) => BootstrapArchitecture::Supported("arm64"),
        _ => BootstrapArchitecture::Unsupported(machine),
    })
}

fn inspect_directory_entry(root: &Path, path: &Path) -> Result<(fs::Metadata, PathBuf), String> {
    let metadata = fs::symlink_metadata(path).map_err(|error| {
        format!(
            "Cannot inspect Bootstrap directory entry {}: {error}",
            path.display()
        )
    })?;
    if super::is_link_or_reparse_point(&metadata) {
        return Err(format!(
            "Refusing linked Bootstrap directory entry {}; directory searches do not follow links or reparse points",
            path.display()
        ));
    }
    let resolved = fs::canonicalize(path).map_err(|error| {
        format!(
            "Cannot resolve Bootstrap directory entry {}: {error}",
            path.display()
        )
    })?;
    if !resolved.starts_with(root) {
        return Err(format!(
            "Bootstrap directory entry {} resolves outside {}",
            path.display(),
            root.display()
        ));
    }
    Ok((metadata, resolved))
}

fn directory_dlls(input: &Path) -> Result<Vec<PathBuf>, String> {
    let metadata = fs::symlink_metadata(input).map_err(|error| {
        format!(
            "Cannot inspect Bootstrap directory {}: {error}",
            input.display()
        )
    })?;
    if super::is_link_or_reparse_point(&metadata) {
        return Err(format!(
            "Refusing linked Bootstrap directory {}",
            input.display()
        ));
    }
    let root = fs::canonicalize(input).map_err(|error| {
        format!(
            "Cannot resolve Bootstrap directory {}: {error}",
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
                "Bootstrap search directory is no longer a directory: {}",
                directory.display()
            ));
        }
        if !visited.insert(resolved) {
            continue;
        }
        let mut entries = fs::read_dir(&directory)
            .map_err(|error| {
                format!(
                    "Cannot read Bootstrap directory {}: {error}",
                    directory.display()
                )
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| {
                format!(
                    "Cannot read Bootstrap directory {}: {error}",
                    directory.display()
                )
            })?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path).map_err(|error| {
                format!(
                    "Cannot inspect Bootstrap directory entry {}: {error}",
                    path.display()
                )
            })?;
            if super::is_link_or_reparse_point(&metadata) {
                return Err(format!(
                    "Refusing linked Bootstrap directory entry {}; directory searches do not follow links or reparse points",
                    path.display()
                ));
            }
            if metadata.is_dir() {
                pending.push(path);
            } else if entry
                .file_name()
                .to_string_lossy()
                .eq_ignore_ascii_case(DLL_NAME)
            {
                let (metadata, resolved) = inspect_directory_entry(&root, &path)?;
                if !metadata.is_file() {
                    return Err(format!(
                        "Bootstrap directory match is not a file: {}",
                        path.display()
                    ));
                }
                files.insert(resolved);
            }
        }
    }
    Ok(files.into_iter().collect())
}

fn source_license(paths: &[PathBuf]) -> Result<Option<Vec<u8>>, String> {
    let mut candidates = BTreeSet::new();
    for path in paths {
        let parent = path
            .parent()
            .ok_or("Bootstrap input has no parent directory")?;
        candidates.insert(parent.join("license.txt"));
        if let Some(common) = parent.parent() {
            candidates.insert(common.join("license.txt"));
        }
        // A restored NuGet payload has <package>/<version>/runtimes/win-*/native/.
        if parent.file_name().is_some_and(|name| name == "native")
            && let Some(runtimes) = parent.parent().and_then(Path::parent)
            && runtimes.file_name().is_some_and(|name| name == "runtimes")
            && let Some(package) = runtimes.parent()
        {
            candidates.insert(package.join("license.txt"));
        }
    }
    let mut license: Option<(PathBuf, Vec<u8>)> = None;
    for candidate in candidates {
        match fs::metadata(&candidate) {
            Ok(_) => {
                let bytes = read_input(&candidate, 1024 * 1024)?;
                if let Some((source, existing)) = &license
                    && existing != &bytes
                {
                    return Err(format!(
                        "Bootstrap inputs have conflicting license.txt files: {} and {}",
                        source.display(),
                        candidate.display()
                    ));
                }
                license = Some((candidate, bytes));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!("Cannot inspect {}: {error}", candidate.display()));
            }
        }
    }
    Ok(license.map(|(_, bytes)| bytes))
}

fn from_inputs(inputs: Inputs, language: &str, runtime_import: &str) -> Result<Bundle, String> {
    let mut contents = BTreeMap::new();
    let mut dlls = BTreeMap::new();
    let mut sources = BTreeMap::<&str, PathBuf>::new();
    let mut supported_sources = BTreeSet::new();
    let mut ignored = BTreeSet::new();
    for input in inputs.dll_paths.iter().collect::<BTreeSet<_>>() {
        let metadata = fs::metadata(input).map_err(|error| {
            format!(
                "Cannot inspect Bootstrap input {}: {error}",
                input.display()
            )
        })?;
        let directory = metadata.is_dir();
        let paths = if directory {
            directory_dlls(input)?
        } else {
            vec![input.clone()]
        };
        let mut supported = false;
        for path in paths {
            let bytes = read_input(&path, MAX_DLL_SIZE)?;
            let architecture = match validate_pe(&bytes)
                .map_err(|error| format!("{}: {error}", path.display()))?
            {
                BootstrapArchitecture::Supported(architecture) => architecture,
                BootstrapArchitecture::Unsupported(machine) if directory => {
                    if ignored.insert(path.clone()) {
                        eprintln!(
                            "warning: ignoring unsupported Bootstrap PE machine 0x{machine:04x} discovered in {}",
                            path.display()
                        );
                    }
                    continue;
                }
                BootstrapArchitecture::Unsupported(machine) => {
                    return Err(format!(
                        "Unsupported Bootstrap PE machine 0x{machine:04x} in explicit file {}",
                        path.display()
                    ));
                }
            };
            supported = true;
            let relative = dll_path(architecture);
            if let Some(existing) = contents.get(&relative) {
                if existing != &bytes {
                    return Err(format!(
                        "Conflicting Bootstrap DLL inputs for {architecture}: {} and {} have different contents",
                        sources[architecture].display(),
                        path.display()
                    ));
                }
            } else {
                sources.insert(architecture, path.clone());
                dlls.insert(architecture.into(), digest(&bytes));
                contents.insert(relative, bytes);
            }
            supported_sources.insert(path);
        }
        if !supported {
            return Err(format!(
                "No supported Bootstrap DLLs found in directory {}; searched recursively for {DLL_NAME} (x64 or ARM64)",
                input.display()
            ));
        }
    }
    // Duplicate payloads may still supply a missing or conflicting source license.
    if let Some(license) = source_license(&supported_sources.into_iter().collect::<Vec<_>>())? {
        contents.insert(LICENSE.into(), license);
    } else {
        eprintln!(
            "warning: Bootstrap DLLs retain the Microsoft Windows App SDK license, not dynwinrt's \
             MIT license. No source license.txt was found beside the inputs; include the matching \
             SDK terms with your application before redistribution. See {NOTICE} in the output."
        );
    }
    let configuration = Configuration {
        schema_version: 1,
        major: inputs.major,
        minor: inputs.minor,
        dlls,
    };
    Ok(Bundle {
        manifest: Manifest {
            schema_version: 1,
            generator_version: producer_version(language)?,
            language: language.into(),
            runtime_import: runtime_import.into(),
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
            "Cannot inspect Bootstrap input {}: {error}",
            display.display()
        )
    })?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > limit {
        return Err(format!(
            "Bootstrap input {} must be a nonempty file no larger than {limit} bytes",
            display.display()
        ));
    }
    let bytes = output
        .read(relative)
        .map_err(|error| format!("Cannot read Bootstrap input {}: {error}", display.display()))?;
    if bytes.is_empty() || bytes.len() as u64 > limit {
        return Err(format!(
            "Bootstrap input changed size: {}",
            display.display()
        ));
    }
    Ok(bytes)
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
    if super::is_link_or_reparse_point(&metadata) || !metadata.is_file() || metadata.len() > 65536 {
        return Err(regeneration_error(
            "Invalid Windows App SDK bundle manifest",
        ));
    }
    let content = output.read(MANIFEST).map_err(|error| {
        format!(
            "Cannot read {}: {error}",
            output.display_path(MANIFEST).display()
        )
    })?;
    let manifest: Manifest = serde_json::from_slice(&content).map_err(|error| {
        regeneration_error(format!("Invalid Windows App SDK manifest: {error}"))
    })?;
    let config = &manifest.configuration;
    if manifest.schema_version != 1
        || config.schema_version != 1
        || manifest.generator_version != producer_version(&manifest.language)?
        || !matches!(manifest.language.as_str(), "py" | "js")
        || config.dlls.is_empty()
        || config
            .dlls
            .iter()
            .any(|(arch, hash)| !matches!(arch.as_str(), "x64" | "arm64") || !valid_hash(hash))
    {
        return Err(regeneration_error(
            "Unsupported Windows App SDK bundle manifest",
        ));
    }
    let mut allowed = allowed_files(output, &manifest.language, config)?;
    if manifest.language == "py" {
        // Tolerate legacy setuptools build-hook files recorded by older manifests
        // so regeneration cleanly removes them when rewriting the bundle.
        allowed.insert("MANIFEST.in".into());
        allowed.insert("src/_dynwinrt_build/wheel.py".into());
    }
    let mapped = |path: &str| resource_path(output, &manifest.language, path);
    if manifest
        .files
        .iter()
        .any(|(path, hash)| !allowed.contains(path) || !valid_hash(hash))
        || ![CONFIG, NOTICE]
            .iter()
            .all(|path| mapped(path).is_ok_and(|path| manifest.files.contains_key(&path)))
        || config.dlls.iter().any(|(arch, hash)| {
            !mapped(&dll_path(arch)).is_ok_and(|path| manifest.files.get(&path) == Some(hash))
        })
        || (manifest.language == "py"
            && !["_winappsdk.py"]
                .iter()
                .all(|path| mapped(path).is_ok_and(|path| manifest.files.contains_key(&path))))
        || (manifest.language == "js"
            && (manifest.files.contains_key("_winappsdk.cjs")
                == manifest.files.contains_key("_winappsdk.js")))
    {
        return Err(regeneration_error(
            "Invalid Windows App SDK bundle file inventory",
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

fn valid_hash(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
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
    [CONFIG, NOTICE, LICENSE]
        .into_iter()
        .map(String::from)
        .chain(config.dlls.keys().map(|arch| dll_path(arch)))
        .chain(
            if language == "py" {
                vec!["_winappsdk.py", "_winappsdk.pyi"]
            } else {
                vec!["_winappsdk.cjs", "_winappsdk.js"]
            }
            .into_iter()
            .map(String::from),
        )
        .map(|path| resource_path(output, language, &path))
        .collect()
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
                .map_err(|error| format!("Cannot serialize Bootstrap manifest: {error}"))?
        ),
    )?;
    Ok(())
}

fn inspect_owned_path(output: &OutputView<'_>, relative: &str) -> Result<(), String> {
    let mut current = PathBuf::new();
    for component in Path::new(relative).components() {
        if !matches!(component, std::path::Component::Normal(_)) {
            return Err(regeneration_error("Invalid Bootstrap resource path"));
        }
        current.push(component);
        match output.symlink_metadata(&current) {
            Ok(metadata) if super::is_link_or_reparse_point(&metadata) => {
                return Err(regeneration_error(format!(
                    "Windows App SDK resource is linked: {}",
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

pub(super) fn is_npm_package_name(name: &str) -> bool {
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

pub(crate) fn prepare(
    output: &OutputView<'_>,
    language: &str,
    runtime_import: &str,
    inputs: Option<Inputs>,
) -> Result<Option<Bundle>, String> {
    let existing = read_manifest(output)?;
    if language == "py"
        && (inputs.is_some() || existing.is_some())
        && super::python_output_layout_view(output)?.import_name == "_dynwinrt_build"
    {
        return Err("Python Bootstrap output name `_dynwinrt_build` conflicts with the build-only helper; choose a different --output leaf name".into());
    }
    if language == "js"
        && (inputs.is_some() || existing.is_some())
        && !is_npm_package_name(runtime_import)
    {
        return Err(format!(
            "Windows App SDK Bootstrap bundling requires --import-name to be an npm package name \
             (for example @microsoft/dynwinrt), not a file path or package subpath: \
             {runtime_import:?}. Install the runtime package and use its package name, or keep \
             file imports by generating without Bootstrap bundling in a clean output directory. \
             Existing output has not been changed."
        ));
    }
    if existing.is_none()
        && inputs.is_none()
        && [
            CONFIG,
            "_winappsdk.py",
            "_winappsdk.cjs",
            "_winappsdk.js",
            "_native/winappsdk",
        ]
        .iter()
        .map(|name| resource_path(output, language, name))
        .collect::<Result<Vec<_>, _>>()?
        .iter()
        .any(|name| output.exists(name))
    {
        return Err(regeneration_error(
            "Windows App SDK bundle artifacts have no ownership manifest",
        ));
    }
    let mut retained = BTreeMap::new();
    if let Some(manifest) = &existing {
        if manifest.language != language || manifest.runtime_import != runtime_import {
            return Err(regeneration_error(
                "Conflicting Windows App SDK language/runtime import",
            ));
        }
        for (relative, hash) in &manifest.files {
            inspect_owned_path(output, relative)?;
            let bytes = read_output_bytes(output, relative, MAX_DLL_SIZE)?;
            if digest(&bytes) != *hash {
                return Err(regeneration_error(format!(
                    "Windows App SDK generated resource was modified: {}",
                    output.display_path(relative).display()
                )));
            }
            if relative == &resource_path(output, language, LICENSE)? || relative.ends_with(".dll")
            {
                let logical = if language == "py" {
                    relative
                        .strip_prefix(&format!(
                            "src/{}/",
                            super::python_output_layout_view(output)?.import_name
                        ))
                        .ok_or("Invalid Python Bootstrap resource prefix")?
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
            && (existing.configuration != requested.manifest.configuration
                || retained.get(LICENSE) != requested.contents.get(LICENSE))
        {
            return Err(regeneration_error(
                "Conflicting Windows App SDK version or payload",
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
    // Keep every currently-owned helper in the reservation set, including optional stubs.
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
                "Refusing to overwrite non-generated Windows App SDK resource `{relative}`"
            ));
        }
    }
    bundle.manifest.files = prior.map(|manifest| manifest.files).unwrap_or_default();
    bundle
        .contents
        .insert(NOTICE.into(), NOTICE_TEXT.as_bytes().to_vec());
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
    pub(crate) fn javascript_import(&self) -> String {
        format!("{}/winappsdk", self.manifest.runtime_import)
    }

    pub(crate) fn architectures(&self) -> BTreeSet<String> {
        self.manifest.configuration.dlls.keys().cloned().collect()
    }

    pub(crate) fn write(mut self, output: &OutputView<'_>, pyi: bool) -> Result<(), String> {
        self.contents.insert(
            CONFIG.into(),
            format!(
                "{}\n",
                serde_json::to_string_pretty(&self.manifest.configuration).map_err(
                    |error| format!("Cannot serialize Bootstrap configuration: {error}")
                )?
            )
            .into_bytes(),
        );
        if self.manifest.language == "py" {
            self.contents
                .insert("_winappsdk.py".into(), python_provider().into_bytes());
            if pyi {
                self.contents.insert(
                    "_winappsdk.pyi".into(),
                    format!(
                        "{}def get_config() -> tuple[str, dict[str, object]]: ...\n",
                        super::GENERATED_PYTHON_HEADER
                    )
                    .into_bytes(),
                );
            }
        } else {
            let import = serde_json::to_string(&self.javascript_import())
                .map_err(|error| format!("Invalid runtime import: {error}"))?;
            if package_uses_esm(output) {
                let config_json =
                    serde_json::to_string(&self.manifest.configuration).map_err(|error| {
                        format!("Cannot serialize Bootstrap configuration: {error}")
                    })?;
                self.contents.insert(
                    "_winappsdk.js".into(),
                    format!(
                        "// Generated by dynwinrt-codegen - do not edit\n\
                         import {{ fileURLToPath }} from 'node:url';\n\
                         import * as __winappsdk from {import};\n\
                         const __config = {config_json};\n\
                         const __register = __winappsdk.__registerWinAppSdkConfig ?? __winappsdk.default?.__registerWinAppSdkConfig;\n\
                         __register(fileURLToPath(import.meta.url), __config);\n"
                    )
                    .into_bytes(),
                );
            } else {
                self.contents.insert(
                    "_winappsdk.cjs".into(),
                    format!(
                        "// Generated by dynwinrt-codegen - do not edit\n\
                         'use strict';\n\
                         require({import}).__registerWinAppSdkConfig(__filename, require('./{CONFIG}'));\n"
                    )
                    .into_bytes(),
                );
            }
        }
        self.contents = self
            .contents
            .into_iter()
            .map(|(relative, bytes)| {
                Ok((
                    resource_path(output, &self.manifest.language, &relative)?,
                    bytes,
                ))
            })
            .collect::<Result<_, String>>()?;
        for relative in allowed_files(
            output,
            &self.manifest.language,
            &self.manifest.configuration,
        )? {
            inspect_owned_path(output, &relative)?;
            match output.symlink_metadata(&relative) {
                Ok(_) => {
                    let bytes = read_output_bytes(output, &relative, MAX_DLL_SIZE)?;
                    if self.manifest.files.get(&relative) != Some(&digest(&bytes)) {
                        return Err(format!(
                            "Refusing to overwrite Windows App SDK destination `{relative}` \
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
                    .map_err(|error| format!("Cannot serialize Bootstrap manifest: {error}"))?
            ),
        )?;
        if self.manifest.language == "js" {
            wire_javascript(output, Path::new(""))?;
            decorate_javascript_package(output, &self.manifest)?;
        }
        Ok(())
    }
}

fn python_provider() -> String {
    format!(
        "{}\
         \"\"\"Generated SDK configuration; importing this module does not initialize anything.\"\"\"\n\
         import json\n\
         from pathlib import Path\n\
         import sys\n\n\
         def get_config() -> tuple[str, dict[str, object]]:\n\
         \x20   root = Path(__file__).resolve().parent\n\
         \x20   if not (root / '{CONFIG}').is_file():\n\
         \x20       meipass = getattr(sys, '_MEIPASS', None)\n\
         \x20       if meipass is not None:\n\
         \x20           candidate = Path(meipass) / (__package__ or root.name)\n\
         \x20           if (candidate / '{CONFIG}').is_file():\n\
         \x20               root = candidate\n\
         \x20   return str(root), json.loads((root / '{CONFIG}').read_text(encoding='utf-8'))\n",
        super::GENERATED_PYTHON_HEADER
    )
}

pub(crate) fn javascript_registration(relative: &Path, text: &str) -> String {
    javascript_registration_with_mode(relative, text, false)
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
        "_winappsdk.js"
    } else {
        "_winappsdk.cjs"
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

pub(crate) fn wire_existing_com_files(output: &OutputView<'_>) -> Result<(), String> {
    let com_view = output.scoped("com");
    let Some(manifest) = super::read_com_generation_manifest_view(&com_view)? else {
        return Ok(());
    };
    let files = manifest.roots.values().flatten().collect::<BTreeSet<_>>();
    for file in files {
        com_path_is_safe(file)?;
        let relative = Path::new("com").join(file);
        if relative
            .extension()
            .is_none_or(|extension| extension != "js")
        {
            continue;
        }
        output.ensure_safe_destination(&relative)?;
        let text = output.read_to_string(&relative).map_err(|error| {
            format!(
                "Cannot read {}: {error}",
                output.display_path(&relative).display()
            )
        })?;
        let registered = javascript_registration(&relative, &text);
        if registered != text {
            super::write_generated_javascript_file_view(output, &relative, &registered)?;
        }
    }
    Ok(())
}

fn com_path_is_safe(relative: &str) -> Result<(), String> {
    dynwinrt_codegen::codegen::com::windows_relative_path_key(relative)?;
    if !super::is_safe_relative_path(Path::new(relative)) {
        return Err(format!("Invalid retained COM path `{relative}`"));
    }
    Ok(())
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
    for entry in entries {
        if entry.is_link {
            continue;
        }
        if entry.is_dir {
            let name = entry.file_name.to_string_lossy();
            if !name.starts_with('.') && !matches!(name.as_ref(), "node_modules" | "_native") {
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
        if current.as_os_str().is_empty()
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

pub(crate) fn mark_javascript_side_effect(
    output: &OutputView<'_>,
    package: &mut serde_json::Value,
    side_effect_module: &str,
) {
    let use_scoped_array = package.get("type").and_then(|v| v.as_str()) == Some("module")
        || output.is_file("_runtime_classes.d.ts");
    if !use_scoped_array {
        package["sideEffects"] = true.into();
        return;
    }
    let mut entries: BTreeSet<String> = package
        .get("sideEffects")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    entries.insert(side_effect_module.into());
    package["sideEffects"] = serde_json::json!(entries.into_iter().collect::<Vec<_>>());
}

fn decorate_javascript_package(output: &OutputView<'_>, manifest: &Manifest) -> Result<(), String> {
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
        "./_winappsdk.js"
    } else {
        "./_winappsdk.cjs"
    };
    mark_javascript_side_effect(output, &mut package, registrar);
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
    package["peerDependencies"][&manifest.runtime_import] =
        manifest.generator_version.clone().into();
    // Explicitly include support and binary data; exclude dependencies/build caches by construction.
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
    for entry in [CONFIG, "_native/winappsdk"] {
        if !files.iter().any(|existing| existing == entry) {
            files.push(entry.into());
        }
    }
    package["files"] = serde_json::json!(files);
    output.write_str(
        "package.json",
        &format!(
            "{}\n",
            serde_json::to_string_pretty(&TypesFirst(&package))
                .map_err(|error| format!("Cannot serialize package.json: {error}"))?
        ),
    )?;
    Ok(())
}

// TypeScript conditional exports must test "types" before runtime conditions.
pub(crate) struct TypesFirst<'a>(pub(crate) &'a serde_json::Value);

impl Serialize for TypesFirst<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::{SerializeMap, SerializeSeq};
        match self.0 {
            serde_json::Value::Object(object) => {
                let mut map = serializer.serialize_map(Some(object.len()))?;
                if let Some(types) = object.get("types") {
                    map.serialize_entry("types", &TypesFirst(types))?;
                }
                for (key, value) in object {
                    if key != "types" {
                        map.serialize_entry(key, &TypesFirst(value))?;
                    }
                }
                map.end()
            }
            serde_json::Value::Array(array) => {
                let mut sequence = serializer.serialize_seq(Some(array.len()))?;
                for value in array {
                    sequence.serialize_element(&TypesFirst(value))?;
                }
                sequence.end()
            }
            value => value.serialize(serializer),
        }
    }
}
