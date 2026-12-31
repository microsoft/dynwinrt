// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! JavaScript/TypeScript Classic COM output orchestration: manifest tracking,
//! canonical root barrel emission, and generated `*Unsafe` package planning.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

use dynwinrt_codegen::codegen::com;
use dynwinrt_codegen::codegen::typescript;

use crate::output_tx::OutputView;

pub(crate) const COM_MANIFEST_FILE: &str = ".dynwinrt-com-manifest.json";
pub(crate) const COM_MANIFEST_VERSION: u32 = 8;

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

pub(crate) fn prepare_com_generation_manifest_view(
    com_view: &OutputView<'_>,
    updated_roots: &BTreeMap<String, BTreeSet<String>>,
    planned_files: &BTreeMap<String, String>,
) -> Result<ComManifestUpdate, String> {
    let existing_manifest = read_com_generation_manifest_view(com_view)?;
    if existing_manifest.is_none() && com_view.is_file("index.d.ts") {
        return Err(format!(
            "Existing COM bindings in '{}' have no version {} generation manifest; delete and regenerate the complete bindings directory",
            com_view.logical_root().display(),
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
            com_view.display_path(COM_MANIFEST_FILE).display()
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
        if !com_view.is_file(retained_path) {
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
        let existing = com_view.read(retained_path).map_err(|error| {
            format!(
                "Failed to read {}: {error}",
                com_view.display_path(retained_path).display()
            )
        })?;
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
                com_view.display_path(COM_MANIFEST_FILE).display()
            ));
        }
    }
    Ok(ComManifestUpdate {
        manifest,
        stale_files,
    })
}

#[cfg(test)]
pub(crate) fn prepare_com_generation_manifest(
    com_output_dir: &Path,
    updated_roots: &BTreeMap<String, BTreeSet<String>>,
    planned_files: &BTreeMap<String, String>,
) -> Result<ComManifestUpdate, String> {
    prepare_com_generation_manifest_view(
        &OutputView::direct(com_output_dir),
        updated_roots,
        planned_files,
    )
}

pub(crate) fn apply_com_generation_manifest_view(
    com_view: &OutputView<'_>,
    update: ComManifestUpdate,
) -> Result<(), String> {
    for stale in &update.stale_files {
        com_view.ensure_safe_destination(stale)?;
        if com_view.exists(stale) {
            com_view.remove_file(stale)?;
            remove_empty_com_parents_view(com_view, Path::new(stale).parent())?;
        }
    }

    let content = serde_json::to_string_pretty(&update.manifest)
        .map_err(|error| format!("Failed to serialize COM generation manifest: {error}"))?;
    com_view.ensure_safe_destination(COM_MANIFEST_FILE)?;
    com_view.write_str(COM_MANIFEST_FILE, &format!("{content}\n"))?;
    Ok(())
}

pub(crate) fn read_com_generation_manifest_view(
    com_view: &OutputView<'_>,
) -> Result<Option<ComGenerationManifest>, String> {
    if !com_view.exists(COM_MANIFEST_FILE) {
        return Ok(None);
    }
    let content = com_view
        .read_to_string(COM_MANIFEST_FILE)
        .map_err(|error| {
            format!(
                "Failed to read {}: {error}",
                com_view.display_path(COM_MANIFEST_FILE).display()
            )
        })?;
    serde_json::from_str::<ComGenerationManifest>(&content)
        .map(Some)
        .map_err(|error| {
            format!(
                "Invalid COM generation manifest {}: {error}",
                com_view.display_path(COM_MANIFEST_FILE).display()
            )
        })
}

fn remove_empty_com_parents_view(
    com_view: &OutputView<'_>,
    mut current: Option<&Path>,
) -> Result<(), String> {
    while let Some(directory) = current {
        if directory.as_os_str().is_empty() {
            break;
        }
        if com_view.remove_dir_if_empty(directory)? {
            current = directory.parent();
        } else {
            break;
        }
    }
    Ok(())
}

pub(crate) const GENERATED_UNSAFE_PACKAGE_FILES: [&str; 8] = [
    "unsafe/index.js",
    "unsafe/index.mjs",
    "unsafe/index.d.ts",
    "unsafe/index.d.mts",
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

pub(crate) fn remove_generated_unsafe_package_files_view(
    com_view: &OutputView<'_>,
) -> Result<(), String> {
    for relative in GENERATED_UNSAFE_PACKAGE_FILES {
        if com_view.exists(relative) {
            com_view.remove_file(relative)?;
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn remove_generated_unsafe_package_files(com_output_dir: &Path) -> Result<(), String> {
    remove_generated_unsafe_package_files_view(&OutputView::direct(com_output_dir))
}

pub(crate) fn prepare_generated_unsafe_package_view(
    com_view: &OutputView<'_>,
    outputs: &[PlannedComRoot],
) -> Result<GeneratedUnsafePackagePlan, String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct ExistingSupport {
        schema_version: u32,
        interfaces: Vec<com::UnsafeInterfaceSupport>,
    }

    let support_rel = Path::new("unsafe").join("support.json");
    let mut supports = if com_view.exists(&support_rel) {
        let content = com_view.read_to_string(&support_rel).map_err(|error| {
            format!(
                "Failed to read {}: {error}",
                com_view.display_path(&support_rel).display()
            )
        })?;
        let existing: ExistingSupport = serde_json::from_str(&content).map_err(|error| {
            format!(
                "Invalid {}: {error}",
                com_view.display_path(&support_rel).display()
            )
        })?;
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
            remove_existing: com_view.exists(&support_rel),
        });
    }
    Ok(GeneratedUnsafePackagePlan {
        files: com::render_unsafe_package_files(&supports)?,
        remove_existing: false,
    })
}

#[cfg(test)]
pub(crate) fn prepare_generated_unsafe_package(
    com_output_dir: &Path,
    outputs: &[PlannedComRoot],
) -> Result<GeneratedUnsafePackagePlan, String> {
    prepare_generated_unsafe_package_view(&OutputView::direct(com_output_dir), outputs)
}

pub(crate) fn write_com_js_barrel_view(com_view: &OutputView<'_>) -> Result<(), String> {
    com_view.ensure_safe_parent(".dynwinrt-write-check")?;
    let mut modules: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut contents: BTreeMap<String, String> = BTreeMap::new();
    collect_com_barrel_modules_view(com_view, Path::new(""), &mut modules, &mut contents)?;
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
    if modules.is_empty() {
        index.push_str("export {};\n");
    }
    for path in [
        "index.js",
        "index.mjs",
        "index.d.ts",
        "index.d.mts",
        "package.json",
    ] {
        com_view.ensure_safe_destination(path)?;
    }
    com_view
        .write_str("index.js", &cjs_index)
        .map_err(|error| format!("Failed to write COM index.js: {error}"))?;
    com_view
        .write_str("index.mjs", &esm_index)
        .map_err(|error| format!("Failed to write COM index.mjs: {error}"))?;
    for path in ["index.d.ts", "index.d.mts"] {
        com_view
            .write_str(path, &index)
            .map_err(|error| format!("Failed to write COM {path}: {error}"))?;
    }

    let package = "{\n  \"type\": \"commonjs\",\n  \"sideEffects\": false\n}\n";
    com_view
        .write_str("package.json", package)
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

fn collect_com_barrel_modules_view(
    com_view: &OutputView<'_>,
    current: &Path,
    modules: &mut BTreeMap<String, BTreeSet<String>>,
    contents: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    let entries = com_view.read_dir(current).map_err(|error| {
        format!(
            "Failed to read COM output directory {}: {error}",
            com_view.display_path(current).display()
        )
    })?;
    let at_root = current.as_os_str().is_empty();
    for entry in entries {
        if entry.is_link {
            continue;
        }
        if entry.is_dir {
            if at_root && entry.file_name == std::ffi::OsStr::new("unsafe") {
                continue;
            }
            collect_com_barrel_modules_view(com_view, &entry.relative_path, modules, contents)?;
            continue;
        }
        let Some(file_name) = entry.file_name.to_str() else {
            continue;
        };
        if (at_root && (file_name == "index.js" || file_name == "_com_runtime.js"))
            || !file_name.ends_with(".js")
        {
            continue;
        }
        let module = entry
            .relative_path
            .to_string_lossy()
            .replace('\\', "/")
            .strip_suffix(".js")
            .expect("JavaScript suffix checked")
            .to_string();
        let content = com_view
            .read_to_string(&entry.relative_path)
            .map_err(|error| {
                format!(
                    "Failed to read {}: {error}",
                    com_view.display_path(&entry.relative_path).display()
                )
            })?;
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

pub(crate) fn has_com_output_view(com_view: &OutputView<'_>) -> Result<bool, String> {
    if let Some(manifest) = read_com_generation_manifest_view(com_view)? {
        if manifest.version != COM_MANIFEST_VERSION {
            return Err(format!(
                "Unsupported COM generation manifest version {} in {}; delete and regenerate the complete bindings directory",
                manifest.version,
                com_view.display_path(COM_MANIFEST_FILE).display()
            ));
        }
        return Ok(!manifest.roots.is_empty());
    }
    if com_view.is_file("index.d.ts") {
        return Err(format!(
            "Existing COM bindings in '{}' have no version {} generation manifest; delete and regenerate the complete bindings directory",
            com_view.logical_root().display(),
            COM_MANIFEST_VERSION
        ));
    }
    Ok(false)
}

#[cfg(test)]
pub(crate) fn has_com_output(com_output_dir: &Path) -> Result<bool, String> {
    has_com_output_view(&OutputView::direct(com_output_dir))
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_com_dir(label: &str) -> PathBuf {
        let id = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "dynwinrt-com-output-js-{label}-{}-{id}-{nonce}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn v6_manifest_fails_closed_and_preserves_existing_files() {
        let com_dir = temp_com_dir("v6-reject");
        let runtime_path = com_dir.join("_com_runtime.js");
        let iface_dir = com_dir.join("windows/win32/ui/shell");
        fs::create_dir_all(&iface_dir).unwrap();
        let iface_path = iface_dir.join("ITaskbarList.js");

        let runtime_before = "const { DynCom, __registerComProjection } = require(\"@microsoft/dynwinrt/com/unsafe\");\n";
        let iface_before = "const { DynCom } = require('@microsoft/dynwinrt/com/unsafe');\n";
        fs::write(&runtime_path, runtime_before).unwrap();
        fs::write(&iface_path, iface_before).unwrap();

        let v6_manifest = ComGenerationManifest {
            version: 6,
            roots: BTreeMap::from([(
                "Windows.Win32.UI.Shell.ITaskbarList".into(),
                BTreeSet::from([
                    "_com_runtime.js".into(),
                    "windows/win32/ui/shell/ITaskbarList.js".into(),
                ]),
            )]),
        };
        let manifest_path = com_dir.join(COM_MANIFEST_FILE);
        let manifest_before = format!("{}\n", serde_json::to_string_pretty(&v6_manifest).unwrap());
        fs::write(&manifest_path, &manifest_before).unwrap();

        let updated_roots = BTreeMap::from([(
            "Windows.Win32.UI.Shell.IShellLinkW".into(),
            BTreeSet::from([
                "_com_runtime.js".into(),
                "windows/win32/ui/shell/IShellLinkW.js".into(),
            ]),
        )]);
        let planned_files = BTreeMap::from([
            (
                "_com_runtime.js".into(),
                "const { DynCom, __registerComProjection } = require(\"@microsoft/dynwinrt/com/abi\");\n"
                    .into(),
            ),
            (
                "windows/win32/ui/shell/IShellLinkW.js".into(),
                "const { DynCom } = require('@microsoft/dynwinrt/com/abi');\n".into(),
            ),
        ]);

        let prepare_err =
            prepare_com_generation_manifest(&com_dir, &updated_roots, &planned_files).unwrap_err();
        assert!(
            prepare_err.contains("Unsupported COM generation manifest version 6")
                && prepare_err.contains("delete and regenerate"),
            "unexpected prepare error: {prepare_err}"
        );

        let has_err = has_com_output(&com_dir).unwrap_err();
        assert!(
            has_err.contains("Unsupported COM generation manifest version 6")
                && has_err.contains("delete and regenerate"),
            "unexpected has_com_output error: {has_err}"
        );

        // Existing files and manifest must remain completely untouched after fail-closed rejection.
        assert_eq!(fs::read_to_string(&manifest_path).unwrap(), manifest_before);
        assert_eq!(fs::read_to_string(&runtime_path).unwrap(), runtime_before);
        assert_eq!(fs::read_to_string(&iface_path).unwrap(), iface_before);
        assert!(!iface_dir.join("IShellLinkW.js").exists());

        fs::remove_dir_all(&com_dir).unwrap();
    }

    #[test]
    fn v7_manifest_fails_closed_and_preserves_existing_files() {
        let com_dir = temp_com_dir("v7-reject");
        let pod_dir = com_dir.join("windows/win32/foundation");
        fs::create_dir_all(&pod_dir).unwrap();
        let rect_path = pod_dir.join("RECT.js");
        let rect_before = "exports.createRECT = function createRECT() {};\n";
        fs::write(&rect_path, rect_before).unwrap();

        let v7_manifest = ComGenerationManifest {
            version: 7,
            roots: BTreeMap::from([(
                "Windows.Win32.UI.Shell.ITaskbarList3".into(),
                BTreeSet::from(["windows/win32/foundation/RECT.js".into()]),
            )]),
        };
        let manifest_path = com_dir.join(COM_MANIFEST_FILE);
        let manifest_before = format!("{}\n", serde_json::to_string_pretty(&v7_manifest).unwrap());
        fs::write(&manifest_path, &manifest_before).unwrap();

        let updated_roots = BTreeMap::from([(
            "Windows.Win32.UI.Shell.IShellLinkW".into(),
            BTreeSet::from(["windows/win32/ui/shell/IShellLinkW.js".into()]),
        )]);
        let planned_files = BTreeMap::from([(
            "windows/win32/ui/shell/IShellLinkW.js".into(),
            "exports.IShellLinkW = class {};\n".into(),
        )]);

        let prepare_err =
            prepare_com_generation_manifest(&com_dir, &updated_roots, &planned_files).unwrap_err();
        assert!(
            prepare_err.contains("Unsupported COM generation manifest version 7")
                && prepare_err.contains("delete and regenerate"),
            "unexpected prepare error: {prepare_err}"
        );

        let has_err = has_com_output(&com_dir).unwrap_err();
        assert!(
            has_err.contains("Unsupported COM generation manifest version 7")
                && has_err.contains("delete and regenerate"),
            "unexpected has_com_output error: {has_err}"
        );

        assert_eq!(fs::read_to_string(&manifest_path).unwrap(), manifest_before);
        assert_eq!(fs::read_to_string(&rect_path).unwrap(), rect_before);

        fs::remove_dir_all(&com_dir).unwrap();
    }

    #[test]
    fn v8_manifest_accepts_incremental_update_with_shared_runtime() {
        let com_dir = temp_com_dir("v8-accept");
        let runtime_content = "const { DynCom, __registerComProjection } = require(\"@microsoft/dynwinrt/com/abi\");\n";
        fs::write(com_dir.join("_com_runtime.js"), runtime_content).unwrap();

        let v8_manifest = ComGenerationManifest {
            version: COM_MANIFEST_VERSION,
            roots: BTreeMap::from([(
                "Windows.Win32.UI.Shell.ITaskbarList".into(),
                BTreeSet::from(["_com_runtime.js".into()]),
            )]),
        };
        assert_eq!(COM_MANIFEST_VERSION, 8);
        fs::write(
            com_dir.join(COM_MANIFEST_FILE),
            format!("{}\n", serde_json::to_string_pretty(&v8_manifest).unwrap()),
        )
        .unwrap();

        assert!(has_com_output(&com_dir).unwrap());
        let updated_roots = BTreeMap::from([(
            "Windows.Win32.UI.Shell.IShellLinkW".into(),
            BTreeSet::from(["_com_runtime.js".into()]),
        )]);
        let planned_files = BTreeMap::from([("_com_runtime.js".into(), runtime_content.into())]);
        let update =
            prepare_com_generation_manifest(&com_dir, &updated_roots, &planned_files).unwrap();
        assert_eq!(update.manifest.version, 8);
        assert_eq!(update.manifest.roots.len(), 2);

        fs::remove_dir_all(&com_dir).unwrap();
    }
}
