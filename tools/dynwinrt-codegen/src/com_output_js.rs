// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! JavaScript/TypeScript Classic COM output orchestration: manifest tracking,
//! canonical root barrel emission, and generated `*Unsafe` package planning.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use dynwinrt_codegen::codegen::com;
use dynwinrt_codegen::codegen::typescript;

use crate::{
    ensure_safe_generated_destination, ensure_safe_generated_parent, is_link_or_reparse_point,
};

pub(crate) const COM_MANIFEST_FILE: &str = ".dynwinrt-com-manifest.json";
pub(crate) const COM_MANIFEST_VERSION: u32 = 6;

#[derive(Debug, Default, Deserialize, Serialize)]
pub(crate) struct ComGenerationManifest {
    pub(crate) version: u32,
    pub(crate) roots: BTreeMap<String, BTreeSet<String>>,
}

#[derive(Debug)]
pub(crate) struct ComManifestUpdate {
    pub(crate) manifest: ComGenerationManifest,
    pub(crate) stale_files: BTreeSet<String>,
}

pub(crate) struct PlannedComRoot {
    pub(crate) root: String,
    pub(crate) name: String,
    pub(crate) files: Vec<(String, String)>,
    pub(crate) unsafe_support: Option<com::UnsafeInterfaceSupport>,
    pub(crate) summary: Option<(usize, usize, usize)>,
    pub(crate) no_callable_error: Option<String>,
}

pub(crate) fn collect_planned_com_files(
    generated: &[PlannedComRoot],
) -> Result<(BTreeMap<String, String>, BTreeMap<String, BTreeSet<String>>), String> {
    let mut planned_files = BTreeMap::new();
    let mut root_files = BTreeMap::new();
    for output in generated {
        root_files.entry(output.root.clone()).or_default();
        for (file_name, content) in &output.files {
            root_files
                .entry(output.root.clone())
                .or_insert_with(BTreeSet::new)
                .insert(file_name.clone());
            insert_planned_com_file(&mut planned_files, file_name.clone(), content.clone())?;
        }
    }
    Ok((planned_files, root_files))
}

pub(crate) fn insert_planned_com_file(
    planned_files: &mut BTreeMap<String, String>,
    file_name: String,
    content: String,
) -> Result<(), String> {
    let key = com::windows_relative_path_key(&file_name)?;
    for (existing_path, existing_content) in planned_files.iter() {
        if com::windows_relative_path_key(existing_path)? != key {
            continue;
        }
        if existing_path != &file_name {
            return Err(format!(
                "Classic-COM paths `{existing_path}` and `{file_name}` collide on \
                 case-insensitive Windows path key `{key}`"
            ));
        }
        if existing_content != &content {
            return Err(format!(
                "Classic-COM generation produced conflicting `{file_name}` outputs across roots; \
                 only byte-identical shared files may have multiple owners"
            ));
        }
        return Ok(());
    }
    planned_files.insert(file_name, content);
    Ok(())
}

pub(crate) fn prepare_com_generation_manifest(
    com_output_dir: &Path,
    updated_roots: &BTreeMap<String, BTreeSet<String>>,
    planned_files: &BTreeMap<String, String>,
) -> Result<ComManifestUpdate, String> {
    let path = com_output_dir.join(COM_MANIFEST_FILE);
    let existing_manifest = read_com_generation_manifest(com_output_dir)?;
    if existing_manifest.is_none() && com_output_dir.join("index.d.ts").is_file() {
        return Err(format!(
            "Existing COM bindings in '{}' have no version {} generation manifest; delete and regenerate the complete bindings directory",
            com_output_dir.display(),
            COM_MANIFEST_VERSION
        ));
    }
    let mut manifest = existing_manifest.unwrap_or_else(|| ComGenerationManifest {
        version: COM_MANIFEST_VERSION,
        roots: BTreeMap::new(),
    });
    if manifest.version != COM_MANIFEST_VERSION {
        return Err(format!(
            "Unsupported COM generation manifest version {} in {}; delete and regenerate the complete bindings directory",
            manifest.version,
            path.display()
        ));
    }

    let mut retained_paths = BTreeMap::<String, (String, BTreeSet<String>)>::new();
    for (root, files) in &manifest.roots {
        for file in files {
            let key = com::windows_relative_path_key(file).map_err(|error| {
                format!("Invalid retained COM manifest path `{file}` for root `{root}`: {error}")
            })?;
            if let Some((existing, owners)) = retained_paths.get_mut(&key) {
                if existing != file {
                    return Err(format!(
                        "Retained COM manifest paths `{existing}` and `{file}` collide on \
                         case-insensitive Windows path key `{key}`"
                    ));
                }
                owners.insert(root.clone());
            } else {
                retained_paths.insert(key, (file.clone(), BTreeSet::from([root.clone()])));
            }
        }
    }
    let updated = updated_roots.keys().cloned().collect::<BTreeSet<_>>();
    for (file, content) in planned_files {
        let key = com::windows_relative_path_key(file)?;
        let Some((retained_path, owners)) = retained_paths.get(&key) else {
            continue;
        };
        let outside_owners = owners.difference(&updated).collect::<Vec<_>>();
        if outside_owners.is_empty() {
            continue;
        }
        if retained_path != file {
            return Err(format!(
                "Planned COM path `{file}` collides with retained path `{retained_path}` \
                 owned by {}",
                outside_owners
                    .iter()
                    .map(|owner| owner.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        let staged_path = com_output_dir.join(retained_path);
        if !staged_path.is_file() {
            return Err(format!(
                "Cannot share planned COM path `{file}` with retained root ownership {}: \
                 staged file is missing",
                outside_owners
                    .iter()
                    .map(|owner| owner.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        let existing = fs::read(&staged_path)
            .map_err(|error| format!("Failed to read {}: {error}", staged_path.display()))?;
        if existing != content.as_bytes() {
            return Err(format!(
                "Cannot overwrite shared COM path `{file}` owned by {}: planned bytes differ \
                 from the staged public identity",
                outside_owners
                    .iter()
                    .map(|owner| owner.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }

    let previous_files = updated_roots
        .keys()
        .filter_map(|root| manifest.roots.get(root))
        .flatten()
        .cloned()
        .collect::<BTreeSet<_>>();
    for (root, files) in updated_roots {
        manifest.roots.insert(root.clone(), files.clone());
    }
    let retained_files = manifest
        .roots
        .values()
        .flatten()
        .cloned()
        .collect::<BTreeSet<_>>();
    let stale_files = previous_files
        .difference(&retained_files)
        .cloned()
        .collect::<BTreeSet<_>>();
    for stale in &stale_files {
        com::windows_relative_path_key(stale)
            .map_err(|error| format!("Invalid stale COM manifest path `{stale}`: {error}"))?;
        let relative = Path::new(stale);
        let components = relative.components().collect::<Vec<_>>();
        let all_normal = components
            .iter()
            .all(|component| matches!(component, std::path::Component::Normal(_)));
        let safe_location = all_normal && !components.is_empty();
        if !safe_location || !(stale.ends_with(".js") || stale.ends_with(".d.ts")) {
            return Err(format!(
                "Refusing unsafe path `{stale}` in COM generation manifest {}",
                path.display()
            ));
        }
    }
    Ok(ComManifestUpdate {
        manifest,
        stale_files,
    })
}

pub(crate) fn apply_com_generation_manifest(
    com_output_dir: &Path,
    update: ComManifestUpdate,
) -> Result<(), String> {
    let output_dir = com_output_dir.parent().unwrap_or(com_output_dir);
    let path = com_output_dir.join(COM_MANIFEST_FILE);
    for stale in &update.stale_files {
        let stale_path = com_output_dir.join(stale);
        ensure_safe_generated_destination(output_dir, &stale_path)?;
        if stale_path.exists() {
            fs::remove_file(&stale_path)
                .map_err(|error| format!("Failed to remove {}: {error}", stale_path.display()))?;
            remove_empty_com_parents(stale_path.parent(), com_output_dir)?;
        }
    }

    let content = serde_json::to_string_pretty(&update.manifest)
        .map_err(|error| format!("Failed to serialize COM generation manifest: {error}"))?;
    ensure_safe_generated_destination(output_dir, &path)?;
    fs::write(&path, format!("{content}\n"))
        .map_err(|error| format!("Failed to write {}: {error}", path.display()))
}

pub(crate) fn read_com_generation_manifest(
    com_output_dir: &Path,
) -> Result<Option<ComGenerationManifest>, String> {
    let path = com_output_dir.join(COM_MANIFEST_FILE);
    if !path.exists() {
        return Ok(None);
    }
    let content = fs::read_to_string(&path)
        .map_err(|error| format!("Failed to read {}: {error}", path.display()))?;
    serde_json::from_str::<ComGenerationManifest>(&content)
        .map(Some)
        .map_err(|error| {
            format!(
                "Invalid COM generation manifest {}: {error}",
                path.display()
            )
        })
}

fn remove_empty_com_parents(
    mut current: Option<&Path>,
    com_output_dir: &Path,
) -> Result<(), String> {
    while let Some(directory) = current {
        if directory == com_output_dir {
            break;
        }
        match fs::remove_dir(directory) {
            Ok(()) => current = directory.parent(),
            Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty => break,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                current = directory.parent();
            }
            Err(error) => {
                return Err(format!(
                    "Failed to remove empty COM output directory {}: {error}",
                    directory.display()
                ));
            }
        }
    }
    Ok(())
}

pub(crate) const GENERATED_UNSAFE_PACKAGE_FILES: [&str; 7] = [
    "unsafe/index.js",
    "unsafe/index.mjs",
    "unsafe/index.d.ts",
    "unsafe/package.json",
    "unsafe/support.json",
    "unsafe/runtime.js",
    "unsafe/runtime.d.ts",
];

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct GeneratedUnsafePackagePlan {
    pub(crate) files: Vec<(String, String)>,
    pub(crate) remove_existing: bool,
}

pub(crate) fn remove_generated_unsafe_package_files(com_output_dir: &Path) -> Result<(), String> {
    for relative in GENERATED_UNSAFE_PACKAGE_FILES {
        let path = com_output_dir.join(relative);
        if path.exists() {
            fs::remove_file(&path)
                .map_err(|error| format!("Failed to remove {}: {error}", path.display()))?;
        }
    }
    Ok(())
}

pub(crate) fn prepare_generated_unsafe_package(
    com_output_dir: &Path,
    outputs: &[PlannedComRoot],
) -> Result<GeneratedUnsafePackagePlan, String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct ExistingSupport {
        schema_version: u32,
        interfaces: Vec<com::UnsafeInterfaceSupport>,
    }

    let support_path = com_output_dir.join("unsafe").join("support.json");
    let mut supports = if support_path.exists() {
        let content = fs::read_to_string(&support_path)
            .map_err(|error| format!("Failed to read {}: {error}", support_path.display()))?;
        let existing: ExistingSupport = serde_json::from_str(&content)
            .map_err(|error| format!("Invalid {}: {error}", support_path.display()))?;
        if existing.schema_version != com::UNSAFE_SUPPORT_SCHEMA_VERSION {
            return Err(format!(
                "Unsupported generated unsafe support schema {} (expected {}); delete and regenerate the complete bindings directory",
                existing.schema_version,
                com::UNSAFE_SUPPORT_SCHEMA_VERSION
            ));
        }
        existing.interfaces
    } else {
        Vec::new()
    };
    let updated = outputs
        .iter()
        .map(|output| output.root.as_str())
        .collect::<BTreeSet<_>>();
    supports.retain(|support| !updated.contains(support.interface_name.as_str()));
    supports.extend(
        outputs
            .iter()
            .filter_map(|output| output.unsafe_support.clone()),
    );
    supports.sort_by(|left, right| left.interface_name.cmp(&right.interface_name));
    if supports.is_empty() {
        return Ok(GeneratedUnsafePackagePlan {
            files: Vec::new(),
            remove_existing: support_path.exists(),
        });
    }
    Ok(GeneratedUnsafePackagePlan {
        files: com::render_unsafe_package_files(&supports)?,
        remove_existing: false,
    })
}

pub(crate) fn write_com_js_barrel(com_output_dir: &Path) -> Result<(), String> {
    let output_dir = com_output_dir.parent().unwrap_or(com_output_dir);
    ensure_safe_generated_parent(output_dir, &com_output_dir.join(".dynwinrt-write-check"))?;
    let mut modules: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut contents: BTreeMap<String, String> = BTreeMap::new();
    collect_com_barrel_modules(com_output_dir, com_output_dir, &mut modules, &mut contents)?;
    deduplicate_com_barrel_exports(&mut modules, &contents)?;
    modules.retain(|_, exports| !exports.is_empty());

    let mut index = String::from("// Generated by dynwinrt-codegen - do not edit\n");
    for (module, exports) in &modules {
        index.push_str(&format!(
            "export {{ {} }} from './{module}.js';\n",
            exports.iter().cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    let cjs_index = typescript::esm_index_to_cjs_static_getter(&index);
    let esm_index = typescript::esm_index_to_esm(&index);
    let index_js = com_output_dir.join("index.js");
    let index_mjs = com_output_dir.join("index.mjs");
    let index_dts = com_output_dir.join("index.d.ts");
    let package_json = com_output_dir.join("package.json");
    for path in [&index_js, &index_mjs, &index_dts, &package_json] {
        ensure_safe_generated_destination(output_dir, path)?;
    }
    fs::write(&index_js, &cjs_index)
        .map_err(|error| format!("Failed to write COM index.js: {error}"))?;
    fs::write(&index_mjs, &esm_index)
        .map_err(|error| format!("Failed to write COM index.mjs: {error}"))?;
    fs::write(&index_dts, &index)
        .map_err(|error| format!("Failed to write COM index.d.ts: {error}"))?;

    let package = "{\n  \"type\": \"commonjs\",\n  \"sideEffects\": false\n}\n";
    fs::write(&package_json, package)
        .map_err(|error| format!("Failed to write COM package boundary: {error}"))?;
    Ok(())
}

pub(crate) fn deduplicate_com_barrel_exports(
    modules: &mut BTreeMap<String, BTreeSet<String>>,
    contents: &BTreeMap<String, String>,
) -> Result<(), String> {
    enum PodExportOrigin {
        CanonicalDef(String),
        Reexport,
        Other,
    }

    let mut owners = BTreeMap::<String, Vec<(String, PodExportOrigin)>>::new();
    for (module, exports) in modules.iter() {
        let content = &contents[module];
        for name in exports {
            let origin = if let Some(sig) = native_pod_factory_signature(content, name) {
                PodExportOrigin::CanonicalDef(sig)
            } else if is_pod_factory_reexport(content, name) {
                PodExportOrigin::Reexport
            } else {
                PodExportOrigin::Other
            };
            owners
                .entry(name.clone())
                .or_default()
                .push((module.clone(), origin));
        }
    }
    for (name, owners) in owners {
        if owners.len() < 2 {
            continue;
        }
        let all_pod_origins = owners
            .iter()
            .all(|(_, origin)| !matches!(origin, PodExportOrigin::Other));
        let canonical_defs = owners
            .iter()
            .filter_map(|(module, origin)| match origin {
                PodExportOrigin::CanonicalDef(sig) => Some((module.as_str(), sig.as_str())),
                _ => None,
            })
            .collect::<Vec<_>>();
        let canonical_winner = if all_pod_origins
            && !canonical_defs.is_empty()
            && canonical_defs
                .iter()
                .all(|(_, sig)| *sig == canonical_defs[0].1)
        {
            Some(canonical_defs[0].0.to_string())
        } else {
            None
        };
        for (module, _) in owners {
            if canonical_winner.as_deref() != Some(module.as_str()) {
                modules
                    .get_mut(&module)
                    .expect("barrel module exists")
                    .remove(&name);
            }
        }
    }
    Ok(())
}

fn is_pod_factory_reexport(content: &str, export_name: &str) -> bool {
    let Some(pod_name) = export_name.strip_prefix("create") else {
        return false;
    };
    if pod_name.is_empty() {
        return false;
    }
    let pod_name = pod_name.strip_suffix("Array").unwrap_or(pod_name);
    let has_import = content.lines().any(|line| {
        let trimmed = line.trim();
        trimmed.starts_with("const {")
            && trimmed.contains(export_name)
            && trimmed.contains("require(")
            && (trimmed.contains(&format!("_nativeLayout_{pod_name}"))
                || trimmed.contains(&format!("_nativeUnionLayout_{pod_name}")))
    });
    has_import && !content.contains(&format!("function {export_name}("))
}

fn collect_com_barrel_modules(
    com_output_dir: &Path,
    current: &Path,
    modules: &mut BTreeMap<String, BTreeSet<String>>,
    contents: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    let mut entries = fs::read_dir(current)
        .map_err(|error| {
            format!(
                "Failed to read COM output directory {}: {error}",
                current.display()
            )
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            format!(
                "Failed to read COM output directory {}: {error}",
                current.display()
            )
        })?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)
            .map_err(|error| format!("Failed to inspect {}: {error}", path.display()))?;
        if is_link_or_reparse_point(&metadata) {
            continue;
        }
        if metadata.is_dir() {
            if current == com_output_dir && entry.file_name() == std::ffi::OsStr::new("unsafe") {
                continue;
            }
            collect_com_barrel_modules(com_output_dir, &path, modules, contents)?;
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if (current == com_output_dir
            && (file_name == "index.js" || file_name == "_com_runtime.js"))
            || !file_name.ends_with(".js")
        {
            continue;
        }
        let relative = path
            .strip_prefix(com_output_dir)
            .expect("recursive COM path remains under output root");
        let module = relative
            .to_string_lossy()
            .replace('\\', "/")
            .strip_suffix(".js")
            .expect("JavaScript suffix checked")
            .to_string();
        let content = fs::read_to_string(&path)
            .map_err(|error| format!("Failed to read {}: {error}", path.display()))?;
        let exports = collect_com_cjs_exports(&content);
        if !exports.is_empty() {
            modules.insert(module.clone(), exports);
            contents.insert(module, content);
        }
    }
    Ok(())
}

fn native_pod_factory_signature(content: &str, export_name: &str) -> Option<String> {
    let pod_name = export_name.strip_prefix("create")?;
    if pod_name.is_empty() {
        return None;
    }
    let pod_name = pod_name.strip_suffix("Array").unwrap_or(pod_name);
    [
        format!("const _nativeLayout_{pod_name} = "),
        format!("const _nativeUnionLayout_{pod_name} = "),
    ]
    .into_iter()
    .find_map(|prefix| {
        content
            .lines()
            .find(|line| line.starts_with(&prefix))
            .map(str::to_string)
    })
}

pub(crate) fn collect_com_index_modules(index: &str) -> BTreeSet<String> {
    index
        .lines()
        .filter_map(|line| {
            let (_, module) = line.split_once(" from './")?;
            let module = module.strip_suffix(".js';")?;
            (!module.is_empty() && !module.contains('\\')).then(|| module.to_string())
        })
        .collect()
}

pub(crate) fn has_com_output(com_output_dir: &Path) -> Result<bool, String> {
    if let Some(manifest) = read_com_generation_manifest(com_output_dir)? {
        if manifest.version != COM_MANIFEST_VERSION {
            return Err(format!(
                "Unsupported COM generation manifest version {} in {}; delete and regenerate the complete bindings directory",
                manifest.version,
                com_output_dir.join(COM_MANIFEST_FILE).display()
            ));
        }
        return Ok(!manifest.roots.is_empty());
    }
    let index_path = com_output_dir.join("index.d.ts");
    if index_path.is_file() {
        return Err(format!(
            "Existing COM bindings in '{}' have no version {} generation manifest; delete and regenerate the complete bindings directory",
            com_output_dir.display(),
            COM_MANIFEST_VERSION
        ));
    }
    Ok(false)
}

pub(crate) fn collect_com_cjs_exports(content: &str) -> BTreeSet<String> {
    content
        .lines()
        .filter_map(|line| {
            let line = line.trim_start();
            let rest = line.strip_prefix("exports.")?;
            let name = rest
                .chars()
                .take_while(|character| {
                    character.is_ascii_alphanumeric() || *character == '_' || *character == '$'
                })
                .collect::<String>();
            (!name.is_empty()
                && !name.starts_with('_')
                && rest[name.len()..].trim_start().starts_with('='))
            .then_some(name)
        })
        .collect()
}
