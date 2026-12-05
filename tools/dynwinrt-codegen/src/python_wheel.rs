// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Pure-Rust PEP 427 `.whl` writer for `dynwinrt-codegen generate --lang py --emit-wheel`.
//!
//! Produces standard, deterministic DEFLATE-compressed ZIP wheels directly from a
//! generated Python package directory without invoking Python or any external build frontend.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use miniz_oxide::deflate::compress_to_vec;
use sha2::{Digest, Sha256};

use dynwinrt_codegen::codegen::package::PythonDistributionMetadata;

#[cfg(windows)]
fn fs_path(path: &Path) -> PathBuf {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let text = abs.to_string_lossy();
    if text.len() >= 240 && !text.starts_with(r"\\?\") {
        if let Some(unc) = text.strip_prefix(r"\\") {
            return PathBuf::from(format!(r"\\?\UNC\{unc}"));
        }
        return PathBuf::from(format!(r"\\?\{text}"));
    }
    abs
}

#[cfg(not(windows))]
fn fs_path(path: &Path) -> PathBuf {
    path.to_path_buf()
}

/// Write `{dist}-{version}-{tag}.whl` into `<project_root>/dist/` and return its path.
pub(crate) fn emit_wheel(
    project_root: &Path,
    metadata: &PythonDistributionMetadata,
) -> Result<PathBuf, String> {
    let dist = normalize_dist_name(&metadata.distribution_name);
    let version = normalize_pep440_version(&metadata.package_version);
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

    let src_dir = project_root.join("src");
    let package_root = src_dir.join(&metadata.import_name);
    for dir in [&src_dir, &package_root] {
        let dir_fs = fs_path(dir);
        let meta = fs::symlink_metadata(&dir_fs).map_err(|error| {
            format!(
                "Cannot emit wheel: generated package directory '{}' cannot be inspected: {error}",
                dir.display()
            )
        })?;
        if super::is_link_or_reparse_point(&meta) {
            return Err(format!(
                "Refusing to emit wheel from linked directory '{}'",
                dir.display()
            ));
        }
        if !meta.is_dir() {
            return Err(format!(
                "Cannot emit wheel: generated package directory '{}' does not exist",
                dir.display()
            ));
        }
    }

    let mut files = BTreeMap::<String, Vec<u8>>::new();
    collect_package_files(
        &package_root,
        &package_root,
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
    let dist_dir = project_root.join("dist");
    let dist_dir_fs = fs_path(&dist_dir);
    let wheel_name = format!("{dist}-{version}-{file_tag}.whl");
    let wheel_path = dist_dir.join(&wheel_name);
    let wheel_path_fs = fs_path(&wheel_path);

    match fs::symlink_metadata(&dist_dir_fs) {
        Ok(meta) => {
            if super::is_link_or_reparse_point(&meta) {
                return Err(format!(
                    "Refusing to emit wheel into linked dist directory '{}'",
                    dist_dir.display()
                ));
            }
            if !meta.is_dir() {
                return Err(format!(
                    "Cannot emit wheel: '{}' exists and is not a directory",
                    dist_dir.display()
                ));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!("Failed to inspect {}: {error}", dist_dir.display()));
        }
    }

    // Validate all destination components against symlinks/junctions before writing.
    super::ensure_safe_generated_destination(&fs_path(project_root), &wheel_path_fs)?;
    if !dist_dir_fs.is_dir() {
        fs::create_dir_all(&dist_dir_fs)
            .map_err(|error| format!("Failed to create {}: {error}", dist_dir.display()))?;
    }

    // Remove stale wheels for this distribution (for example when switching between
    // pure py3-none-any and platform-tagged wheels) without touching unrelated files.
    let stale_prefix = format!("{dist}-");
    let mut existing = fs::read_dir(&dist_dir_fs)
        .map_err(|error| format!("Failed to read {}: {error}", dist_dir.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("Failed to read entry in {}: {error}", dist_dir.display()))?;
    existing.sort_by_key(|entry| entry.file_name());
    for entry in existing {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with(&stale_prefix)
            && name_str.ends_with(".whl")
            && name_str != wheel_name
        {
            let entry_path = entry.path();
            let entry_meta = fs::symlink_metadata(&entry_path).map_err(|error| {
                format!(
                    "Failed to inspect stale wheel {}: {error}",
                    entry_path.display()
                )
            })?;
            if super::is_link_or_reparse_point(&entry_meta) {
                return Err(format!(
                    "Refusing to remove linked wheel entry '{}'",
                    entry_path.display()
                ));
            }
            if entry_meta.is_file() {
                fs::remove_file(&entry_path).map_err(|error| {
                    format!(
                        "Failed to remove stale wheel {}: {error}",
                        entry_path.display()
                    )
                })?;
            }
        }
    }

    fs::write(&wheel_path_fs, zip_bytes)
        .map_err(|error| format!("Failed to write {}: {error}", wheel_path.display()))?;
    Ok(wheel_path)
}

fn collect_package_files(
    root: &Path,
    current: &Path,
    import_name: &str,
    out: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(), String> {
    let current_fs = fs_path(current);
    let mut entries = fs::read_dir(&current_fs)
        .map_err(|error| format!("Failed to read {}: {error}", current.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("Failed to read entry in {}: {error}", current.display()))?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let logical_path = current.join(&name);
        let entry_fs = fs_path(&logical_path);
        let metadata = fs::symlink_metadata(&entry_fs)
            .map_err(|error| format!("Failed to inspect {}: {error}", logical_path.display()))?;
        if super::is_link_or_reparse_point(&metadata) {
            return Err(format!(
                "Refusing to package linked entry '{}' into wheel",
                logical_path.display()
            ));
        }
        if metadata.is_dir() {
            if name_str == "__pycache__" {
                continue;
            }
            collect_package_files(root, &logical_path, import_name, out)?;
        } else if metadata.is_file() {
            if name_str.ends_with(".pyc") || name_str.ends_with(".pyo") {
                continue;
            }
            let relative = logical_path.strip_prefix(root).map_err(|error| {
                format!("Failed to normalize {}: {error}", logical_path.display())
            })?;
            let rel_posix = relative
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            let arcname = format!("{import_name}/{rel_posix}");
            let data = fs::read(&entry_fs)
                .map_err(|error| format!("Failed to read {}: {error}", logical_path.display()))?;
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

fn normalize_pep440_version(version: &str) -> String {
    if let Some((base, pre)) = version.split_once('-')
        && let Some((kind, number)) = pre.split_once('.')
        && !number.is_empty()
        && number.bytes().all(|b| b.is_ascii_digit())
    {
        let mapped = match kind.to_ascii_lowercase().as_str() {
            "alpha" => Some("a"),
            "beta" => Some("b"),
            "preview" | "pre" | "rc" => Some("rc"),
            _ => None,
        };
        if let Some(tag) = mapped {
            return format!("{base}{tag}{number}");
        }
    }
    version.to_string()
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
