// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Pure-Rust PEP 427 `.whl` writer for `dynwinrt-codegen generate --lang py --emit-wheel`.
//!
//! Produces standard, deterministic DEFLATE-compressed ZIP wheels directly from a
//! generated Python package directory without invoking Python or any external build frontend.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use miniz_oxide::deflate::compress_to_vec;
use sha2::{Digest, Sha256};

use dynwinrt_codegen::codegen::package::{
    PythonDistributionMetadata, normalize_pep440_version, render_python_native_root_init_py,
    render_python_native_root_init_pyi,
};

use crate::com_output_py::COM_PY_MANIFEST_FILE;
use crate::output_tx::OutputView;
use crate::win32_output_py::WIN32_PY_MANIFEST_FILE;

pub(crate) fn is_safe_wheel_filename(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', ':', '\0'])
        && name.ends_with(".whl")
}

/// Write `{dist}-{version}-{tag}.whl` into `<project_root>/dist/` and return its
/// relative path (`dist/<wheel_name>`).
/// If `previous_emitted_wheel` is supplied and differs from the newly emitted wheel name,
/// removes only that previously generator-owned wheel file without touching arbitrary
/// user or other-version wheels in `dist/`.
pub(crate) fn emit_wheel(
    project_root: &OutputView<'_>,
    metadata: &PythonDistributionMetadata,
    previous_emitted_wheel: Option<&str>,
) -> Result<PathBuf, String> {
    let dist = normalize_dist_name(&metadata.distribution_name);
    let version = normalize_pep440_version(&metadata.package_version)?;
    let top_levels = metadata.top_level_packages()?;
    let (pure, wheel_tags, file_tag) = if metadata.platform_tags.is_empty() {
        (
            true,
            vec!["py3-none-any".to_string()],
            "py3-none-any".to_string(),
        )
    } else {
        (
            false,
            metadata
                .platform_tags
                .iter()
                .map(|p| format!("py3-none-{p}"))
                .collect::<Vec<_>>(),
            format!("py3-none-{}", metadata.platform_tags.join(".")),
        )
    };

    let mut files = BTreeMap::<String, Vec<u8>>::new();
    let mut seen_ci = BTreeSet::<String>::new();
    if metadata.has_winrt_package {
        let src_rel = PathBuf::from("src");
        let package_rel = src_rel.join(&metadata.import_name);
        for dir in [&src_rel, &package_rel] {
            let meta = project_root.symlink_metadata(dir).map_err(|error| {
                format!(
                    "Cannot emit wheel: generated package directory '{}' cannot be inspected: {error}",
                    project_root.display_path(dir).display()
                )
            })?;
            if super::is_link_or_reparse_point(&meta) {
                return Err(format!(
                    "Refusing to emit wheel from linked directory '{}'",
                    project_root.display_path(dir).display()
                ));
            }
            if !meta.is_dir() {
                return Err(format!(
                    "Cannot emit wheel: generated package directory '{}' does not exist",
                    project_root.display_path(dir).display()
                ));
            }
        }
        let init_rel = package_rel.join("__init__.py");
        let init_meta = project_root.symlink_metadata(&init_rel).map_err(|error| {
            format!(
                "Cannot emit wheel: package entrypoint '{}' cannot be inspected: {error}",
                project_root.display_path(&init_rel).display()
            )
        })?;
        if super::is_link_or_reparse_point(&init_meta) {
            return Err(format!(
                "Refusing to emit wheel from linked package entrypoint '{}'",
                project_root.display_path(&init_rel).display()
            ));
        }
        if !init_meta.is_file() {
            return Err(format!(
                "Cannot emit wheel: package entrypoint '{}' is not a regular file",
                project_root.display_path(&init_rel).display()
            ));
        }
        if metadata.include_com_package {
            check_mixed_com_collision(project_root, &package_rel, &metadata.import_name)?;
        }
        if metadata.include_win32_package {
            check_mixed_win32_collision(project_root, &package_rel, &metadata.import_name)?;
        }
        collect_package_files(
            project_root,
            &package_rel,
            &package_rel,
            &metadata.import_name,
            &[],
            &[],
            &mut files,
            &mut seen_ci,
        )?;
    }

    if metadata.include_com_package {
        let com_rel = PathBuf::from("com");
        let com_meta = project_root.symlink_metadata(&com_rel).map_err(|error| {
            format!(
                "Cannot emit wheel: generated COM package directory '{}' cannot be inspected: {error}",
                project_root.display_path(&com_rel).display()
            )
        })?;
        if super::is_link_or_reparse_point(&com_meta) {
            return Err(format!(
                "Refusing to emit wheel from linked directory '{}'",
                project_root.display_path(&com_rel).display()
            ));
        }
        if !com_meta.is_dir() {
            return Err(format!(
                "Cannot emit wheel: generated COM package directory '{}' does not exist",
                project_root.display_path(&com_rel).display()
            ));
        }
        for (required_name, role) in [
            (COM_PY_MANIFEST_FILE, "COM generation manifest"),
            ("__init__.py", "COM package entrypoint"),
        ] {
            let req_rel = com_rel.join(required_name);
            let req_meta = project_root.symlink_metadata(&req_rel).map_err(|error| {
                format!(
                    "Cannot emit wheel: {role} '{}' cannot be inspected: {error}",
                    project_root.display_path(&req_rel).display()
                )
            })?;
            if super::is_link_or_reparse_point(&req_meta) {
                return Err(format!(
                    "Refusing to emit wheel from linked {role} '{}'",
                    project_root.display_path(&req_rel).display()
                ));
            }
            if !req_meta.is_file() {
                return Err(format!(
                    "Cannot emit wheel: {role} '{}' is not a regular file",
                    project_root.display_path(&req_rel).display()
                ));
            }
        }
        let com_prefix = format!("{}/com", metadata.import_name);
        collect_package_files(
            project_root,
            &com_rel,
            &com_rel,
            &com_prefix,
            &[COM_PY_MANIFEST_FILE],
            &[],
            &mut files,
            &mut seen_ci,
        )?;
    }

    if metadata.include_win32_package {
        let win32_rel = PathBuf::from("win32");
        let win32_meta = project_root.symlink_metadata(&win32_rel).map_err(|error| {
            format!(
                "Cannot emit wheel: generated Win32 package directory '{}' cannot be inspected: {error}",
                project_root.display_path(&win32_rel).display()
            )
        })?;
        if super::is_link_or_reparse_point(&win32_meta) {
            return Err(format!(
                "Refusing to emit wheel from linked directory '{}'",
                project_root.display_path(&win32_rel).display()
            ));
        }
        if !win32_meta.is_dir() {
            return Err(format!(
                "Cannot emit wheel: generated Win32 package directory '{}' does not exist",
                project_root.display_path(&win32_rel).display()
            ));
        }
        for (required_name, role) in [
            (WIN32_PY_MANIFEST_FILE, "Win32 generation manifest"),
            ("__init__.py", "Win32 package entrypoint"),
        ] {
            let req_rel = win32_rel.join(required_name);
            let req_meta = project_root.symlink_metadata(&req_rel).map_err(|error| {
                format!(
                    "Cannot emit wheel: {role} '{}' cannot be inspected: {error}",
                    project_root.display_path(&req_rel).display()
                )
            })?;
            if super::is_link_or_reparse_point(&req_meta) {
                return Err(format!(
                    "Refusing to emit wheel from linked {role} '{}'",
                    project_root.display_path(&req_rel).display()
                ));
            }
            if !req_meta.is_file() {
                return Err(format!(
                    "Cannot emit wheel: {role} '{}' is not a regular file",
                    project_root.display_path(&req_rel).display()
                ));
            }
        }
        let win32_prefix = format!("{}/win32", metadata.import_name);
        collect_package_files(
            project_root,
            &win32_rel,
            &win32_rel,
            &win32_prefix,
            &[WIN32_PY_MANIFEST_FILE],
            &[],
            &mut files,
            &mut seen_ci,
        )?;
    }

    if !metadata.has_winrt_package
        && (metadata.include_com_package || metadata.include_win32_package)
    {
        let root_init_py = render_python_native_root_init_py(
            metadata.include_com_package,
            metadata.include_win32_package,
        );
        insert_wheel_file(
            &mut files,
            &mut seen_ci,
            format!("{}/__init__.py", metadata.import_name),
            root_init_py.into_bytes(),
        )?;
        let com_prefix = format!("{}/com", metadata.import_name);
        let win32_prefix = format!("{}/win32", metadata.import_name);
        let has_pyi = (metadata.include_com_package
            && files.contains_key(&format!("{com_prefix}/__init__.pyi")))
            || (metadata.include_win32_package
                && files.contains_key(&format!("{win32_prefix}/__init__.pyi")));
        if has_pyi {
            let root_init_pyi = render_python_native_root_init_pyi(
                metadata.include_com_package,
                metadata.include_win32_package,
            );
            insert_wheel_file(
                &mut files,
                &mut seen_ci,
                format!("{}/__init__.pyi", metadata.import_name),
                root_init_pyi.into_bytes(),
            )?;
        }
        let has_py_typed = (metadata.include_com_package
            && files.contains_key(&format!("{com_prefix}/py.typed")))
            || (metadata.include_win32_package
                && files.contains_key(&format!("{win32_prefix}/py.typed")));
        if has_py_typed {
            insert_wheel_file(
                &mut files,
                &mut seen_ci,
                format!("{}/py.typed", metadata.import_name),
                Vec::new(),
            )?;
        }
    }

    let dist_info = format!("{dist}-{version}.dist-info");
    let metadata_text = format!(
        "Metadata-Version: 2.1\n\
         Name: {}\n\
         Version: {version}\n\
         Requires-Python: {}\n\
         Requires-Dist: {}\n",
        metadata.distribution_name, metadata.requires_python, metadata.runtime_dependency
    );
    let mut wheel_meta = format!(
        "Wheel-Version: 1.0\n\
         Generator: dynwinrt-codegen\n\
         Root-Is-Purelib: {}\n",
        if pure { "true" } else { "false" }
    );
    for tag in &wheel_tags {
        wheel_meta.push_str(&format!("Tag: {tag}\n"));
    }

    let mut entries: Vec<(String, Vec<u8>)> = files.into_iter().collect();
    entries.push((format!("{dist_info}/METADATA"), metadata_text.into_bytes()));
    entries.push((format!("{dist_info}/WHEEL"), wheel_meta.into_bytes()));
    entries.push((
        format!("{dist_info}/top_level.txt"),
        format!("{}\n", top_levels.join("\n")).into_bytes(),
    ));
    let entry_points_text = metadata.render_entry_points_txt();
    if !entry_points_text.is_empty() {
        entries.push((
            format!("{dist_info}/entry_points.txt"),
            entry_points_text.into_bytes(),
        ));
    }

    let mut record = String::new();
    for (arcname, data) in &entries {
        let hash = urlsafe_base64_nopad(&Sha256::digest(data));
        let quoted = csv_escape_arcname(arcname);
        record.push_str(&format!("{quoted},sha256={hash},{}\n", data.len()));
    }
    record.push_str(&format!("{dist_info}/RECORD,,\n"));
    entries.push((format!("{dist_info}/RECORD"), record.into_bytes()));

    let zip_bytes = build_zip(&entries)?;
    let dist_rel = PathBuf::from("dist");
    let wheel_name = format!("{dist}-{version}-{file_tag}.whl");
    let wheel_rel = dist_rel.join(&wheel_name);

    match project_root.symlink_metadata(&dist_rel) {
        Ok(meta) => {
            if super::is_link_or_reparse_point(&meta) {
                return Err(format!(
                    "Refusing to emit wheel into linked dist directory '{}'",
                    project_root.display_path(&dist_rel).display()
                ));
            }
            if !meta.is_dir() {
                return Err(format!(
                    "Cannot emit wheel: '{}' exists and is not a directory",
                    project_root.display_path(&dist_rel).display()
                ));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "Failed to inspect {}: {error}",
                project_root.display_path(&dist_rel).display()
            ));
        }
    }

    // Validate all destination components against symlinks/junctions before writing.
    project_root.ensure_safe_destination(&wheel_rel)?;
    if !project_root.is_dir(&dist_rel) {
        project_root.create_dir_all(&dist_rel)?;
    }

    // Remove only the previously recorded generator-owned wheel (for example when
    // switching between pure py3-none-any and platform-tagged wheels), never arbitrary
    // user or other-release wheels placed under dist/.
    if let Some(prev_name) = previous_emitted_wheel
        && prev_name != wheel_name
    {
        if !is_safe_wheel_filename(prev_name) {
            return Err(format!(
                "Invalid recorded emitted_wheel filename {prev_name:?}"
            ));
        }
        let prev_rel = dist_rel.join(prev_name);
        match project_root.symlink_metadata(&prev_rel) {
            Ok(prev_meta) => {
                if super::is_link_or_reparse_point(&prev_meta) {
                    return Err(format!(
                        "Refusing to remove linked wheel entry '{}'",
                        project_root.display_path(&prev_rel).display()
                    ));
                }
                if prev_meta.is_file() {
                    project_root.remove_file(&prev_rel).map_err(|error| {
                        format!(
                            "Failed to remove previously emitted wheel {}: {error}",
                            project_root.display_path(&prev_rel).display()
                        )
                    })?;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "Failed to inspect previously emitted wheel {}: {error}",
                    project_root.display_path(&prev_rel).display()
                ));
            }
        }
    }

    project_root.write_bytes(&wheel_rel, &zip_bytes)?;
    Ok(wheel_rel)
}

pub(crate) fn check_mixed_com_collision(
    project_root: &OutputView<'_>,
    package_rel: &Path,
    import_name: &str,
) -> Result<(), String> {
    if !project_root.is_dir(package_rel) {
        return Ok(());
    }
    for entry in project_root.read_dir(package_rel)? {
        let name = entry.file_name.to_string_lossy();
        if name.eq_ignore_ascii_case("com")
            || name.eq_ignore_ascii_case("com.py")
            || name.eq_ignore_ascii_case("com.pyi")
        {
            return Err(format!(
                "Cannot package mixed WinRT + Classic COM bindings: WinRT package '{}' already \
                 contains '{}', which collides with the packaged '{import_name}.com' subpackage",
                project_root.display_path(package_rel).display(),
                name
            ));
        }
    }
    Ok(())
}

pub(crate) fn check_mixed_win32_collision(
    project_root: &OutputView<'_>,
    package_rel: &Path,
    import_name: &str,
) -> Result<(), String> {
    if !project_root.is_dir(package_rel) {
        return Ok(());
    }
    for entry in project_root.read_dir(package_rel)? {
        let name = entry.file_name.to_string_lossy();
        if name.eq_ignore_ascii_case("win32")
            || name.eq_ignore_ascii_case("win32.py")
            || name.eq_ignore_ascii_case("win32.pyi")
        {
            return Err(format!(
                "Cannot package mixed WinRT + Flat Win32 bindings: WinRT package '{}' already \
                 contains '{}', which collides with the packaged '{import_name}.win32' subpackage",
                project_root.display_path(package_rel).display(),
                name
            ));
        }
    }
    Ok(())
}

fn insert_wheel_file(
    out: &mut BTreeMap<String, Vec<u8>>,
    seen_ci: &mut BTreeSet<String>,
    arcname: String,
    data: Vec<u8>,
) -> Result<(), String> {
    if !seen_ci.insert(arcname.to_ascii_lowercase()) || out.insert(arcname.clone(), data).is_some()
    {
        return Err(format!("Duplicate wheel archive entry '{arcname}'"));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn collect_package_files(
    project_root: &OutputView<'_>,
    package_root: &Path,
    current: &Path,
    archive_prefix: &str,
    exclude_root_files: &[&str],
    exclude_root_dirs: &[&str],
    out: &mut BTreeMap<String, Vec<u8>>,
    seen_ci: &mut BTreeSet<String>,
) -> Result<(), String> {
    let at_root = current == package_root;
    let entries = project_root.read_dir(current)?;
    for entry in entries {
        let name_str = entry.file_name.to_string_lossy();
        let logical_rel = &entry.relative_path;
        if entry.is_link {
            return Err(format!(
                "Refusing to package linked entry '{}' into wheel",
                project_root.display_path(logical_rel).display()
            ));
        }
        if entry.is_dir {
            if name_str == "__pycache__" {
                continue;
            }
            if at_root && exclude_root_dirs.iter().any(|dir| *dir == name_str) {
                continue;
            }
            collect_package_files(
                project_root,
                package_root,
                logical_rel,
                archive_prefix,
                exclude_root_files,
                exclude_root_dirs,
                out,
                seen_ci,
            )?;
        } else if entry.is_file {
            if name_str.ends_with(".pyc") || name_str.ends_with(".pyo") {
                continue;
            }
            if at_root && exclude_root_files.iter().any(|file| *file == name_str) {
                continue;
            }
            let relative = logical_rel.strip_prefix(package_root).map_err(|error| {
                format!(
                    "Failed to normalize {}: {error}",
                    project_root.display_path(logical_rel).display()
                )
            })?;
            let rel_posix = relative
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            let arcname = format!("{archive_prefix}/{rel_posix}");
            let data = project_root.read(logical_rel).map_err(|error| {
                format!(
                    "Failed to read {}: {error}",
                    project_root.display_path(logical_rel).display()
                )
            })?;
            insert_wheel_file(out, seen_ci, arcname, data).map_err(|error| {
                format!(
                    "{error} while packaging '{}'",
                    project_root.display_path(logical_rel).display()
                )
            })?;
        }
    }
    Ok(())
}

fn normalize_dist_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut prev_sep = false;
    for ch in name.chars() {
        if matches!(ch, '-' | '_' | '.') {
            if !prev_sep {
                out.push('_');
                prev_sep = true;
            }
        } else {
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        }
    }
    out
}

fn csv_escape_arcname(name: &str) -> String {
    if name.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", name.replace('"', "\"\""))
    } else {
        name.to_string()
    }
}

fn urlsafe_base64_nopad(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity((bytes.len() * 4).div_ceil(3));
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        }
    }
    out
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

/// Deterministic PKZIP archive using DEFLATE (method 8) with STORED fallback
/// when compression does not reduce size.
fn build_zip(entries: &[(String, Vec<u8>)]) -> Result<Vec<u8>, String> {
    if entries.len() > u16::MAX as usize {
        return Err(format!(
            "Wheel entry count ({}) exceeds ZIP32 limit",
            entries.len()
        ));
    }
    // 2020-01-01 00:00:00 in MS-DOS date/time format
    const DOS_TIME: u16 = 0;
    const DOS_DATE: u16 = ((2020 - 1980) << 9) | (1 << 5) | 1;
    const EXTERNAL_ATTR: u32 = 0o100644 << 16;

    let mut out = Vec::new();
    let mut central = Vec::new();

    for (name, data) in entries {
        let name_bytes = name.as_bytes();
        let name_len = u16::try_from(name_bytes.len())
            .map_err(|_| format!("Wheel archive path too long: {name}"))?;
        let uncompressed_size = u32::try_from(data.len())
            .map_err(|_| format!("Wheel entry exceeds 4 GiB ZIP32 limit: {name}"))?;
        let compressed = compress_to_vec(data, 6);
        let (method, payload): (u16, &[u8]) = if compressed.len() < data.len() {
            (8, compressed.as_slice())
        } else {
            (0, data.as_slice())
        };
        let compressed_size = u32::try_from(payload.len())
            .map_err(|_| format!("Wheel entry exceeds 4 GiB ZIP32 limit: {name}"))?;
        let local_offset = u32::try_from(out.len())
            .map_err(|_| "Wheel archive exceeds 4 GiB ZIP32 limit".to_string())?;
        let checksum = crc32(data);

        // Local file header (30 bytes + name + payload)
        out.extend_from_slice(&0x0403_4b50_u32.to_le_bytes());
        out.extend_from_slice(&20_u16.to_le_bytes()); // version needed: 2.0
        out.extend_from_slice(&0x0800_u16.to_le_bytes()); // UTF-8 filename flag
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&DOS_TIME.to_le_bytes());
        out.extend_from_slice(&DOS_DATE.to_le_bytes());
        out.extend_from_slice(&checksum.to_le_bytes());
        out.extend_from_slice(&compressed_size.to_le_bytes());
        out.extend_from_slice(&uncompressed_size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(payload);

        // Central directory header (46 bytes + name)
        central.extend_from_slice(&0x0201_4b50_u32.to_le_bytes());
        central.extend_from_slice(&((3_u16 << 8) | 20_u16).to_le_bytes()); // version made by: Unix 2.0
        central.extend_from_slice(&20_u16.to_le_bytes()); // version needed: 2.0
        central.extend_from_slice(&0x0800_u16.to_le_bytes()); // UTF-8 filename flag
        central.extend_from_slice(&method.to_le_bytes());
        central.extend_from_slice(&DOS_TIME.to_le_bytes());
        central.extend_from_slice(&DOS_DATE.to_le_bytes());
        central.extend_from_slice(&checksum.to_le_bytes());
        central.extend_from_slice(&compressed_size.to_le_bytes());
        central.extend_from_slice(&uncompressed_size.to_le_bytes());
        central.extend_from_slice(&name_len.to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes()); // extra len
        central.extend_from_slice(&0_u16.to_le_bytes()); // comment len
        central.extend_from_slice(&0_u16.to_le_bytes()); // disk number
        central.extend_from_slice(&0_u16.to_le_bytes()); // internal attr
        central.extend_from_slice(&EXTERNAL_ATTR.to_le_bytes());
        central.extend_from_slice(&local_offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }

    let central_offset = u32::try_from(out.len())
        .map_err(|_| "Wheel archive exceeds 4 GiB ZIP32 limit".to_string())?;
    let central_size = u32::try_from(central.len())
        .map_err(|_| "Wheel central directory exceeds ZIP32 limit".to_string())?;
    let count = entries.len() as u16;

    out.extend_from_slice(&central);

    // End of central directory record (22 bytes)
    out.extend_from_slice(&0x0605_4b50_u32.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes()); // disk number
    out.extend_from_slice(&0_u16.to_le_bytes()); // central dir disk
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&central_size.to_le_bytes());
    out.extend_from_slice(&central_offset.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes()); // comment len

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dynwinrt_codegen::codegen::package::PythonPackageManifestInput;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEST: AtomicU64 = AtomicU64::new(0);

    fn temp_project(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "dynwinrt-wheel-{tag}-{}-{}",
            std::process::id(),
            NEXT_TEST.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src/demo_pkg")).unwrap();
        fs::write(dir.join("src/demo_pkg/__init__.py"), "# demo\n").unwrap();
        dir
    }

    fn demo_metadata(version: &str) -> PythonDistributionMetadata {
        PythonDistributionMetadata::new(
            &PythonPackageManifestInput {
                distribution_name: "demo-pkg",
                import_name: "demo_pkg",
                package_version: version,
                runtime_version: "0.1.0",
                namespace_packages: &[],
            },
            false,
            &[],
        )
    }

    #[test]
    fn emit_wheel_rejects_invalid_pep440_versions_and_normalizes_prerelease_tags() {
        let root = temp_project("ver");
        let view = OutputView::direct(&root);
        let bad = emit_wheel(&view, &demo_metadata("0.1.0-foo.1"), None);
        assert!(bad.is_err(), "expected error for invalid PEP 440 version");
        assert!(
            bad.unwrap_err().contains("Invalid PEP 440 version"),
            "expected clear PEP 440 error"
        );

        let dev_whl = emit_wheel(&view, &demo_metadata("0.1.0-dev.1"), None).unwrap();
        assert_eq!(
            dev_whl.file_name().unwrap().to_string_lossy(),
            "demo_pkg-0.1.0.dev1-py3-none-any.whl"
        );

        let post_whl = emit_wheel(
            &view,
            &demo_metadata("0.1.0-1"),
            Some("demo_pkg-0.1.0.dev1-py3-none-any.whl"),
        )
        .unwrap();
        assert_eq!(
            post_whl.file_name().unwrap().to_string_lossy(),
            "demo_pkg-0.1.0.post1-py3-none-any.whl"
        );
        assert!(
            !root.join(&dev_whl).exists(),
            "previous owned wheel should be removed"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn emit_wheel_refuses_linked_entries_inside_package_source_nontransactional() {
        let root = temp_project("link");
        let view = OutputView::direct(&root);
        let outside_dir = std::env::temp_dir().join(format!(
            "dynwinrt-wheel-outside-{}-{}",
            std::process::id(),
            NEXT_TEST.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&outside_dir);
        fs::create_dir_all(&outside_dir).unwrap();
        let outside_file = outside_dir.join("secret.py");
        fs::write(&outside_file, "SECRET = 1\n").unwrap();

        let file_link = root.join("src").join("demo_pkg").join("linked_file.py");
        if std::os::windows::fs::symlink_file(&outside_file, &file_link).is_ok() {
            let err = emit_wheel(&view, &demo_metadata("0.1.0"), None).unwrap_err();
            assert!(
                err.contains("Refusing to package linked entry"),
                "unexpected error: {err}"
            );
            fs::remove_file(&file_link).unwrap();
        }

        let dir_link = root.join("src").join("demo_pkg").join("linked_sub");
        let status = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&dir_link)
            .arg(&outside_dir)
            .output()
            .unwrap();
        assert!(
            status.status.success(),
            "mklink /J failed: {}",
            String::from_utf8_lossy(&status.stderr)
        );
        let err = emit_wheel(&view, &demo_metadata("0.1.0"), None).unwrap_err();
        assert!(
            err.contains("Refusing to package linked entry"),
            "unexpected error: {err}"
        );
        let _ = fs::remove_dir(&dir_link);
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&outside_dir);
    }

    #[test]
    fn emit_wheel_packages_com_only_under_import_name_and_rejects_mixed_com_subpackage_collision() {
        let root = std::env::temp_dir().join(format!(
            "dynwinrt-wheel-com-only-{}-{}",
            std::process::id(),
            NEXT_TEST.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("com/windows/win32/system/com")).unwrap();
        fs::create_dir_all(root.join("com/unsafe")).unwrap();
        fs::create_dir_all(root.join("com/__pycache__")).unwrap();
        fs::write(root.join("com/__init__.py"), "# Generated\n").unwrap();
        fs::write(root.join("com/__init__.pyi"), "# Generated\n").unwrap();
        fs::write(root.join("com/_com_runtime.py"), "# Generated\n").unwrap();
        fs::write(root.join("com/py.typed"), "").unwrap();
        fs::write(
            root.join("com").join(COM_PY_MANIFEST_FILE),
            "{\"version\":1,\"pyi\":true,\"owns_py_typed\":true,\"roots\":{}}\n",
        )
        .unwrap();
        fs::write(
            root.join("com/windows/win32/system/com/i_malloc.py"),
            "# Generated\nclass IMalloc: ...\n",
        )
        .unwrap();
        fs::write(root.join("com/unsafe/raw.py"), "# excluded\n").unwrap();
        fs::write(root.join("com/__pycache__/cached.pyc"), b"pyc").unwrap();

        let view = OutputView::direct(&root);
        let com_meta = PythonDistributionMetadata::with_packages(
            &PythonPackageManifestInput {
                distribution_name: "demo-com",
                import_name: "demo_com",
                package_version: "0.1.0-preview.25",
                runtime_version: "0.1.0-preview.25",
                namespace_packages: &[],
            },
            false,
            &[],
            false,
            true,
        );
        let whl_rel = emit_wheel(&view, &com_meta, None).unwrap();
        assert_eq!(
            whl_rel.file_name().unwrap().to_string_lossy(),
            "demo_com-0.1.0rc25-py3-none-any.whl"
        );
        assert!(com_meta.entry_points.is_empty());
        assert_eq!(com_meta.top_level_packages().unwrap(), vec!["demo_com"]);

        // Mixed WinRT + Classic COM where src/<import_name>/com already exists must fail closed.
        fs::create_dir_all(root.join("src/demo_com/com")).unwrap();
        fs::write(root.join("src/demo_com/__init__.py"), "# Generated\n").unwrap();
        fs::write(root.join("src/demo_com/com/__init__.py"), "# WinRT Com\n").unwrap();
        let colliding = PythonDistributionMetadata::with_packages(
            &PythonPackageManifestInput {
                distribution_name: "demo-com",
                import_name: "demo_com",
                package_version: "0.1.0",
                runtime_version: "0.1.0",
                namespace_packages: &[],
            },
            false,
            &[],
            true,
            true,
        );
        let err = emit_wheel(&view, &colliding, None).unwrap_err();
        assert!(
            err.contains("collides with the packaged 'demo_com.com' subpackage"),
            "expected collision diagnostic: {err}"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn emit_wheel_refuses_linked_entries_inside_com_package() {
        let root = std::env::temp_dir().join(format!(
            "dynwinrt-wheel-com-link-{}-{}",
            std::process::id(),
            NEXT_TEST.fetch_add(1, Ordering::Relaxed)
        ));
        let outside = std::env::temp_dir().join(format!(
            "dynwinrt-wheel-com-outside-{}-{}",
            std::process::id(),
            NEXT_TEST.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&outside);
        fs::create_dir_all(root.join("com")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(root.join("com/__init__.py"), "# Generated\n").unwrap();
        fs::write(
            root.join("com").join(COM_PY_MANIFEST_FILE),
            "{\"version\":1,\"pyi\":true,\"owns_py_typed\":true,\"roots\":{}}\n",
        )
        .unwrap();
        fs::write(outside.join("secret.py"), "SECRET = 1\n").unwrap();

        let dir_link = root.join("com").join("linked_dir");
        let status = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&dir_link)
            .arg(&outside)
            .output()
            .unwrap();
        assert!(status.status.success());

        let view = OutputView::direct(&root);
        let com_meta = PythonDistributionMetadata::with_packages(
            &PythonPackageManifestInput {
                distribution_name: "linked-com",
                import_name: "linked_com",
                package_version: "0.1.0",
                runtime_version: "0.1.0",
                namespace_packages: &[],
            },
            false,
            &[],
            false,
            true,
        );
        let err = emit_wheel(&view, &com_meta, None).unwrap_err();
        assert!(
            err.contains("Refusing to package linked entry"),
            "unexpected error: {err}"
        );
        let _ = fs::remove_dir(&dir_link);
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&outside);
    }
}
