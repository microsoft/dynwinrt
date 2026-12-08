// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Pure-Rust PEP 427 `.whl` writer for `dynwinrt-codegen generate --lang py --emit-wheel`.
//!
//! Produces standard, deterministic DEFLATE-compressed ZIP wheels directly from a
//! generated Python package directory without invoking Python or any external build frontend.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use miniz_oxide::deflate::compress_to_vec;
use sha2::{Digest, Sha256};

use dynwinrt_codegen::codegen::package::{PythonDistributionMetadata, normalize_pep440_version};

use crate::output_tx::OutputView;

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

    let mut files = BTreeMap::<String, Vec<u8>>::new();
    collect_package_files(
        project_root,
        &package_rel,
        &package_rel,
        &metadata.import_name,
        &mut files,
    )?;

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
        format!("{}\n", metadata.import_name).into_bytes(),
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

fn collect_package_files(
    project_root: &OutputView<'_>,
    package_root: &Path,
    current: &Path,
    import_name: &str,
    out: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(), String> {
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
            collect_package_files(project_root, package_root, logical_rel, import_name, out)?;
        } else if entry.is_file {
            if name_str.ends_with(".pyc") || name_str.ends_with(".pyo") {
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
            let arcname = format!("{import_name}/{rel_posix}");
            let data = project_root.read(logical_rel).map_err(|error| {
                format!(
                    "Failed to read {}: {error}",
                    project_root.display_path(logical_rel).display()
                )
            })?;
            out.insert(arcname, data);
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
}
