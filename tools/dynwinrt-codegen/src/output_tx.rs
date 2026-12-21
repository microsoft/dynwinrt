// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Atomic, crash-recoverable output transactions using a read-only base + delta
//! overlay (`OutputView`) and journaled `O(Changed)` commit.
//!
//! Prior to `commit()`, `final_dir` is strictly immutable: zero files are copied
//! or hard-linked into `stage_dir`, and every write/delete is isolated to
//! `stage_dir` plus an in-memory tombstone table. On `commit()`, the transaction
//! either applies the small delta into `backup_dir` (saving overwritten/deleted
//! originals under `stage_dir/.dynwinrt-undo/` with a process-crash-atomic
//! temp-file `sync_all()` + rename journal) or moves minimal disjoint untouched
//! subtrees from `backup_dir` into `stage_dir`, then publishes via an atomic
//! O(1) directory rename.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::hash::{BuildHasher, Hash, Hasher};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use dynwinrt_codegen::codegen::com;
use serde::{Deserialize, Serialize};

use crate::com_output_js::{COM_MANIFEST_FILE, ComGenerationManifest};
use crate::com_output_py::{COM_PY_MANIFEST_FILE, ComPyGenerationManifest};
use crate::{PYTHON_GENERATED_INVENTORY, parallel_map_indexed};

pub(crate) const OUTPUT_TRANSACTION_OWNER: &str = ".dynwinrt-transaction-owner";
pub(crate) const PARALLEL_STAGE_WRITE_THRESHOLD: usize = 16;
const OUTPUT_TRANSACTION_JOURNAL: &str = ".dynwinrt-commit-journal.json";
const OUTPUT_TRANSACTION_JOURNAL_TMP: &str = ".dynwinrt-commit-journal.tmp";
const OUTPUT_TRANSACTION_UNDO_DIR: &str = ".dynwinrt-undo";
const RESERVED_TRANSACTION_CONTROL_NAMES: &[&str] = &[
    OUTPUT_TRANSACTION_OWNER,
    OUTPUT_TRANSACTION_JOURNAL,
    OUTPUT_TRANSACTION_JOURNAL_TMP,
    OUTPUT_TRANSACTION_UNDO_DIR,
];

#[derive(Debug, Clone)]
pub(crate) struct RetainedLink {
    pub(crate) relative_path: PathBuf,
    pub(crate) display_path: String,
    pub(crate) windows_key: String,
}

#[derive(Debug, Clone)]
pub(crate) struct BaseFileEntry {
    pub(crate) relative_path: PathBuf,
    pub(crate) display_path: String,
    pub(crate) len: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct BaseDirEntry {
    pub(crate) relative_path: PathBuf,
    pub(crate) display_path: String,
}

#[derive(Debug, Clone)]
pub(crate) struct BaseChildEntry {
    pub(crate) file_name: OsString,
    pub(crate) display_path: String,
    pub(crate) windows_key: String,
    pub(crate) is_dir: bool,
    pub(crate) is_link: bool,
}

#[derive(Debug, Default)]
pub(crate) struct BaseIndex {
    pub(crate) files: BTreeMap<String, BaseFileEntry>,
    pub(crate) dirs: BTreeMap<String, BaseDirEntry>,
    pub(crate) links: BTreeMap<String, RetainedLink>,
    pub(crate) children_by_dir: HashMap<String, Vec<BaseChildEntry>>,
}

#[derive(Debug, Default, Clone)]
struct TombstoneState {
    files: BTreeMap<String, PathBuf>,
    dirs: BTreeMap<String, PathBuf>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
enum CommitJournal {
    DeltaIntoBackup(DeltaCommitJournal),
    UntouchedIntoStage { moves: Vec<String> },
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct DeltaCommitJournal {
    deleted_files: Vec<String>,
    deleted_dirs: Vec<String>,
    created_dirs: Vec<String>,
    replaced_entries: Vec<ReplacedEntry>,
    created_files: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct ReplacedEntry {
    backup_rel: String,
    stage_rel: String,
}

#[derive(Debug, Clone)]
pub(crate) struct OverlayDirEntry {
    pub(crate) file_name: OsString,
    pub(crate) relative_path: PathBuf,
    pub(crate) is_dir: bool,
    pub(crate) is_file: bool,
    pub(crate) is_link: bool,
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub(crate) enum WriteOutcome {
    Written,
    Unchanged,
}

pub(crate) struct OutputTransaction {
    pub(crate) final_dir: PathBuf,
    pub(crate) stage_dir: PathBuf,
    pub(crate) backup_dir: PathBuf,
    pub(crate) nonce: String,
    pub(crate) had_existing_output: bool,
    pub(crate) retained_links: Vec<RetainedLink>,
    base_index: BaseIndex,
    tombstones: RwLock<TombstoneState>,
    pub(crate) generated_files: Option<RwLock<BTreeSet<String>>>,
    lock_file: Option<fs::File>,
    committed: bool,
}

#[derive(Clone)]
enum OutputViewInner<'a> {
    Direct(PathBuf),
    Transaction(&'a OutputTransaction),
}

/// Unified read/write view over either a live `OutputTransaction` (delta
/// overlay backed by read-only `final_dir` + writable `stage_dir`) or a direct
/// directory path (used for `--dry-run` and standalone unit tests).
#[derive(Clone)]
pub(crate) struct OutputView<'a> {
    inner: OutputViewInner<'a>,
    prefix: PathBuf,
}

#[cfg(windows)]
pub(crate) fn fs_path(path: &Path) -> PathBuf {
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
pub(crate) fn fs_path(path: &Path) -> PathBuf {
    path.to_path_buf()
}

pub(crate) fn is_link_or_reparse_point(metadata: &fs::Metadata) -> bool {
    let mut is_link = metadata.file_type().is_symlink();
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        is_link |= metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0;
    }
    is_link
}

pub(crate) fn is_link_entry(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::{FileTypeExt, MetadataExt};
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_type().is_symlink_dir()
            || metadata.file_type().is_symlink_file()
            || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

pub(crate) fn path_entry_exists(path: &Path) -> bool {
    match fs::symlink_metadata(fs_path(path)) {
        Ok(_) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(_) => true,
    }
}

pub(crate) fn relative_output_path(path: &Path) -> Result<String, String> {
    path.components()
        .map(|component| {
            let Component::Normal(segment) = component else {
                return Err(format!(
                    "Output entry has a non-relative path component: '{}'",
                    path.display()
                ));
            };
            segment.to_str().map(str::to_owned).ok_or_else(|| {
                format!(
                    "Output entry path is not valid Unicode: '{}'",
                    path.display()
                )
            })
        })
        .collect::<Result<Vec<_>, _>>()
        .map(|segments| segments.join("/"))
}

fn normalize_relative_path(prefix: &Path, rel: &Path) -> Result<PathBuf, String> {
    let mut out = PathBuf::new();
    for part in [prefix, rel] {
        for component in part.components() {
            match component {
                Component::Normal(segment) => out.push(segment),
                Component::CurDir => {}
                _ => {
                    return Err(format!(
                        "Output path '{}' contains an unsafe component",
                        rel.display()
                    ));
                }
            }
        }
    }
    Ok(out)
}

fn relative_windows_key(rel: &Path) -> Result<(String, String), String> {
    if rel.as_os_str().is_empty() {
        return Ok((String::new(), String::new()));
    }
    let display = relative_output_path(rel)?;
    let key = com::windows_relative_path_key(&display)?;
    Ok((display, key))
}

fn is_reserved_transaction_entry(name: &std::ffi::OsStr) -> bool {
    name.to_str().is_some_and(|s| {
        RESERVED_TRANSACTION_CONTROL_NAMES
            .iter()
            .any(|reserved| s.eq_ignore_ascii_case(reserved))
    })
}

fn is_reserved_root_control_key(windows_key: &str) -> bool {
    !windows_key.contains('/')
        && RESERVED_TRANSACTION_CONTROL_NAMES
            .iter()
            .any(|reserved| windows_key.eq_ignore_ascii_case(reserved))
}

fn reject_reserved_root_control_path(full_rel: &Path) -> Result<(), String> {
    if let Some(Component::Normal(first)) = full_rel.components().next()
        && is_reserved_transaction_entry(first)
    {
        return Err(format!(
            "Refusing to access reserved transaction control path '{}'",
            full_rel.display()
        ));
    }
    Ok(())
}

impl<'a> OutputView<'a> {
    pub(crate) fn direct(root: &Path) -> Self {
        Self {
            inner: OutputViewInner::Direct(root.to_path_buf()),
            prefix: PathBuf::new(),
        }
    }

    pub(crate) fn for_transaction(tx: &'a OutputTransaction) -> Self {
        Self {
            inner: OutputViewInner::Transaction(tx),
            prefix: PathBuf::new(),
        }
    }

    pub(crate) fn scoped(&self, sub: impl AsRef<Path>) -> Self {
        let mut prefix = self.prefix.clone();
        for component in sub.as_ref().components() {
            if let Component::Normal(segment) = component {
                prefix.push(segment);
            }
        }
        Self {
            inner: self.inner.clone(),
            prefix,
        }
    }

    pub(crate) fn transaction(&self) -> Option<&'a OutputTransaction> {
        match &self.inner {
            OutputViewInner::Transaction(tx) => Some(tx),
            OutputViewInner::Direct(_) => None,
        }
    }

    /// The logical root directory for user-facing messages and `Direct` operations.
    pub(crate) fn logical_root(&self) -> PathBuf {
        let root = match &self.inner {
            OutputViewInner::Direct(root) => root,
            OutputViewInner::Transaction(tx) => &tx.final_dir,
        };
        if self.prefix.as_os_str().is_empty() {
            root.to_path_buf()
        } else {
            root.join(&self.prefix)
        }
    }

    /// Physical path inside the writable stage directory (or direct root).
    pub(crate) fn stage_root(&self) -> PathBuf {
        let root = match &self.inner {
            OutputViewInner::Direct(root) => root,
            OutputViewInner::Transaction(tx) => &tx.stage_dir,
        };
        if self.prefix.as_os_str().is_empty() {
            root.to_path_buf()
        } else {
            root.join(&self.prefix)
        }
    }

    /// Display path for diagnostics (relative to the current scoped root).
    pub(crate) fn display_path(&self, rel: impl AsRef<Path>) -> PathBuf {
        let rel = rel.as_ref();
        if rel.as_os_str().is_empty() {
            self.logical_root()
        } else {
            self.logical_root().join(rel)
        }
    }

    /// Stage path for `"Generated <path>"` stdout lines (matches legacy staging path length).
    pub(crate) fn stage_path(&self, rel: impl AsRef<Path>) -> PathBuf {
        let rel = rel.as_ref();
        if rel.as_os_str().is_empty() {
            self.stage_root()
        } else {
            self.stage_root().join(rel)
        }
    }

    /// Convert a path that is either already relative or rooted under `logical_root()` / `stage_root()`
    /// into a view-relative path.
    #[cfg(test)]
    pub(crate) fn to_relative(&self, path: &Path) -> Result<PathBuf, String> {
        if !path.is_absolute() {
            if let Ok(stripped) = path.strip_prefix(self.stage_root()) {
                return Ok(stripped.to_path_buf());
            }
            if let Ok(stripped) = path.strip_prefix(self.logical_root()) {
                return Ok(stripped.to_path_buf());
            }
            return Ok(path.to_path_buf());
        }
        if let Ok(stripped) = path.strip_prefix(self.stage_root()) {
            return Ok(stripped.to_path_buf());
        }
        if let Ok(stripped) = path.strip_prefix(self.logical_root()) {
            return Ok(stripped.to_path_buf());
        }
        Err(format!(
            "Path '{}' is outside output directory '{}'",
            path.display(),
            self.logical_root().display()
        ))
    }

    fn resolve_read_path(&self, full_rel: &Path) -> Result<Option<PathBuf>, String> {
        match &self.inner {
            OutputViewInner::Direct(root) => {
                let p = if full_rel.as_os_str().is_empty() {
                    root.clone()
                } else {
                    root.join(full_rel)
                };
                if path_entry_exists(&p) {
                    Ok(Some(p))
                } else {
                    Ok(None)
                }
            }
            OutputViewInner::Transaction(tx) => {
                if full_rel.as_os_str().is_empty() {
                    return Ok(Some(tx.stage_dir.clone()));
                }
                let (_, key) = relative_windows_key(full_rel)?;
                let stage_candidate = tx.stage_dir.join(full_rel);
                if path_entry_exists(&stage_candidate) {
                    return Ok(Some(stage_candidate));
                }
                // Check if any ancestor was replaced by a regular file in stage_dir
                if Self::has_staged_file_ancestor(&tx.stage_dir, full_rel) {
                    return Ok(None);
                }
                {
                    let tombstones = tx.tombstones.read().unwrap();
                    if tombstones.files.contains_key(&key) || tombstones.dirs.contains_key(&key) {
                        return Ok(None);
                    }
                }
                if !tx.had_existing_output {
                    return Ok(None);
                }
                if let Some(entry) = tx.base_index.files.get(&key) {
                    return Ok(Some(tx.final_dir.join(&entry.relative_path)));
                }
                if let Some(entry) = tx.base_index.dirs.get(&key) {
                    return Ok(Some(tx.final_dir.join(&entry.relative_path)));
                }
                if let Some(link) = tx.base_index.links.get(&key) {
                    return Ok(Some(tx.final_dir.join(&link.relative_path)));
                }
                Ok(None)
            }
        }
    }

    fn has_staged_file_ancestor(stage_dir: &Path, full_rel: &Path) -> bool {
        let mut current = stage_dir.to_path_buf();
        let components: Vec<_> = full_rel.components().collect();
        if components.len() <= 1 {
            return false;
        }
        for component in &components[..components.len() - 1] {
            if let Component::Normal(segment) = component {
                current.push(segment);
                if let Ok(meta) = fs::symlink_metadata(fs_path(&current))
                    && !meta.is_dir()
                {
                    return true;
                }
            }
        }
        false
    }

    pub(crate) fn symlink_metadata(&self, rel: impl AsRef<Path>) -> io::Result<fs::Metadata> {
        let full_rel = normalize_relative_path(&self.prefix, rel.as_ref())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        match &self.inner {
            OutputViewInner::Direct(root) => {
                let p = if full_rel.as_os_str().is_empty() {
                    root.clone()
                } else {
                    root.join(&full_rel)
                };
                fs::symlink_metadata(fs_path(&p))
            }
            OutputViewInner::Transaction(tx) => {
                if full_rel.as_os_str().is_empty() {
                    return fs::symlink_metadata(fs_path(&tx.stage_dir));
                }
                let stage_candidate = tx.stage_dir.join(&full_rel);
                match fs::symlink_metadata(fs_path(&stage_candidate)) {
                    Ok(meta) => return Ok(meta),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
                if Self::has_staged_file_ancestor(&tx.stage_dir, &full_rel) {
                    return Err(io::Error::new(io::ErrorKind::NotFound, "shadowed by stage"));
                }
                let (_, key) = relative_windows_key(&full_rel)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
                {
                    let tombstones = tx.tombstones.read().unwrap();
                    if tombstones.files.contains_key(&key) || tombstones.dirs.contains_key(&key) {
                        return Err(io::Error::new(io::ErrorKind::NotFound, "tombstoned"));
                    }
                }
                if !tx.had_existing_output {
                    return Err(io::Error::new(io::ErrorKind::NotFound, "not found"));
                }
                if let Some(entry) = tx.base_index.files.get(&key) {
                    return fs::symlink_metadata(fs_path(&tx.final_dir.join(&entry.relative_path)));
                }
                if let Some(entry) = tx.base_index.dirs.get(&key) {
                    return fs::symlink_metadata(fs_path(&tx.final_dir.join(&entry.relative_path)));
                }
                if let Some(link) = tx.base_index.links.get(&key) {
                    return fs::symlink_metadata(fs_path(&tx.final_dir.join(&link.relative_path)));
                }
                Err(io::Error::new(io::ErrorKind::NotFound, "not found"))
            }
        }
    }

    pub(crate) fn exists(&self, rel: impl AsRef<Path>) -> bool {
        self.symlink_metadata(rel).is_ok()
    }

    pub(crate) fn is_file(&self, rel: impl AsRef<Path>) -> bool {
        let Ok(full_rel) = normalize_relative_path(&self.prefix, rel.as_ref()) else {
            return false;
        };
        match &self.inner {
            OutputViewInner::Direct(root) => {
                let p = if full_rel.as_os_str().is_empty() {
                    root.clone()
                } else {
                    root.join(&full_rel)
                };
                fs_path(&p).is_file()
            }
            OutputViewInner::Transaction(tx) => {
                if full_rel.as_os_str().is_empty() {
                    return false;
                }
                let stage_candidate = tx.stage_dir.join(&full_rel);
                if let Ok(meta) = fs::symlink_metadata(fs_path(&stage_candidate)) {
                    return if is_link_entry(&meta) {
                        fs_path(&stage_candidate).is_file()
                    } else {
                        meta.is_file()
                    };
                }
                if Self::has_staged_file_ancestor(&tx.stage_dir, &full_rel) {
                    return false;
                }
                let Ok((_, key)) = relative_windows_key(&full_rel) else {
                    return false;
                };
                {
                    let tombstones = tx.tombstones.read().unwrap();
                    if tombstones.files.contains_key(&key) || tombstones.dirs.contains_key(&key) {
                        return false;
                    }
                }
                if tx.base_index.files.contains_key(&key) {
                    return true;
                }
                if let Some(link) = tx.base_index.links.get(&key) {
                    return fs_path(&tx.final_dir.join(&link.relative_path)).is_file();
                }
                false
            }
        }
    }

    pub(crate) fn is_dir(&self, rel: impl AsRef<Path>) -> bool {
        let Ok(full_rel) = normalize_relative_path(&self.prefix, rel.as_ref()) else {
            return false;
        };
        match &self.inner {
            OutputViewInner::Direct(root) => {
                let p = if full_rel.as_os_str().is_empty() {
                    root.clone()
                } else {
                    root.join(&full_rel)
                };
                fs_path(&p).is_dir()
            }
            OutputViewInner::Transaction(tx) => {
                if full_rel.as_os_str().is_empty() {
                    return tx.stage_dir.is_dir();
                }
                let stage_candidate = tx.stage_dir.join(&full_rel);
                if let Ok(meta) = fs::symlink_metadata(fs_path(&stage_candidate)) {
                    return if is_link_entry(&meta) {
                        fs_path(&stage_candidate).is_dir()
                    } else {
                        meta.is_dir()
                    };
                }
                if Self::has_staged_file_ancestor(&tx.stage_dir, &full_rel) {
                    return false;
                }
                let Ok((_, key)) = relative_windows_key(&full_rel) else {
                    return false;
                };
                {
                    let tombstones = tx.tombstones.read().unwrap();
                    if tombstones.files.contains_key(&key) || tombstones.dirs.contains_key(&key) {
                        return false;
                    }
                }
                if tx.base_index.dirs.contains_key(&key) {
                    return true;
                }
                if let Some(link) = tx.base_index.links.get(&key) {
                    return fs_path(&tx.final_dir.join(&link.relative_path)).is_dir();
                }
                false
            }
        }
    }

    pub(crate) fn read(&self, rel: impl AsRef<Path>) -> io::Result<Vec<u8>> {
        let full_rel = normalize_relative_path(&self.prefix, rel.as_ref())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let path = self
            .resolve_read_path(&full_rel)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "not found"))?;
        fs::read(fs_path(&path))
    }

    pub(crate) fn read_to_string(&self, rel: impl AsRef<Path>) -> io::Result<String> {
        let full_rel = normalize_relative_path(&self.prefix, rel.as_ref())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let path = self
            .resolve_read_path(&full_rel)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "not found"))?;
        fs::read_to_string(fs_path(&path))
    }

    pub(crate) fn file_starts_with(
        &self,
        rel: impl AsRef<Path>,
        prefix: &[u8],
    ) -> io::Result<bool> {
        use std::io::Read;
        let full_rel = normalize_relative_path(&self.prefix, rel.as_ref())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let path = self
            .resolve_read_path(&full_rel)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "not found"))?;
        let mut file = fs::File::open(fs_path(&path))?;
        let mut buf = vec![0u8; prefix.len()];
        let mut read_total = 0;
        while read_total < buf.len() {
            let n = file.read(&mut buf[read_total..])?;
            if n == 0 {
                return Ok(false);
            }
            read_total += n;
        }
        Ok(buf.as_slice() == prefix)
    }

    /// List logical directory entries (union of `stage_dir` and `base_dir`
    /// minus tombstones, with `stage_dir` shadowing `base_dir` case-insensitively).
    pub(crate) fn read_dir(&self, rel: impl AsRef<Path>) -> Result<Vec<OverlayDirEntry>, String> {
        let full_rel = normalize_relative_path(&self.prefix, rel.as_ref())?;
        let rel_prefix = rel.as_ref();
        match &self.inner {
            OutputViewInner::Direct(root) => {
                let dir = if full_rel.as_os_str().is_empty() {
                    root.clone()
                } else {
                    root.join(&full_rel)
                };
                let mut entries = Vec::new();
                for entry in fs::read_dir(fs_path(&dir))
                    .map_err(|e| format!("Failed to read {}: {e}", dir.display()))?
                {
                    let entry = entry
                        .map_err(|e| format!("Failed to read entry in {}: {e}", dir.display()))?;
                    let name = entry.file_name();
                    let meta = fs::symlink_metadata(fs_path(&entry.path())).map_err(|e| {
                        format!("Failed to inspect {}: {e}", entry.path().display())
                    })?;
                    let is_link = is_link_or_reparse_point(&meta);
                    let child_rel = if rel_prefix.as_os_str().is_empty() {
                        PathBuf::from(&name)
                    } else {
                        rel_prefix.join(&name)
                    };
                    entries.push(OverlayDirEntry {
                        file_name: name,
                        relative_path: child_rel,
                        is_dir: !is_link && meta.is_dir(),
                        is_file: !is_link && meta.is_file(),
                        is_link,
                    });
                }
                entries.sort_by(|a, b| a.file_name.cmp(&b.file_name));
                Ok(entries)
            }
            OutputViewInner::Transaction(tx) => {
                let (_, dir_key) = relative_windows_key(&full_rel)?;
                if !full_rel.as_os_str().is_empty() {
                    if Self::has_staged_file_ancestor(&tx.stage_dir, &full_rel) {
                        return Err(format!(
                            "Failed to read {}: not a directory",
                            self.display_path(rel_prefix).display()
                        ));
                    }
                    let stage_dir_path = tx.stage_dir.join(&full_rel);
                    let stage_exists = match fs::symlink_metadata(fs_path(&stage_dir_path)) {
                        Ok(meta) => {
                            if !meta.is_dir() {
                                return Err(format!(
                                    "Failed to read {}: not a directory",
                                    self.display_path(rel_prefix).display()
                                ));
                            }
                            true
                        }
                        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
                        Err(e) => {
                            return Err(format!(
                                "Failed to inspect {}: {e}",
                                self.display_path(rel_prefix).display()
                            ));
                        }
                    };
                    let tombstoned = {
                        let tombstones = tx.tombstones.read().unwrap();
                        tombstones.dirs.contains_key(&dir_key)
                            || tombstones.files.contains_key(&dir_key)
                    };
                    if !stage_exists && (tombstoned || !tx.base_index.dirs.contains_key(&dir_key)) {
                        return Err(format!(
                            "Failed to read {}: directory not found",
                            self.display_path(rel_prefix).display()
                        ));
                    }
                }

                let mut by_key: BTreeMap<String, OverlayDirEntry> = BTreeMap::new();
                // 1. Seed from base_index (excluding tombstones)
                if tx.had_existing_output
                    && let Some(children) = tx.base_index.children_by_dir.get(&dir_key)
                {
                    let tombstones = tx.tombstones.read().unwrap();
                    for child in children {
                        if tombstones.files.contains_key(&child.windows_key)
                            || tombstones.dirs.contains_key(&child.windows_key)
                        {
                            continue;
                        }
                        let child_rel = if rel_prefix.as_os_str().is_empty() {
                            PathBuf::from(&child.file_name)
                        } else {
                            rel_prefix.join(&child.file_name)
                        };
                        by_key.insert(
                            child.windows_key.clone(),
                            OverlayDirEntry {
                                file_name: child.file_name.clone(),
                                relative_path: child_rel,
                                is_dir: !child.is_link && child.is_dir,
                                is_file: !child.is_link && !child.is_dir,
                                is_link: child.is_link,
                            },
                        );
                    }
                }
                // 2. Overlay entries from stage_dir (stage wins on key collision!)
                let stage_dir_path = if full_rel.as_os_str().is_empty() {
                    tx.stage_dir.clone()
                } else {
                    tx.stage_dir.join(&full_rel)
                };
                if stage_dir_path.is_dir() {
                    for entry in fs::read_dir(fs_path(&stage_dir_path)).map_err(|e| {
                        format!(
                            "Failed to read {}: {e}",
                            self.display_path(rel_prefix).display()
                        )
                    })? {
                        let entry = entry.map_err(|e| {
                            format!(
                                "Failed to read entry in {}: {e}",
                                self.display_path(rel_prefix).display()
                            )
                        })?;
                        let name = entry.file_name();
                        if full_rel.as_os_str().is_empty() && is_reserved_transaction_entry(&name) {
                            continue;
                        }
                        let child_full_rel = if full_rel.as_os_str().is_empty() {
                            PathBuf::from(&name)
                        } else {
                            full_rel.join(&name)
                        };
                        let (_, child_key) = relative_windows_key(&child_full_rel)?;
                        let meta = fs::symlink_metadata(fs_path(&entry.path())).map_err(|e| {
                            format!("Failed to inspect {}: {e}", entry.path().display())
                        })?;
                        let is_link = is_link_or_reparse_point(&meta);
                        let child_rel = if rel_prefix.as_os_str().is_empty() {
                            PathBuf::from(&name)
                        } else {
                            rel_prefix.join(&name)
                        };
                        by_key.insert(
                            child_key,
                            OverlayDirEntry {
                                file_name: name,
                                relative_path: child_rel,
                                is_dir: !is_link && meta.is_dir(),
                                is_file: !is_link && meta.is_file(),
                                is_link,
                            },
                        );
                    }
                }
                let mut entries: Vec<_> = by_key.into_values().collect();
                entries.sort_by(|a, b| a.file_name.cmp(&b.file_name));
                Ok(entries)
            }
        }
    }

    /// Verify every parent component of `rel` contains no links/reparse points
    /// (in either `base_dir` or `stage_dir`) and is not a regular file.
    pub(crate) fn ensure_safe_parent(&self, rel: impl AsRef<Path>) -> Result<(), String> {
        let full_rel = normalize_relative_path(&self.prefix, rel.as_ref())?;
        reject_reserved_root_control_path(&full_rel)?;
        let Some(parent) = full_rel.parent() else {
            return Ok(());
        };
        if parent.as_os_str().is_empty() {
            return Ok(());
        }
        match &self.inner {
            OutputViewInner::Direct(root) => {
                crate::ensure_safe_generated_parent(root, &root.join(&full_rel))
            }
            OutputViewInner::Transaction(tx) => {
                // Validate parent components against base_index links & non-dirs (unless tombstoned)
                let mut acc = PathBuf::new();
                for component in parent.components() {
                    let Component::Normal(segment) = component else {
                        return Err(format!(
                            "Generated path '{}' contains an unsafe component",
                            full_rel.display()
                        ));
                    };
                    acc.push(segment);
                    let (_, key) = relative_windows_key(&acc)?;
                    if tx.base_index.links.contains_key(&key) {
                        return Err(format!(
                            "Refusing to write generated JavaScript through linked directory '{}'",
                            tx.final_dir.join(&acc).display()
                        ));
                    }
                    let stage_p = tx.stage_dir.join(&acc);
                    if let Ok(meta) = fs::symlink_metadata(fs_path(&stage_p)) {
                        if is_link_or_reparse_point(&meta) {
                            return Err(format!(
                                "Refusing to write generated JavaScript through linked directory '{}'",
                                stage_p.display()
                            ));
                        }
                        if !meta.is_dir() {
                            return Err(format!(
                                "Generated JavaScript parent '{}' is not a directory",
                                stage_p.display()
                            ));
                        }
                    } else if tx.base_index.files.contains_key(&key) {
                        let tombstoned = tx.tombstones.read().unwrap().files.contains_key(&key);
                        if !tombstoned {
                            return Err(format!(
                                "Generated JavaScript parent '{}' is not a directory",
                                tx.final_dir.join(&acc).display()
                            ));
                        }
                    }
                }
                Ok(())
            }
        }
    }

    pub(crate) fn ensure_safe_destination(&self, rel: impl AsRef<Path>) -> Result<(), String> {
        let full_rel = normalize_relative_path(&self.prefix, rel.as_ref())?;
        reject_reserved_root_control_path(&full_rel)?;
        self.ensure_safe_parent(rel.as_ref())?;
        match &self.inner {
            OutputViewInner::Direct(root) => {
                crate::ensure_safe_generated_destination(root, &root.join(&full_rel))
            }
            OutputViewInner::Transaction(tx) => {
                let (_, key) = relative_windows_key(&full_rel)?;
                if tx.base_index.links.contains_key(&key) {
                    return Err(format!(
                        "Refusing to write generated JavaScript through linked file '{}'",
                        tx.final_dir.join(&full_rel).display()
                    ));
                }
                let stage_p = tx.stage_dir.join(&full_rel);
                match fs::symlink_metadata(fs_path(&stage_p)) {
                    Ok(meta) if is_link_or_reparse_point(&meta) => Err(format!(
                        "Refusing to write generated JavaScript through linked file '{}'",
                        stage_p.display()
                    )),
                    Ok(_) => Ok(()),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                    Err(e) => Err(format!(
                        "Failed to inspect generated destination {}: {e}",
                        stage_p.display()
                    )),
                }
            }
        }
    }

    pub(crate) fn create_dir_all(&self, rel: impl AsRef<Path>) -> Result<(), String> {
        let full_rel = normalize_relative_path(&self.prefix, rel.as_ref())?;
        if full_rel.as_os_str().is_empty() {
            if let OutputViewInner::Direct(root) = &self.inner {
                fs::create_dir_all(fs_path(root))
                    .map_err(|e| format!("Failed to create {}: {e}", root.display()))?;
            }
            return Ok(());
        }
        reject_reserved_root_control_path(&full_rel)?;
        match &self.inner {
            OutputViewInner::Direct(root) => {
                let target = root.join(&full_rel);
                fs::create_dir_all(fs_path(&target))
                    .map_err(|e| format!("Failed to create {}: {e}", target.display()))
            }
            OutputViewInner::Transaction(tx) => {
                let (_, key) = relative_windows_key(&full_rel)?;
                // Un-tombstone this dir and ancestors
                self.untombstone_ancestors(tx, &full_rel)?;
                if tx.base_index.dirs.contains_key(&key) {
                    return Ok(());
                }
                let target = tx.stage_dir.join(&full_rel);
                fs::create_dir_all(fs_path(&target))
                    .map_err(|e| format!("Failed to create {}: {e}", target.display()))
            }
        }
    }

    fn untombstone_ancestors(&self, tx: &OutputTransaction, full_rel: &Path) -> Result<(), String> {
        let mut tombstones = tx.tombstones.write().unwrap();
        let mut acc = PathBuf::new();
        for component in full_rel.components() {
            if let Component::Normal(segment) = component {
                acc.push(segment);
                let (_, key) = relative_windows_key(&acc)?;
                tombstones.dirs.remove(&key);
            }
        }
        Ok(())
    }

    /// Write bytes to `rel` through the overlay.
    ///
    /// When backed by an `OutputTransaction`, if `stage_dir/rel` has not been
    /// written yet and `base_dir` already has an exact-case non-link regular
    /// file with identical bytes, un-tombstones `rel` (if needed) and skips
    /// staging altogether (`WriteOutcome::Unchanged`).
    pub(crate) fn write_bytes(
        &self,
        rel: impl AsRef<Path>,
        bytes: &[u8],
    ) -> Result<WriteOutcome, String> {
        let full_rel = normalize_relative_path(&self.prefix, rel.as_ref())?;
        if full_rel.as_os_str().is_empty() {
            return Err("Cannot write to output root as a file".into());
        }
        reject_reserved_root_control_path(&full_rel)?;
        match &self.inner {
            OutputViewInner::Direct(root) => {
                let target = root.join(&full_rel);
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(fs_path(parent))
                        .map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
                }
                fs::write(fs_path(&target), bytes)
                    .map_err(|e| format!("Failed to write {}: {e}", target.display()))?;
                Ok(WriteOutcome::Written)
            }
            OutputViewInner::Transaction(tx) => {
                let (display, key) = relative_windows_key(&full_rel)?;
                if let Some(files) = &tx.generated_files {
                    files.write().unwrap().insert(display.clone());
                }
                if tx.base_index.links.contains_key(&key) {
                    return Err(format!(
                        "Refusing to write through linked file '{}'",
                        tx.final_dir.join(&full_rel).display()
                    ));
                }
                let stage_target = tx.stage_dir.join(&full_rel);
                let stage_exists = path_entry_exists(&stage_target);

                // Fast skip-identical-write check against immutable base_dir!
                if !stage_exists
                    && tx.had_existing_output
                    && let Some(base_entry) = tx.base_index.files.get(&key)
                    && base_entry.display_path == display
                    && base_entry.len == bytes.len() as u64
                {
                    let base_path = tx.final_dir.join(&base_entry.relative_path);
                    if let Ok(existing) = fs::read(fs_path(&base_path))
                        && existing == bytes
                    {
                        {
                            let mut tombstones = tx.tombstones.write().unwrap();
                            tombstones.files.remove(&key);
                        }
                        if let Some(parent) = full_rel.parent()
                            && !parent.as_os_str().is_empty()
                        {
                            self.untombstone_ancestors(tx, parent)?;
                        }
                        return Ok(WriteOutcome::Unchanged);
                    }
                }

                // Un-tombstone file and ancestor directories
                {
                    let mut tombstones = tx.tombstones.write().unwrap();
                    tombstones.files.remove(&key);
                    tombstones.dirs.remove(&key);
                }
                if let Some(parent) = full_rel.parent()
                    && !parent.as_os_str().is_empty()
                {
                    self.untombstone_ancestors(tx, parent)?;
                }

                // If writing identically to what's already in stage_dir, skip redundant rewrite
                if stage_exists
                    && let Ok(meta) = fs::symlink_metadata(fs_path(&stage_target))
                    && !is_link_entry(&meta)
                    && meta.is_file()
                    && meta.len() == bytes.len() as u64
                    && let Ok(existing) = fs::read(fs_path(&stage_target))
                    && existing == bytes
                {
                    return Ok(WriteOutcome::Unchanged);
                }

                if let Some(parent) = stage_target.parent() {
                    fs::create_dir_all(fs_path(parent))
                        .map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
                }
                fs::write(fs_path(&stage_target), bytes)
                    .map_err(|e| format!("Failed to write {}: {e}", stage_target.display()))?;
                Ok(WriteOutcome::Written)
            }
        }
    }

    pub(crate) fn write_str(
        &self,
        rel: impl AsRef<Path>,
        content: &str,
    ) -> Result<WriteOutcome, String> {
        self.write_bytes(rel, content.as_bytes())
    }

    /// Write a batch of files through the overlay, validating path hygiene and
    /// Windows case-insensitive collisions upfront, pre-creating unique staged
    /// parent directories deterministically, and parallelizing staged file I/O
    /// once the write batch reaches `PARALLEL_STAGE_WRITE_THRESHOLD`.
    pub(crate) fn write_bytes_batch<P, B>(
        &self,
        entries: &[(P, B)],
    ) -> Result<Vec<WriteOutcome>, String>
    where
        P: AsRef<Path>,
        B: AsRef<[u8]>,
    {
        self.write_bytes_batch_impl(
            entries,
            dynwinrt_codegen::parallel::worker_count(entries.len()),
            None,
        )
    }

    /// String convenience wrapper around `write_bytes_batch`.
    pub(crate) fn write_str_batch<P, S>(
        &self,
        entries: &[(P, S)],
    ) -> Result<Vec<WriteOutcome>, String>
    where
        P: AsRef<Path>,
        S: AsRef<str>,
    {
        let byte_entries: Vec<(&Path, &[u8])> = entries
            .iter()
            .map(|(rel, content)| (rel.as_ref(), content.as_ref().as_bytes()))
            .collect();
        self.write_bytes_batch(&byte_entries)
    }

    fn write_bytes_batch_impl<P, B>(
        &self,
        entries: &[(P, B)],
        max_workers: usize,
        fail_on_windows_key: Option<&str>,
    ) -> Result<Vec<WriteOutcome>, String>
    where
        P: AsRef<Path>,
        B: AsRef<[u8]>,
    {
        if entries.is_empty() {
            return Ok(Vec::new());
        }

        struct PreparedBatchEntry<'b> {
            full_rel: PathBuf,
            display: String,
            windows_key: String,
            bytes: &'b [u8],
        }

        enum BatchClassification {
            Unchanged,
            NeedsWrite { prior_staged_bytes: Option<Vec<u8>> },
        }

        // Phase 1: Deterministic path normalization, hygiene, and Windows
        // case-insensitive collision validation across the entire batch.
        let mut prepared = Vec::with_capacity(entries.len());
        let mut seen_files: HashMap<String, String> = HashMap::with_capacity(entries.len());
        let mut all_ancestors: BTreeMap<String, PathBuf> = BTreeMap::new();
        let mut ancestor_displays: HashMap<String, String> = HashMap::new();

        for (rel, bytes) in entries {
            let full_rel = normalize_relative_path(&self.prefix, rel.as_ref())?;
            if full_rel.as_os_str().is_empty() {
                return Err("Cannot write to output root as a file".into());
            }
            reject_reserved_root_control_path(&full_rel)?;
            let (display, windows_key) = relative_windows_key(&full_rel)?;
            if let Some(existing) = seen_files.insert(windows_key.clone(), display.clone()) {
                if existing != display {
                    return Err(format!(
                        "Staged write batch contains case-insensitive Windows path aliases: '{existing}' and '{display}'"
                    ));
                }
                return Err(format!(
                    "Staged write batch contains duplicate output path: '{display}'"
                ));
            }
            if let Some(parent) = full_rel.parent()
                && !parent.as_os_str().is_empty()
            {
                let mut acc = PathBuf::new();
                for component in parent.components() {
                    if let Component::Normal(segment) = component {
                        acc.push(segment);
                        let (anc_display, anc_key) = relative_windows_key(&acc)?;
                        if let Some(existing) = ancestor_displays.get(&anc_key) {
                            if existing != &anc_display {
                                return Err(format!(
                                    "Staged write batch contains case-insensitive Windows path aliases: '{existing}' and '{anc_display}'"
                                ));
                            }
                        } else {
                            ancestor_displays.insert(anc_key.clone(), anc_display);
                            all_ancestors.insert(anc_key, acc.clone());
                        }
                    }
                }
            }
            prepared.push(PreparedBatchEntry {
                full_rel,
                display,
                windows_key,
                bytes: bytes.as_ref(),
            });
        }

        for entry in &prepared {
            if all_ancestors.contains_key(&entry.windows_key) {
                return Err(format!(
                    "Staged write batch contains conflicting file and directory path: '{}'",
                    entry.display
                ));
            }
        }

        let create_unique_parents =
            |root: &Path, parents: &BTreeMap<String, PathBuf>| -> Result<Vec<PathBuf>, String> {
                let mut sorted_parents: Vec<&PathBuf> = parents.values().collect();
                sorted_parents.sort_by(|a, b| {
                    a.components()
                        .count()
                        .cmp(&b.components().count())
                        .then_with(|| a.cmp(b))
                });
                let mut created = Vec::new();
                let result = (|| -> Result<(), String> {
                    for parent_rel in sorted_parents {
                        let mut acc = root.to_path_buf();
                        for component in parent_rel.components() {
                            if let Component::Normal(segment) = component {
                                acc.push(segment);
                                match fs::symlink_metadata(fs_path(&acc)) {
                                    Ok(meta) => {
                                        if is_link_or_reparse_point(&meta) {
                                            return Err(format!(
                                                "Refusing to write through linked directory '{}'",
                                                acc.display()
                                            ));
                                        }
                                        if !meta.is_dir() {
                                            return Err(format!(
                                                "Generated parent '{}' is not a directory",
                                                acc.display()
                                            ));
                                        }
                                    }
                                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                                        fs::create_dir(fs_path(&acc)).map_err(|err| {
                                            format!("Failed to create {}: {err}", acc.display())
                                        })?;
                                        created.push(acc.clone());
                                    }
                                    Err(e) => {
                                        return Err(format!(
                                            "Failed to inspect {}: {e}",
                                            acc.display()
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    Ok(())
                })();
                if let Err(err) = result {
                    for dir in created.iter().rev() {
                        let _ = fs::remove_dir(fs_path(dir));
                    }
                    return Err(err);
                }
                Ok(created)
            };

        match &self.inner {
            OutputViewInner::Direct(root) => {
                fs::create_dir_all(fs_path(root))
                    .map_err(|e| format!("Failed to create {}: {e}", root.display()))?;
                let mut unique_parents = BTreeMap::new();
                for entry in &prepared {
                    if let Some(parent) = entry.full_rel.parent()
                        && !parent.as_os_str().is_empty()
                    {
                        let (_, parent_key) = relative_windows_key(parent)?;
                        unique_parents
                            .entry(parent_key)
                            .or_insert_with(|| parent.to_path_buf());
                    }
                }
                let _ = create_unique_parents(root, &unique_parents)?;
                let write_one = |entry: &PreparedBatchEntry<'_>| -> Result<(), String> {
                    if fail_on_windows_key.is_some_and(|key| key == entry.windows_key) {
                        return Err(format!(
                            "Injected staged write failure for '{}'",
                            entry.display
                        ));
                    }
                    let target = root.join(&entry.full_rel);
                    fs::write(fs_path(&target), entry.bytes)
                        .map_err(|e| format!("Failed to write {}: {e}", target.display()))
                };
                let results: Vec<Result<(), String>> =
                    if prepared.len() >= PARALLEL_STAGE_WRITE_THRESHOLD && max_workers > 1 {
                        dynwinrt_codegen::parallel::map_indexed_with_init_and_workers(
                            &prepared,
                            max_workers,
                            || {},
                            write_one,
                        )
                    } else {
                        prepared.iter().map(write_one).collect()
                    };
                for res in results {
                    res?;
                }
                Ok(vec![WriteOutcome::Written; prepared.len()])
            }
            OutputViewInner::Transaction(tx) => {
                // Reject any base symlink/reparse point, untombstoned base file
                // colliding with a parent directory, staged non-directory parent,
                // or untombstoned base directory colliding with a target file.
                {
                    let tombstones = tx.tombstones.read().unwrap();
                    for (anc_key, anc_rel) in &all_ancestors {
                        if tx.base_index.links.contains_key(anc_key) {
                            return Err(format!(
                                "Refusing to write through linked directory '{}'",
                                tx.final_dir.join(anc_rel).display()
                            ));
                        }
                        let stage_p = tx.stage_dir.join(anc_rel);
                        match fs::symlink_metadata(fs_path(&stage_p)) {
                            Ok(meta) => {
                                if is_link_or_reparse_point(&meta) {
                                    return Err(format!(
                                        "Refusing to write through linked directory '{}'",
                                        stage_p.display()
                                    ));
                                }
                                if !meta.is_dir() {
                                    return Err(format!(
                                        "Generated parent '{}' is not a directory",
                                        stage_p.display()
                                    ));
                                }
                            }
                            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                                if tx.base_index.files.contains_key(anc_key)
                                    && !tombstones.files.contains_key(anc_key)
                                {
                                    return Err(format!(
                                        "Generated parent '{}' is not a directory",
                                        tx.final_dir.join(anc_rel).display()
                                    ));
                                }
                            }
                            Err(e) => {
                                return Err(format!(
                                    "Failed to inspect {}: {e}",
                                    stage_p.display()
                                ));
                            }
                        }
                    }
                    for entry in &prepared {
                        if tx.base_index.links.contains_key(&entry.windows_key) {
                            return Err(format!(
                                "Refusing to write through linked file '{}'",
                                tx.final_dir.join(&entry.full_rel).display()
                            ));
                        }
                        if tx.base_index.dirs.contains_key(&entry.windows_key)
                            && !tombstones.dirs.contains_key(&entry.windows_key)
                        {
                            return Err(format!(
                                "Refusing to overwrite existing directory '{}' with a file",
                                tx.final_dir.join(&entry.full_rel).display()
                            ));
                        }
                    }
                }

                // Phase 2: Read-only classification against stage_dir and immutable final_dir.
                // Any pre-existing staged file that will be overwritten has its prior bytes
                // snapshotted here so a mid-batch failure can restore stage_dir completely.
                let classify_one =
                    |entry: &PreparedBatchEntry<'_>| -> Result<BatchClassification, String> {
                        let stage_target = tx.stage_dir.join(&entry.full_rel);
                        match fs::symlink_metadata(fs_path(&stage_target)) {
                            Ok(meta) => {
                                if is_link_entry(&meta) {
                                    return Err(format!(
                                        "Refusing to write through linked file '{}'",
                                        stage_target.display()
                                    ));
                                }
                                if meta.is_dir() {
                                    return Err(format!(
                                        "Refusing to overwrite staged directory '{}' with a file",
                                        stage_target.display()
                                    ));
                                }
                                let existing = fs::read(fs_path(&stage_target)).map_err(|e| {
                                    format!("Failed to read {}: {e}", stage_target.display())
                                })?;
                                if existing == entry.bytes {
                                    return Ok(BatchClassification::Unchanged);
                                }
                                Ok(BatchClassification::NeedsWrite {
                                    prior_staged_bytes: Some(existing),
                                })
                            }
                            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                                if tx.had_existing_output
                                    && let Some(base_entry) =
                                        tx.base_index.files.get(&entry.windows_key)
                                    && base_entry.display_path == entry.display
                                    && base_entry.len == entry.bytes.len() as u64
                                {
                                    let base_path = tx.final_dir.join(&base_entry.relative_path);
                                    if fs::read(fs_path(&base_path)).ok().as_deref()
                                        == Some(entry.bytes)
                                    {
                                        return Ok(BatchClassification::Unchanged);
                                    }
                                }
                                Ok(BatchClassification::NeedsWrite {
                                    prior_staged_bytes: None,
                                })
                            }
                            Err(e) => {
                                Err(format!("Failed to inspect {}: {e}", stage_target.display()))
                            }
                        }
                    };

                let classifications: Vec<BatchClassification> =
                    if prepared.len() >= PARALLEL_STAGE_WRITE_THRESHOLD && max_workers > 1 {
                        dynwinrt_codegen::parallel::map_indexed_with_init_and_workers(
                            &prepared,
                            max_workers,
                            || {},
                            classify_one,
                        )
                        .into_iter()
                        .collect::<Result<Vec<_>, _>>()?
                    } else {
                        prepared
                            .iter()
                            .map(classify_one)
                            .collect::<Result<Vec<_>, _>>()?
                    };

                // Phase 3: Deterministically pre-create unique staged parent
                // directories ONLY for entries that will be written to stage_dir.
                struct StageWriteTask<'b> {
                    target: PathBuf,
                    display: &'b str,
                    windows_key: &'b str,
                    bytes: &'b [u8],
                    prior_staged_bytes: Option<Vec<u8>>,
                }

                let mut parents_to_create: BTreeMap<String, PathBuf> = BTreeMap::new();
                let mut write_tasks: Vec<StageWriteTask<'_>> = Vec::new();
                let mut outcomes = Vec::with_capacity(prepared.len());

                for (entry, classification) in prepared.iter().zip(classifications.into_iter()) {
                    if let Some(files) = &tx.generated_files {
                        files.write().unwrap().insert(entry.display.clone());
                    }
                    match classification {
                        BatchClassification::Unchanged => {
                            outcomes.push(WriteOutcome::Unchanged);
                        }
                        BatchClassification::NeedsWrite { prior_staged_bytes } => {
                            if let Some(parent) = entry.full_rel.parent()
                                && !parent.as_os_str().is_empty()
                            {
                                let (_, parent_key) = relative_windows_key(parent)?;
                                parents_to_create
                                    .entry(parent_key)
                                    .or_insert_with(|| parent.to_path_buf());
                            }
                            write_tasks.push(StageWriteTask {
                                target: tx.stage_dir.join(&entry.full_rel),
                                display: entry.display.as_str(),
                                windows_key: entry.windows_key.as_str(),
                                bytes: entry.bytes,
                                prior_staged_bytes,
                            });
                            outcomes.push(WriteOutcome::Written);
                        }
                    }
                }

                let created_parents = create_unique_parents(&tx.stage_dir, &parents_to_create)?;

                // Phase 4: Execute staged file writes (parallel above threshold).
                let execute_write = |task: &StageWriteTask<'_>| -> Result<(), String> {
                    if fail_on_windows_key.is_some_and(|key| key == task.windows_key) {
                        return Err(format!(
                            "Injected staged write failure for '{}'",
                            task.display
                        ));
                    }
                    fs::write(fs_path(&task.target), task.bytes)
                        .map_err(|e| format!("Failed to write {}: {e}", task.target.display()))
                };

                let write_results: Vec<Result<(), String>> =
                    if write_tasks.len() >= PARALLEL_STAGE_WRITE_THRESHOLD && max_workers > 1 {
                        dynwinrt_codegen::parallel::map_indexed_with_init_and_workers(
                            &write_tasks,
                            max_workers,
                            || {},
                            execute_write,
                        )
                    } else {
                        write_tasks.iter().map(execute_write).collect()
                    };

                let first_error = write_results
                    .iter()
                    .find_map(|res| res.as_ref().err().cloned());
                if let Some(err) = first_error {
                    // Restore any pre-existing staged files to their prior bytes,
                    // remove all newly staged targets (including any partially
                    // written target whose write returned an error), and remove
                    // newly created empty parent directories deepest-first;
                    // tombstones and final_dir remain completely untouched.
                    for task in &write_tasks {
                        if let Some(prior_bytes) = &task.prior_staged_bytes {
                            let _ = fs::write(fs_path(&task.target), prior_bytes);
                        } else {
                            let _ = fs::remove_file(fs_path(&task.target));
                        }
                    }
                    for dir in created_parents.iter().rev() {
                        let _ = fs::remove_dir(fs_path(dir));
                    }
                    return Err(err);
                }

                // Phase 5: Single batched tombstone clear after all staged writes succeed.
                {
                    let mut tombstones = tx.tombstones.write().unwrap();
                    for entry in &prepared {
                        tombstones.files.remove(&entry.windows_key);
                        tombstones.dirs.remove(&entry.windows_key);
                    }
                    for anc_key in all_ancestors.keys() {
                        tombstones.dirs.remove(anc_key);
                    }
                }

                Ok(outcomes)
            }
        }
    }

    pub(crate) fn remove_file(&self, rel: impl AsRef<Path>) -> Result<(), String> {
        let full_rel = normalize_relative_path(&self.prefix, rel.as_ref())?;
        reject_reserved_root_control_path(&full_rel)?;
        match &self.inner {
            OutputViewInner::Direct(root) => {
                let target = root.join(&full_rel);
                match fs::remove_file(fs_path(&target)) {
                    Ok(()) => Ok(()),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                    Err(e) => Err(format!("Failed to remove {}: {e}", target.display())),
                }
            }
            OutputViewInner::Transaction(tx) => {
                let (_, key) = relative_windows_key(&full_rel)?;
                if tx.base_index.links.contains_key(&key) {
                    return Err(format!(
                        "Refusing to remove linked entry '{}'",
                        tx.final_dir.join(&full_rel).display()
                    ));
                }
                let stage_target = tx.stage_dir.join(&full_rel);
                match fs::remove_file(fs_path(&stage_target)) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => {
                        return Err(format!("Failed to remove {}: {e}", stage_target.display()));
                    }
                }
                if let Some(base_entry) = tx.base_index.files.get(&key) {
                    tx.tombstones
                        .write()
                        .unwrap()
                        .files
                        .insert(key, base_entry.relative_path.clone());
                }
                Ok(())
            }
        }
    }

    /// Removes `rel` directory if logically empty. Returns `Ok(true)` if removed or absent,
    /// `Ok(false)` if not empty.
    pub(crate) fn remove_dir_if_empty(&self, rel: impl AsRef<Path>) -> Result<bool, String> {
        let full_rel = normalize_relative_path(&self.prefix, rel.as_ref())?;
        if full_rel.as_os_str().is_empty() {
            return Ok(false);
        }
        reject_reserved_root_control_path(&full_rel)?;
        match &self.inner {
            OutputViewInner::Direct(root) => {
                let target = root.join(&full_rel);
                match fs::remove_dir(fs_path(&target)) {
                    Ok(()) => Ok(true),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
                    Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty => Ok(false),
                    Err(e) => Err(format!("Failed to remove {}: {e}", target.display())),
                }
            }
            OutputViewInner::Transaction(tx) => {
                let (_, key) = relative_windows_key(&full_rel)?;
                if !self.is_dir(rel.as_ref()) {
                    return Ok(true);
                }
                let entries = self.read_dir(rel.as_ref())?;
                if !entries.is_empty() {
                    return Ok(false);
                }
                let stage_target = tx.stage_dir.join(&full_rel);
                match fs::remove_dir(fs_path(&stage_target)) {
                    Ok(()) => {}
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
                        ) => {}
                    Err(e) => {
                        return Err(format!("Failed to remove {}: {e}", stage_target.display()));
                    }
                }
                if let Some(base_dir) = tx.base_index.dirs.get(&key) {
                    tx.tombstones
                        .write()
                        .unwrap()
                        .dirs
                        .insert(key, base_dir.relative_path.clone());
                }
                Ok(true)
            }
        }
    }

    /// Relocate a file from `src_rel` to `dst_rel` without mutating `base_dir`.
    pub(crate) fn rename_file(
        &self,
        src_rel: impl AsRef<Path>,
        dst_rel: impl AsRef<Path>,
    ) -> Result<(), String> {
        let src_full = normalize_relative_path(&self.prefix, src_rel.as_ref())?;
        let dst_full = normalize_relative_path(&self.prefix, dst_rel.as_ref())?;
        reject_reserved_root_control_path(&src_full)?;
        reject_reserved_root_control_path(&dst_full)?;
        match &self.inner {
            OutputViewInner::Direct(root) => {
                let src = root.join(&src_full);
                let dst = root.join(&dst_full);
                if let Some(parent) = dst.parent() {
                    fs::create_dir_all(fs_path(parent))
                        .map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
                }
                fs::rename(fs_path(&src), fs_path(&dst))
                    .map_err(|e| format!("Failed to relocate {}: {e}", src_rel.as_ref().display()))
            }
            OutputViewInner::Transaction(_) => {
                let bytes = self.read(src_rel.as_ref()).map_err(|e| {
                    format!("Failed to relocate {}: {e}", src_rel.as_ref().display())
                })?;
                self.write_bytes(dst_rel.as_ref(), &bytes)?;
                self.remove_file(src_rel.as_ref())
            }
        }
    }
}

pub(crate) fn transaction_nonce(final_dir: &Path) -> String {
    static NEXT_NONCE: AtomicU64 = AtomicU64::new(0);
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let sequence = NEXT_NONCE.fetch_add(1, Ordering::Relaxed);
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    final_dir.hash(&mut hasher);
    timestamp.hash(&mut hasher);
    std::process::id().hash(&mut hasher);
    sequence.hash(&mut hasher);
    format!("{timestamp:032x}{:016x}", hasher.finish())
}

pub(crate) fn transaction_owner_path(directory: &Path) -> PathBuf {
    directory.join(OUTPUT_TRANSACTION_OWNER)
}

fn ensure_non_reparse_dir(directory: &Path) -> Result<(), String> {
    let metadata = fs::symlink_metadata(fs_path(directory))
        .map_err(|error| format!("Failed to inspect {}: {error}", directory.display()))?;
    if is_link_or_reparse_point(&metadata) || !metadata.is_dir() {
        return Err(format!(
            "Invalid generated output transaction directory '{}'",
            directory.display()
        ));
    }
    Ok(())
}

fn ensure_no_reparse_path_components(root: &Path, rel: &Path) -> Result<(), String> {
    ensure_non_reparse_dir(root)?;
    let mut current = root.to_path_buf();
    for component in rel.components() {
        let Component::Normal(segment) = component else {
            return Err(format!(
                "Unsafe transaction recovery path '{}'",
                rel.display()
            ));
        };
        current.push(segment);
        match fs::symlink_metadata(fs_path(&current)) {
            Ok(meta) if is_link_or_reparse_point(&meta) => {
                return Err(format!(
                    "Refusing to follow reparse entry '{}' during transaction recovery",
                    current.display()
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => break,
            Err(e) => {
                return Err(format!("Failed to inspect '{}': {e}", current.display()));
            }
        }
    }
    Ok(())
}

pub(crate) fn write_transaction_owner(directory: &Path, nonce: &str) -> Result<(), String> {
    ensure_non_reparse_dir(directory)?;
    let marker = transaction_owner_path(directory);
    match fs::symlink_metadata(fs_path(&marker)) {
        Ok(_) => {
            return Err(format!(
                "Refusing to overwrite existing transaction ownership marker '{}'",
                marker.display()
            ));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("Failed to inspect {}: {e}", marker.display())),
    }
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(fs_path(&marker))
        .map_err(|error| format!("Failed to create {}: {error}", marker.display()))?;
    use std::io::Write;
    file.write_all(nonce.as_bytes())
        .map_err(|error| format!("Failed to write {}: {error}", marker.display()))
}

pub(crate) fn validate_transaction_owner(directory: &Path, nonce: &str) -> Result<(), String> {
    let metadata = fs::symlink_metadata(directory)
        .map_err(|error| format!("Failed to inspect {}: {error}", directory.display()))?;
    if is_link_or_reparse_point(&metadata) || !metadata.is_dir() {
        return Err(format!(
            "Invalid generated output transaction directory '{}'",
            directory.display()
        ));
    }
    let marker = transaction_owner_path(directory);
    let metadata = fs::symlink_metadata(&marker)
        .map_err(|error| format!("Missing ownership marker '{}': {error}", marker.display()))?;
    if is_link_or_reparse_point(&metadata) || !metadata.is_file() {
        return Err(format!(
            "Invalid transaction ownership marker '{}'",
            marker.display()
        ));
    }
    let actual = fs::read_to_string(&marker)
        .map_err(|error| format!("Failed to read {}: {error}", marker.display()))?;
    if actual != nonce {
        return Err(format!(
            "Transaction ownership marker '{}' does not match the active transaction",
            marker.display()
        ));
    }
    Ok(())
}

pub(crate) fn remove_transaction_owner(directory: &Path, nonce: &str) -> Result<(), String> {
    validate_transaction_owner(directory, nonce)?;
    let marker = transaction_owner_path(directory);
    fs::remove_file(&marker)
        .map_err(|error| format!("Failed to remove {}: {error}", marker.display()))
}

/// Remove a transaction-owned directory in parallel while strictly preserving
/// the ownership marker if any child removal fails.
pub(crate) fn remove_owned_transaction_dir(directory: &Path, nonce: &str) -> Result<(), String> {
    if !directory.exists() {
        return Ok(());
    }
    validate_transaction_owner(directory, nonce)?;
    let marker = transaction_owner_path(directory);

    let mut files_and_links: Vec<PathBuf> = Vec::new();
    let mut subdirs: Vec<PathBuf> = Vec::new();
    let mut stack: Vec<PathBuf> = vec![directory.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let mut entries = fs::read_dir(&dir)
            .map_err(|error| format!("Failed to inspect {}: {error}", dir.display()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| format!("Failed to inspect {}: {error}", dir.display()))?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            if path == marker {
                continue;
            }
            let metadata = match fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(format!("Failed to inspect {}: {e}", path.display())),
            };
            if is_link_entry(&metadata) {
                files_and_links.push(path);
            } else if metadata.file_type().is_dir() {
                subdirs.push(path.clone());
                stack.push(path);
            } else {
                files_and_links.push(path);
            }
        }
    }

    // Remove all files & links in parallel; every entry is attempted and the
    // first error (in deterministic index order) aborts before clearing marker.
    let file_results = parallel_map_indexed(&files_and_links, |path| {
        remove_leaf_no_follow(path)
            .map_err(|error| format!("Failed to remove {}: {error}", path.display()))
    });
    for result in file_results {
        result?;
    }

    // Remove subdirectories deepest-first.
    subdirs.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
    for subdir in &subdirs {
        match fs::remove_dir(subdir) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("Failed to remove {}: {e}", subdir.display())),
        }
    }

    fs::remove_file(&marker)
        .map_err(|error| format!("Failed to remove {}: {error}", marker.display()))?;
    if let Err(error) = fs::remove_dir(directory) {
        let marker_error = write_transaction_owner(directory, nonce).err();
        return Err(format!(
            "Failed to remove {} after clearing its ownership marker: {error}{}",
            directory.display(),
            marker_error
                .map(|error| format!(". Failed to restore ownership marker: {error}"))
                .unwrap_or_default()
        ));
    }
    Ok(())
}

fn remove_leaf_no_follow(path: &Path) -> io::Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if is_link_entry(&metadata) {
        return fs::remove_file(path).or_else(|_| fs::remove_dir(path));
    }
    fs::remove_file(path)
}

pub(crate) fn remove_path_no_follow(path: &Path) -> io::Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if is_link_entry(&metadata) {
        return fs::remove_file(path).or_else(|_| fs::remove_dir(path));
    }
    if metadata.file_type().is_dir() {
        for entry in fs::read_dir(path)? {
            remove_path_no_follow(&entry?.path())?;
        }
        fs::remove_dir(path)
    } else {
        fs::remove_file(path)
    }
}

fn ensure_no_orphaned_transaction_artifacts(parent: &Path, leaf: &str) -> Result<(), String> {
    let stage_prefix = format!(".{leaf}.dynwinrt-stage-").to_ascii_lowercase();
    let backup_prefix = format!(".{leaf}.dynwinrt-backup-").to_ascii_lowercase();
    let commit_prefix = format!(".{leaf}.dynwinrt-commit-").to_ascii_lowercase();
    for entry in fs::read_dir(parent)
        .map_err(|error| format!("Failed to inspect {}: {error}", parent.display()))?
    {
        let entry =
            entry.map_err(|error| format!("Failed to inspect transaction entry: {error}"))?;
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if name.starts_with(&stage_prefix)
            || name.starts_with(&backup_prefix)
            || name.starts_with(&commit_prefix)
        {
            return Err(format!(
                "Incomplete generated output transaction artifact '{}' must be recovered or removed manually",
                entry.path().display()
            ));
        }
    }
    Ok(())
}

#[derive(Default)]
struct OutputTransactionResidue {
    stage: Option<PathBuf>,
    backup: Option<PathBuf>,
    commit_sentinel: Option<PathBuf>,
}

fn commit_sentinel_path(parent: &Path, leaf: &str, nonce: &str) -> PathBuf {
    parent.join(format!(".{leaf}.dynwinrt-commit-{nonce}"))
}

fn commit_sentinel_tmp_path(parent: &Path, leaf: &str, nonce: &str) -> PathBuf {
    parent.join(format!(".{leaf}.dynwinrt-commit-{nonce}.tmp"))
}

fn write_commit_sentinel(parent: &Path, leaf: &str, nonce: &str) -> Result<PathBuf, String> {
    ensure_non_reparse_dir(parent)?;
    let final_path = commit_sentinel_path(parent, leaf, nonce);
    let tmp_path = commit_sentinel_tmp_path(parent, leaf, nonce);
    for candidate in [&final_path, &tmp_path] {
        match fs::symlink_metadata(fs_path(candidate)) {
            Ok(_) => {
                return Err(format!(
                    "Transaction commit sentinel '{}' already exists",
                    candidate.display()
                ));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("Failed to inspect {}: {e}", candidate.display())),
        }
    }
    let write_res = (|| -> Result<(), String> {
        use std::io::Write;
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(fs_path(&tmp_path))
            .map_err(|e| format!("Failed to create {}: {e}", tmp_path.display()))?;
        file.write_all(nonce.as_bytes())
            .map_err(|e| format!("Failed to write {}: {e}", tmp_path.display()))?;
        file.sync_all()
            .map_err(|e| format!("Failed to sync {}: {e}", tmp_path.display()))?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(fs_path(&tmp_path));
        return Err(e);
    }
    if let Err(e) = rename_transaction_path(&tmp_path, &final_path) {
        let _ = fs::remove_file(fs_path(&tmp_path));
        return Err(format!(
            "Failed to publish commit sentinel '{}': {e}",
            final_path.display()
        ));
    }
    Ok(final_path)
}

fn validate_commit_sentinel(path: &Path, nonce: &str) -> Result<(), String> {
    let metadata = fs::symlink_metadata(fs_path(path)).map_err(|e| {
        format!(
            "Failed to inspect commit sentinel '{}': {e}",
            path.display()
        )
    })?;
    if is_link_or_reparse_point(&metadata) || !metadata.is_file() {
        return Err(format!(
            "Invalid transaction commit sentinel '{}'",
            path.display()
        ));
    }
    let actual = fs::read_to_string(fs_path(path))
        .map_err(|e| format!("Failed to read commit sentinel '{}': {e}", path.display()))?;
    if actual != nonce {
        return Err(format!(
            "Transaction commit sentinel '{}' does not match nonce `{nonce}`",
            path.display()
        ));
    }
    Ok(())
}

fn remove_commit_sentinel(path: &Path, nonce: &str) -> Result<(), String> {
    validate_commit_sentinel(path, nonce)?;
    fs::remove_file(fs_path(path))
        .map_err(|e| format!("Failed to remove commit sentinel '{}': {e}", path.display()))
}

#[cfg(test)]
thread_local! {
    pub(crate) static INJECTED_RENAME_FAILURE_SOURCE: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
    static ON_FIRST_PUBLISH_AFTER_RENAME: std::cell::RefCell<Option<Box<dyn FnOnce(&Path)>>> =
        const { std::cell::RefCell::new(None) };
    static ON_JOURNAL_TMP_WRITE: std::cell::RefCell<Option<Box<dyn FnOnce(&Path) -> Result<(), String>>>> =
        const { std::cell::RefCell::new(None) };
}

pub(crate) fn rename_transaction_path(source: &Path, destination: &Path) -> io::Result<()> {
    #[cfg(test)]
    if INJECTED_RENAME_FAILURE_SOURCE.with(|path| path.borrow().as_deref() == Some(source)) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "injected terminal transaction rename failure",
        ));
    }
    const TIMEOUT: Duration = Duration::from_secs(10);
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match fs::rename(fs_path(source), fs_path(destination)) {
            Ok(()) => return Ok(()),
            Err(error)
                if error.kind() == io::ErrorKind::PermissionDenied
                    || error.kind() == io::ErrorKind::WouldBlock
                    || matches!(error.raw_os_error(), Some(5 | 32 | 33)) =>
            {
                if Instant::now() >= deadline {
                    return Err(error);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => return Err(error),
        }
    }
}

fn is_cross_device_error(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::CrossesDevices || matches!(error.raw_os_error(), Some(17 | 18))
}

fn copy_entry_recursive_no_follow(source: &Path, destination: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(fs_path(source))
        .map_err(|e| format!("Failed to inspect {}: {e}", source.display()))?;
    if is_link_entry(&meta) {
        return Err(format!(
            "Cannot fall back to cross-device copy for linked entry '{}'",
            source.display()
        ));
    }
    if meta.is_dir() {
        fs::create_dir_all(fs_path(destination))
            .map_err(|e| format!("Failed to create {}: {e}", destination.display()))?;
        for entry in fs::read_dir(fs_path(source))
            .map_err(|e| format!("Failed to read {}: {e}", source.display()))?
        {
            let entry =
                entry.map_err(|e| format!("Failed to read entry in {}: {e}", source.display()))?;
            copy_entry_recursive_no_follow(&entry.path(), &destination.join(entry.file_name()))?;
        }
        Ok(())
    } else if meta.is_file() {
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(fs_path(parent))
                .map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
        }
        fs::copy(fs_path(source), fs_path(destination)).map_err(|e| {
            format!(
                "Failed to copy {} to {}: {e}",
                source.display(),
                destination.display()
            )
        })?;
        Ok(())
    } else {
        Err(format!(
            "Unsupported entry type for cross-device move: {}",
            source.display()
        ))
    }
}

fn move_entry_with_parents(source: &Path, destination: &Path) -> Result<(), String> {
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(fs_path(parent))
            .map_err(|e| format!("Failed to create parent '{}': {e}", parent.display()))?;
    }
    match rename_transaction_path(source, destination) {
        Ok(()) => Ok(()),
        Err(error) if is_cross_device_error(&error) => {
            copy_entry_recursive_no_follow(source, destination)?;
            remove_path_no_follow(source)
                .map_err(|e| format!("Failed to remove moved source '{}': {e}", source.display()))
        }
        Err(error) => Err(format!(
            "Failed to move '{}' to '{}': {error}",
            source.display(),
            destination.display()
        )),
    }
}

fn validate_journal_relative_path(raw: &str) -> Result<(), String> {
    if raw.is_empty() || raw.contains('\\') {
        return Err(format!(
            "Commit journal contains an invalid relative path `{raw}`"
        ));
    }
    // Enforce the standard Windows relative-path contract (rejects traversal,
    // drive letters, reserved device names, trailing dots/spaces, streams, etc.).
    com::windows_relative_path_key(raw)
        .map_err(|e| format!("Commit journal contains an invalid relative path `{raw}`: {e}"))?;
    let path = Path::new(raw);
    let mut components = path.components();
    let Some(Component::Normal(first)) = components.next() else {
        return Err(format!(
            "Commit journal contains an unsafe relative path `{raw}`"
        ));
    };
    if is_reserved_transaction_entry(first) {
        return Err(format!(
            "Commit journal references reserved transaction control path `{raw}`"
        ));
    }
    for component in components {
        if !matches!(component, Component::Normal(_)) {
            return Err(format!(
                "Commit journal contains an unsafe relative path `{raw}`"
            ));
        }
    }
    Ok(())
}

fn validate_commit_journal(journal: &CommitJournal) -> Result<(), String> {
    match journal {
        CommitJournal::DeltaIntoBackup(delta) => {
            for rel in delta
                .deleted_files
                .iter()
                .chain(&delta.deleted_dirs)
                .chain(&delta.created_dirs)
                .chain(&delta.created_files)
            {
                validate_journal_relative_path(rel)?;
            }
            for entry in &delta.replaced_entries {
                validate_journal_relative_path(&entry.backup_rel)?;
                validate_journal_relative_path(&entry.stage_rel)?;
            }
        }
        CommitJournal::UntouchedIntoStage { moves } => {
            for rel in moves {
                validate_journal_relative_path(rel)?;
            }
        }
    }
    Ok(())
}

fn read_commit_journal(path: &Path) -> Result<Option<CommitJournal>, String> {
    match fs::symlink_metadata(fs_path(path)) {
        Ok(meta) => {
            if is_link_or_reparse_point(&meta) || !meta.is_file() {
                return Err(format!("Invalid commit journal '{}'", path.display()));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(format!(
                "Failed to inspect commit journal '{}': {e}",
                path.display()
            ));
        }
    }
    let content = fs::read_to_string(fs_path(path))
        .map_err(|e| format!("Failed to read commit journal '{}': {e}", path.display()))?;
    let journal: CommitJournal = serde_json::from_str(&content)
        .map_err(|e| format!("Invalid commit journal '{}': {e}", path.display()))?;
    validate_commit_journal(&journal)?;
    Ok(Some(journal))
}

fn write_commit_journal(dir: &Path, journal: &CommitJournal) -> Result<PathBuf, String> {
    ensure_non_reparse_dir(dir)?;
    validate_commit_journal(journal)?;
    let final_path = dir.join(OUTPUT_TRANSACTION_JOURNAL);
    let tmp_path = dir.join(OUTPUT_TRANSACTION_JOURNAL_TMP);
    for candidate in [&final_path, &tmp_path] {
        match fs::symlink_metadata(fs_path(candidate)) {
            Ok(_) => {
                return Err(format!(
                    "Refusing to overwrite existing commit journal artifact '{}'",
                    candidate.display()
                ));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("Failed to inspect '{}': {e}", candidate.display())),
        }
    }
    let content = serde_json::to_string(journal)
        .map_err(|e| format!("Failed to serialize commit journal: {e}"))?;
    // Process-crash atomic journal publication: create_new temp file -> write -> sync_all -> rename.
    let write_res = (|| -> Result<(), String> {
        use std::io::Write;
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(fs_path(&tmp_path))
            .map_err(|e| format!("Failed to create '{}': {e}", tmp_path.display()))?;
        file.write_all(content.as_bytes())
            .map_err(|e| format!("Failed to write '{}': {e}", tmp_path.display()))?;
        file.sync_all()
            .map_err(|e| format!("Failed to sync '{}': {e}", tmp_path.display()))?;
        drop(file);
        #[cfg(test)]
        if let Some(hook) = ON_JOURNAL_TMP_WRITE.with(|slot| slot.borrow_mut().take()) {
            hook(&tmp_path)?;
        }
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(fs_path(&tmp_path));
        return Err(e);
    }
    if let Err(e) = rename_transaction_path(&tmp_path, &final_path) {
        let _ = fs::remove_file(fs_path(&tmp_path));
        return Err(format!(
            "Failed to publish commit journal '{}': {e}",
            final_path.display()
        ));
    }
    Ok(final_path)
}

fn remove_stale_journal_tmp(dir: &Path) -> Result<(), String> {
    let tmp_path = dir.join(OUTPUT_TRANSACTION_JOURNAL_TMP);
    match fs::symlink_metadata(fs_path(&tmp_path)) {
        Ok(meta) => {
            if is_link_or_reparse_point(&meta) || !meta.is_file() {
                return Err(format!(
                    "Invalid temporary commit journal '{}'",
                    tmp_path.display()
                ));
            }
            fs::remove_file(fs_path(&tmp_path))
                .map_err(|e| format!("Failed to remove '{}': {e}", tmp_path.display()))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("Failed to inspect '{}': {e}", tmp_path.display())),
    }
}

fn rollback_delta_journal(
    stage_dir: &Path,
    backup_dir: &Path,
    journal: &DeltaCommitJournal,
) -> Result<(), String> {
    ensure_non_reparse_dir(stage_dir)?;
    ensure_non_reparse_dir(backup_dir)?;
    let undo_dir = stage_dir.join(OUTPUT_TRANSACTION_UNDO_DIR);
    if path_entry_exists(&undo_dir) {
        ensure_non_reparse_dir(&undo_dir)?;
    }

    for rel in journal.created_files.iter().rev() {
        let rel_path = Path::new(rel);
        ensure_no_reparse_path_components(backup_dir, rel_path)?;
        ensure_no_reparse_path_components(stage_dir, rel_path)?;
        let src = backup_dir.join(rel_path);
        let dst = stage_dir.join(rel_path);
        if path_entry_exists(&src) && !path_entry_exists(&dst) {
            move_entry_with_parents(&src, &dst)?;
        }
    }

    for entry in journal.replaced_entries.iter().rev() {
        let backup_rel = Path::new(&entry.backup_rel);
        let stage_rel = Path::new(&entry.stage_rel);
        if path_entry_exists(&undo_dir) {
            ensure_no_reparse_path_components(&undo_dir, backup_rel)?;
        }
        ensure_no_reparse_path_components(backup_dir, stage_rel)?;
        ensure_no_reparse_path_components(backup_dir, backup_rel)?;
        ensure_no_reparse_path_components(stage_dir, stage_rel)?;
        let undo = undo_dir.join(backup_rel);
        let backup_new = backup_dir.join(stage_rel);
        let backup_old = backup_dir.join(backup_rel);
        let stage_new = stage_dir.join(stage_rel);
        if path_entry_exists(&undo) {
            if path_entry_exists(&backup_new) && !path_entry_exists(&stage_new) {
                move_entry_with_parents(&backup_new, &stage_new)?;
            }
            if !path_entry_exists(&backup_old) {
                move_entry_with_parents(&undo, &backup_old)?;
            }
        }
    }

    for rel in journal.created_dirs.iter().rev() {
        let rel_path = Path::new(rel);
        ensure_no_reparse_path_components(backup_dir, rel_path)?;
        let dir = backup_dir.join(rel_path);
        if dir.is_dir() {
            match fs::remove_dir(fs_path(&dir)) {
                Ok(()) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
                    ) => {}
                Err(e) => {
                    return Err(format!(
                        "Failed to remove created directory '{}' during rollback: {e}",
                        dir.display()
                    ));
                }
            }
        }
    }

    for rel in journal.deleted_dirs.iter().rev() {
        let rel_path = Path::new(rel);
        ensure_no_reparse_path_components(backup_dir, rel_path)?;
        let dir = backup_dir.join(rel_path);
        fs::create_dir_all(fs_path(&dir)).map_err(|e| {
            format!(
                "Failed to restore deleted directory '{}' during rollback: {e}",
                dir.display()
            )
        })?;
    }

    for rel in journal.deleted_files.iter().rev() {
        let rel_path = Path::new(rel);
        if path_entry_exists(&undo_dir) {
            ensure_no_reparse_path_components(&undo_dir, rel_path)?;
        }
        ensure_no_reparse_path_components(backup_dir, rel_path)?;
        let undo = undo_dir.join(rel_path);
        let dst = backup_dir.join(rel_path);
        if path_entry_exists(&undo) && !path_entry_exists(&dst) {
            move_entry_with_parents(&undo, &dst)?;
        }
    }

    Ok(())
}

fn rollback_untouched_journal(
    stage_dir: &Path,
    backup_dir: &Path,
    moves: &[String],
) -> Result<(), String> {
    ensure_non_reparse_dir(stage_dir)?;
    ensure_non_reparse_dir(backup_dir)?;
    for rel in moves.iter().rev() {
        let rel_path = Path::new(rel);
        ensure_no_reparse_path_components(stage_dir, rel_path)?;
        ensure_no_reparse_path_components(backup_dir, rel_path)?;
        let src = stage_dir.join(rel_path);
        let dst = backup_dir.join(rel_path);
        if path_entry_exists(&src) && !path_entry_exists(&dst) {
            move_entry_with_parents(&src, &dst)?;
        }
    }
    Ok(())
}

fn recover_journal_and_links_between_stage_and_backup(
    stage_dir: &Path,
    backup_dir: &Path,
) -> Result<(), String> {
    ensure_non_reparse_dir(stage_dir)?;
    ensure_non_reparse_dir(backup_dir)?;
    remove_stale_journal_tmp(stage_dir)?;
    remove_stale_journal_tmp(backup_dir)?;
    let stage_journal_path = stage_dir.join(OUTPUT_TRANSACTION_JOURNAL);
    if let Some(CommitJournal::DeltaIntoBackup(journal)) = read_commit_journal(&stage_journal_path)?
    {
        rollback_delta_journal(stage_dir, backup_dir, &journal)?;
        let _ = fs::remove_file(&stage_journal_path);
    }
    let backup_journal_path = backup_dir.join(OUTPUT_TRANSACTION_JOURNAL);
    if let Some(CommitJournal::UntouchedIntoStage { moves }) =
        read_commit_journal(&backup_journal_path)?
    {
        rollback_untouched_journal(stage_dir, backup_dir, &moves)?;
        let _ = fs::remove_file(&backup_journal_path);
    }
    recover_retained_links_from_stage(stage_dir, backup_dir)?;
    Ok(())
}

fn recover_interrupted_output_transaction(
    parent: &Path,
    leaf: &str,
    final_dir: &Path,
    preflight: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<(), String> {
    ensure_non_reparse_dir(parent)?;
    let stage_prefix = format!(".{leaf}.dynwinrt-stage-");
    let backup_prefix = format!(".{leaf}.dynwinrt-backup-");
    let commit_prefix = format!(".{leaf}.dynwinrt-commit-");
    let mut residues = BTreeMap::<String, OutputTransactionResidue>::new();
    let mut stale_commit_tmps: Vec<PathBuf> = Vec::new();
    for entry in fs::read_dir(parent)
        .map_err(|error| format!("Failed to inspect {}: {error}", parent.display()))?
    {
        let entry =
            entry.map_err(|error| format!("Failed to inspect {}: {error}", parent.display()))?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if let Some(nonce) = name.strip_prefix(&stage_prefix) {
            let residue = residues.entry(nonce.to_string()).or_default();
            if residue.stage.replace(entry.path()).is_some() {
                return Err(format!(
                    "Duplicate generated output transaction residue for nonce `{nonce}`"
                ));
            }
        } else if let Some(nonce) = name.strip_prefix(&backup_prefix) {
            let residue = residues.entry(nonce.to_string()).or_default();
            if residue.backup.replace(entry.path()).is_some() {
                return Err(format!(
                    "Duplicate generated output transaction residue for nonce `{nonce}`"
                ));
            }
        } else if let Some(rest) = name.strip_prefix(&commit_prefix) {
            if rest.ends_with(".tmp") {
                stale_commit_tmps.push(entry.path());
            } else {
                let residue = residues.entry(rest.to_string()).or_default();
                if residue.commit_sentinel.replace(entry.path()).is_some() {
                    return Err(format!(
                        "Duplicate generated output transaction residue for nonce `{rest}`"
                    ));
                }
            }
        }
    }
    for tmp in stale_commit_tmps {
        let meta = fs::symlink_metadata(fs_path(&tmp))
            .map_err(|e| format!("Failed to inspect {}: {e}", tmp.display()))?;
        if is_link_or_reparse_point(&meta) || !meta.is_file() {
            return Err(format!(
                "Invalid temporary transaction commit sentinel '{}'",
                tmp.display()
            ));
        }
        fs::remove_file(fs_path(&tmp))
            .map_err(|e| format!("Failed to remove {}: {e}", tmp.display()))?;
    }
    if residues.is_empty() {
        return preflight(final_dir);
    }
    if residues.len() != 1 {
        return Err(format!(
            "Multiple generated output transaction residues exist for '{}'",
            final_dir.display()
        ));
    }
    let (nonce, residue) = residues.into_iter().next().unwrap();
    if let Some(stage) = &residue.stage {
        validate_transaction_owner(stage, &nonce)?;
    }
    if let Some(backup) = &residue.backup {
        validate_transaction_owner(backup, &nonce)?;
    }
    if let Some(sentinel) = &residue.commit_sentinel {
        validate_commit_sentinel(sentinel, &nonce)?;
    }

    let final_exists = path_entry_exists(final_dir);
    let final_owned = final_exists && transaction_owner_path(final_dir).exists();
    if final_owned {
        validate_transaction_owner(final_dir, &nonce)?;
    }
    preflight(if final_exists {
        final_dir
    } else {
        residue.backup.as_deref().unwrap_or(final_dir)
    })?;

    match (
        final_exists,
        final_owned,
        residue.stage.as_deref(),
        residue.backup.as_deref(),
        residue.commit_sentinel.as_deref(),
    ) {
        (true, false, Some(stage), None, sentinel) => {
            remove_owned_transaction_dir(stage, &nonce)?;
            if let Some(sentinel) = sentinel {
                remove_commit_sentinel(sentinel, &nonce)?;
            }
        }
        (true, false, None, Some(backup), sentinel) => {
            remove_owned_transaction_dir(backup, &nonce)?;
            if let Some(sentinel) = sentinel {
                remove_commit_sentinel(sentinel, &nonce)?;
            }
        }
        (true, false, None, None, Some(sentinel)) => {
            remove_commit_sentinel(sentinel, &nonce)?;
        }
        (true, true, Some(stage), None, sentinel) => {
            remove_transaction_owner(final_dir, &nonce)?;
            remove_owned_transaction_dir(stage, &nonce)?;
            if let Some(sentinel) = sentinel {
                remove_commit_sentinel(sentinel, &nonce)?;
            }
        }
        (true, true, None, Some(backup), sentinel) => {
            remove_transaction_owner(final_dir, &nonce)?;
            remove_owned_transaction_dir(backup, &nonce)?;
            if let Some(sentinel) = sentinel {
                remove_commit_sentinel(sentinel, &nonce)?;
            }
        }
        (true, true, None, None, Some(sentinel)) => {
            // First publish crashed after rename(stage_dir, final_dir) and before
            // removing final_dir/.dynwinrt-transaction-owner.
            remove_transaction_owner(final_dir, &nonce)?;
            remove_commit_sentinel(sentinel, &nonce)?;
        }
        (false, false, Some(stage), Some(backup), None) => {
            recover_journal_and_links_between_stage_and_backup(stage, backup)?;
            rename_transaction_path(backup, final_dir).map_err(|error| {
                format!(
                    "Failed to restore interrupted output backup '{}' to '{}': {error}",
                    backup.display(),
                    final_dir.display()
                )
            })?;
            remove_transaction_owner(final_dir, &nonce)?;
            remove_owned_transaction_dir(stage, &nonce)?;
        }
        (false, false, Some(stage), None, sentinel) => {
            remove_owned_transaction_dir(stage, &nonce)?;
            if let Some(sentinel) = sentinel {
                remove_commit_sentinel(sentinel, &nonce)?;
            }
        }
        (false, false, None, Some(backup), None) => {
            ensure_non_reparse_dir(backup)?;
            remove_stale_journal_tmp(backup)?;
            let backup_journal_path = backup.join(OUTPUT_TRANSACTION_JOURNAL);
            if path_entry_exists(&backup_journal_path) {
                let meta = fs::symlink_metadata(fs_path(&backup_journal_path)).map_err(|e| {
                    format!("Failed to inspect '{}': {e}", backup_journal_path.display())
                })?;
                if is_link_or_reparse_point(&meta) || !meta.is_file() {
                    return Err(format!(
                        "Invalid commit journal '{}'",
                        backup_journal_path.display()
                    ));
                }
                fs::remove_file(fs_path(&backup_journal_path)).map_err(|e| {
                    format!("Failed to remove '{}': {e}", backup_journal_path.display())
                })?;
            }
            rename_transaction_path(backup, final_dir).map_err(|error| {
                format!(
                    "Failed to restore interrupted output backup '{}' to '{}': {error}",
                    backup.display(),
                    final_dir.display()
                )
            })?;
            remove_transaction_owner(final_dir, &nonce)?;
        }
        (false, false, None, None, Some(sentinel)) => {
            remove_commit_sentinel(sentinel, &nonce)?;
        }
        _ => {
            return Err(format!(
                "Ambiguous generated output transaction residue for '{}'",
                final_dir.display()
            ));
        }
    }
    Ok(())
}

fn inject_output_transaction_failure(point: &str) -> Result<(), String> {
    if std::env::var("DYNWINRT_CODEGEN_TEST_FAIL_OUTPUT_COMMIT").as_deref() == Ok(point) {
        Err(format!("Injected output transaction failure at `{point}`"))
    } else {
        Ok(())
    }
}

fn remove_committed_backup(path: &Path, nonce: &str) -> Result<(), String> {
    if std::env::var("DYNWINRT_CODEGEN_TEST_FAIL_BACKUP_CLEANUP").as_deref() == Ok("partial") {
        validate_transaction_owner(path, nonce)?;
        let mut entries = fs::read_dir(path)
            .map_err(|error| format!("Failed to inspect {}: {error}", path.display()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| format!("Failed to inspect {}: {error}", path.display()))?;
        entries.sort_by_key(|entry| entry.file_name());
        if let Some(entry) = entries
            .iter()
            .find(|entry| entry.file_name() != OUTPUT_TRANSACTION_OWNER)
        {
            remove_path_no_follow(&entry.path())
                .map_err(|error| format!("Failed to remove {}: {error}", entry.path().display()))?;
        }
        return Err("injected partial backup cleanup failure".into());
    }
    remove_owned_transaction_dir(path, nonce)
}

/// Read-only parallel BFS scan of `final_dir` that validates path hygiene,
/// collects retained symlinks/reparse points, and builds `BaseIndex` with
/// zero file copies or hard links.
fn scan_base_directory(root: &Path) -> Result<(BaseIndex, Vec<RetainedLink>), String> {
    struct InspectedEntry {
        parent_key: String,
        file_name: OsString,
        relative_path: PathBuf,
        display_path: String,
        windows_key: String,
        kind: InspectedKind,
    }
    enum InspectedKind {
        Link,
        Dir(PathBuf),
        File(u64),
    }

    let mut base_index = BaseIndex::default();
    let mut retained_links = Vec::new();
    let mut seen_paths = BTreeMap::<String, String>::new();
    let mut current_dirs: Vec<(String, PathBuf)> = vec![(String::new(), root.to_path_buf())];

    while !current_dirs.is_empty() {
        let dir_reads = parallel_map_indexed(&current_dirs, |(parent_key, dir)| {
            let mut raw = Vec::new();
            for entry in fs::read_dir(fs_path(dir))
                .map_err(|e| format!("Failed to read {}: {}", dir.display(), e))?
            {
                let entry = entry
                    .map_err(|e| format!("Failed to read entry in {}: {}", dir.display(), e))?;
                raw.push((parent_key.clone(), entry.file_name(), entry.path()));
            }
            Ok::<_, String>(raw)
        });
        let mut level_raw = Vec::new();
        for res in dir_reads {
            level_raw.extend(res?);
        }
        if level_raw.is_empty() {
            break;
        }

        let inspected = parallel_map_indexed(&level_raw, |(parent_key, file_name, path)| {
            let metadata = fs::symlink_metadata(fs_path(path))
                .map_err(|e| format!("Failed to inspect {}: {}", path.display(), e))?;
            let relative_path = path.strip_prefix(root).map_err(|error| {
                format!(
                    "Failed to make '{}' relative to '{}': {error}",
                    path.display(),
                    root.display()
                )
            })?;
            let display_path = relative_output_path(relative_path)?;
            let windows_key = com::windows_relative_path_key(&display_path)?;
            if parent_key.is_empty() && is_reserved_root_control_key(&windows_key) {
                if windows_key.eq_ignore_ascii_case(OUTPUT_TRANSACTION_OWNER) {
                    return Err(format!(
                        "Generated output '{}' contains a reserved transaction ownership marker",
                        root.display()
                    ));
                }
                return Err(format!(
                    "Generated output '{}' contains a reserved transaction control entry '{}'",
                    root.display(),
                    display_path
                ));
            }
            let kind = if is_link_entry(&metadata) {
                fs::read_link(fs_path(path)).map_err(|error| {
                    format!(
                        "Unsupported reparse entry '{}': {error}. Only filesystem links understood by std::fs::read_link are retained",
                        path.display()
                    )
                })?;
                InspectedKind::Link
            } else if metadata.file_type().is_dir() {
                InspectedKind::Dir(path.clone())
            } else if metadata.file_type().is_file() {
                InspectedKind::File(metadata.len())
            } else {
                return Err(format!(
                    "Unsupported filesystem entry in output: {}",
                    path.display()
                ));
            };
            Ok::<_, String>(InspectedEntry {
                parent_key: parent_key.clone(),
                file_name: file_name.clone(),
                relative_path: relative_path.to_path_buf(),
                display_path,
                windows_key,
                kind,
            })
        });

        let mut next_dirs = Vec::new();
        for res in inspected {
            let item = res?;
            if let Some(existing) =
                seen_paths.insert(item.windows_key.clone(), item.display_path.clone())
                && existing != item.display_path
            {
                return Err(format!(
                    "Output contains case-insensitive Windows path aliases: '{existing}' and '{}'",
                    item.display_path
                ));
            }
            match item.kind {
                InspectedKind::Link => {
                    let link = RetainedLink {
                        relative_path: item.relative_path.clone(),
                        display_path: item.display_path.clone(),
                        windows_key: item.windows_key.clone(),
                    };
                    base_index
                        .children_by_dir
                        .entry(item.parent_key)
                        .or_default()
                        .push(BaseChildEntry {
                            file_name: item.file_name,
                            display_path: item.display_path,
                            windows_key: item.windows_key.clone(),
                            is_dir: false,
                            is_link: true,
                        });
                    base_index.links.insert(item.windows_key, link.clone());
                    retained_links.push(link);
                }
                InspectedKind::Dir(dir_path) => {
                    base_index
                        .children_by_dir
                        .entry(item.parent_key)
                        .or_default()
                        .push(BaseChildEntry {
                            file_name: item.file_name,
                            display_path: item.display_path.clone(),
                            windows_key: item.windows_key.clone(),
                            is_dir: true,
                            is_link: false,
                        });
                    base_index.dirs.insert(
                        item.windows_key.clone(),
                        BaseDirEntry {
                            relative_path: item.relative_path,
                            display_path: item.display_path,
                        },
                    );
                    next_dirs.push((item.windows_key, dir_path));
                }
                InspectedKind::File(len) => {
                    base_index
                        .children_by_dir
                        .entry(item.parent_key)
                        .or_default()
                        .push(BaseChildEntry {
                            file_name: item.file_name,
                            display_path: item.display_path.clone(),
                            windows_key: item.windows_key.clone(),
                            is_dir: false,
                            is_link: false,
                        });
                    base_index.files.insert(
                        item.windows_key,
                        BaseFileEntry {
                            relative_path: item.relative_path,
                            display_path: item.display_path,
                            len,
                        },
                    );
                }
            }
        }
        next_dirs.sort_by(|a, b| a.0.cmp(&b.0));
        current_dirs = next_dirs;
    }

    retained_links.sort_by(|a, b| a.windows_key.cmp(&b.windows_key));
    for children in base_index.children_by_dir.values_mut() {
        children.sort_by(|a, b| a.file_name.cmp(&b.file_name));
    }
    Ok((base_index, retained_links))
}

#[derive(Debug)]
struct StageEntry {
    windows_key: String,
    is_directory: bool,
}

struct StageScan {
    entries: Vec<StageEntry>,
    files: BTreeMap<String, String>,
    dirs: BTreeMap<String, String>,
}

fn scan_stage_directory(root: &Path) -> Result<StageScan, String> {
    fn collect_paths(
        root: &Path,
        directory: &Path,
        paths: &mut Vec<PathBuf>,
    ) -> Result<(), String> {
        for entry in fs::read_dir(fs_path(directory)).map_err(|error| {
            format!(
                "Failed to read staged directory '{}': {error}",
                directory.display()
            )
        })? {
            let entry = entry.map_err(|error| {
                format!(
                    "Failed to read staged entry in '{}': {error}",
                    directory.display()
                )
            })?;
            let path = entry.path();
            if directory == root {
                let name = entry.file_name();
                if name
                    .to_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case(OUTPUT_TRANSACTION_OWNER))
                {
                    let meta = fs::symlink_metadata(fs_path(&path)).map_err(|error| {
                        format!("Failed to inspect '{}': {error}", path.display())
                    })?;
                    if is_link_entry(&meta) || !meta.is_file() {
                        return Err(format!(
                            "Invalid transaction ownership marker '{}'",
                            path.display()
                        ));
                    }
                    continue;
                }
                if is_reserved_transaction_entry(&name) {
                    return Err(format!(
                        "Generated stage contains reserved transaction artifact '{}'",
                        path.display()
                    ));
                }
            }
            paths.push(path.clone());
            if entry
                .file_type()
                .map_err(|error| {
                    format!(
                        "Failed to inspect staged entry '{}': {error}",
                        path.display()
                    )
                })?
                .is_dir()
            {
                let metadata = fs::symlink_metadata(fs_path(&path)).map_err(|error| {
                    format!(
                        "Failed to inspect staged entry '{}': {error}",
                        path.display()
                    )
                })?;
                if is_link_entry(&metadata) {
                    return Err(format!(
                        "Generated stage contains an unsupported reparse entry: '{}'",
                        path.display()
                    ));
                }
                collect_paths(root, &path, paths)?;
            }
        }
        Ok(())
    }

    let mut paths = Vec::new();
    collect_paths(root, root, &mut paths)?;
    let results = parallel_map_indexed(&paths, |path| {
        let metadata = fs::symlink_metadata(fs_path(path)).map_err(|error| {
            format!(
                "Failed to inspect staged entry '{}': {error}",
                path.display()
            )
        })?;
        if is_link_entry(&metadata) {
            return Err(format!(
                "Generated stage contains an unsupported reparse entry: '{}'",
                path.display()
            ));
        }
        let relative = path.strip_prefix(root).map_err(|error| {
            format!(
                "Failed to make staged path '{}' relative to '{}': {error}",
                path.display(),
                root.display()
            )
        })?;
        let display = relative_output_path(relative)?;
        let windows_key = com::windows_relative_path_key(&display)?;
        Ok::<(String, String, bool), String>((windows_key, display, metadata.file_type().is_dir()))
    });

    let mut seen = BTreeMap::<String, String>::new();
    let mut entries = Vec::with_capacity(results.len());
    let mut files = BTreeMap::new();
    let mut dirs = BTreeMap::new();
    for res in results {
        let (windows_key, display, is_directory) = res?;
        if let Some(existing) = seen.insert(windows_key.clone(), display.clone())
            && existing != display
        {
            return Err(format!(
                "Generated stage contains case-insensitive Windows path aliases: '{existing}' and '{display}'"
            ));
        }
        if is_directory {
            dirs.insert(windows_key.clone(), display);
        } else {
            files.insert(windows_key.clone(), display);
        }
        entries.push(StageEntry {
            windows_key,
            is_directory,
        });
    }
    Ok(StageScan {
        entries,
        files,
        dirs,
    })
}

#[cfg(test)]
pub(crate) fn validate_retained_links(
    stage_dir: &Path,
    retained_links: &[RetainedLink],
) -> Result<(), String> {
    let scan = scan_stage_directory(stage_dir)?;
    let view = OutputView::direct(stage_dir);
    validate_retained_links_with_scan(&view, &scan, retained_links, None)
}

fn validate_retained_links_with_scan(
    view: &OutputView<'_>,
    stage_scan: &StageScan,
    retained_links: &[RetainedLink],
    tombstones: Option<&TombstoneState>,
) -> Result<(), String> {
    let mut retained_keys = BTreeMap::new();
    let mut manifest_paths = BTreeSet::new();

    let com_manifest_rel = Path::new("com").join(COM_MANIFEST_FILE);
    if view.is_file(&com_manifest_rel) {
        let content = view.read_to_string(&com_manifest_rel).map_err(|error| {
            format!(
                "Failed to read '{}': {error}",
                view.display_path(&com_manifest_rel).display()
            )
        })?;
        let manifest: ComGenerationManifest = serde_json::from_str(&content).map_err(|error| {
            format!(
                "Invalid '{}': {error}",
                view.display_path(&com_manifest_rel).display()
            )
        })?;
        for file in manifest.roots.values().flatten() {
            manifest_paths.insert(com::windows_relative_path_key(&format!("com/{file}"))?);
        }
    }
    let com_py_manifest_rel = Path::new("com").join(COM_PY_MANIFEST_FILE);
    if view.is_file(&com_py_manifest_rel) {
        let content = view.read_to_string(&com_py_manifest_rel).map_err(|error| {
            format!(
                "Failed to read '{}': {error}",
                view.display_path(&com_py_manifest_rel).display()
            )
        })?;
        let manifest: ComPyGenerationManifest =
            serde_json::from_str(&content).map_err(|error| {
                format!(
                    "Invalid '{}': {error}",
                    view.display_path(&com_py_manifest_rel).display()
                )
            })?;
        for file in manifest.roots.values().flatten() {
            manifest_paths.insert(com::windows_relative_path_key(&format!("com/{file}"))?);
        }
    }
    let python_inventory_rel = Path::new(PYTHON_GENERATED_INVENTORY);
    if view.is_file(python_inventory_rel) {
        let content = view.read_to_string(python_inventory_rel).map_err(|error| {
            format!(
                "Failed to read '{}': {error}",
                view.display_path(python_inventory_rel).display()
            )
        })?;
        for file in content.lines().filter(|line| !line.trim().is_empty()) {
            manifest_paths.insert(com::windows_relative_path_key(file.trim())?);
        }
    }

    for link in retained_links {
        if let Some(existing) =
            retained_keys.insert(link.windows_key.clone(), link.display_path.clone())
        {
            return Err(format!(
                "Retained links use the same case-insensitive Windows path: '{existing}' and '{}'",
                link.display_path
            ));
        }
        if link.display_path.split('/').any(|segment| {
            segment.ends_with(".dynwinrt-stage")
                || segment.ends_with(".dynwinrt-backup")
                || segment.ends_with(".dynwinrt-failed-output")
                || segment.ends_with(".dynwinrt-generation.lock")
        }) {
            return Err(format!(
                "Retained link conflicts with transaction lock/residue naming: '{}'",
                link.display_path
            ));
        }
        if let Some(tombstones) = tombstones
            && (tombstones.files.contains_key(&link.windows_key)
                || tombstones.dirs.contains_key(&link.windows_key))
        {
            return Err(format!(
                "Retained link '{}' conflicts with tombstoned path",
                link.display_path
            ));
        }
        for entry in &stage_scan.entries {
            if entry.windows_key == link.windows_key
                || entry
                    .windows_key
                    .starts_with(&format!("{}/", link.windows_key))
                || (!entry.is_directory
                    && link
                        .windows_key
                        .starts_with(&format!("{}/", entry.windows_key)))
            {
                return Err(format!(
                    "Retained link '{}' conflicts with generated stage path '{}'",
                    link.display_path, entry.windows_key
                ));
            }
        }
        for managed in &manifest_paths {
            if managed == &link.windows_key
                || managed.starts_with(&format!("{}/", link.windows_key))
                || link.windows_key.starts_with(&format!("{managed}/"))
            {
                return Err(format!(
                    "Retained link '{}' conflicts with manifest-owned path '{}'",
                    link.display_path, managed
                ));
            }
        }
    }
    Ok(())
}

fn ensure_non_reparse_parent_components(root: &Path, relative: &Path) -> Result<(), String> {
    ensure_non_reparse_dir(root)?;
    let Some(parent) = relative.parent() else {
        return Ok(());
    };
    if parent.as_os_str().is_empty() {
        return Ok(());
    }
    let mut current = root.to_path_buf();
    for component in parent.components() {
        let Component::Normal(segment) = component else {
            return Err(format!(
                "Unsafe retained link parent path '{}'",
                relative.display()
            ));
        };
        current.push(segment);
        match fs::symlink_metadata(fs_path(&current)) {
            Ok(meta) => {
                if is_link_or_reparse_point(&meta) || !meta.is_dir() {
                    return Err(format!(
                        "Refusing to traverse reparse or non-directory ancestor '{}'",
                        current.display()
                    ));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => break,
            Err(e) => return Err(format!("Failed to inspect '{}': {e}", current.display())),
        }
    }
    Ok(())
}

pub(crate) fn move_retained_links(
    source_root: &Path,
    destination_root: &Path,
    retained_links: &[RetainedLink],
    moved: &mut Vec<PathBuf>,
) -> Result<(), String> {
    ensure_non_reparse_dir(source_root)?;
    ensure_non_reparse_dir(destination_root)?;
    for link in retained_links {
        ensure_non_reparse_parent_components(source_root, &link.relative_path)?;
        ensure_non_reparse_parent_components(destination_root, &link.relative_path)?;
        let source = source_root.join(&link.relative_path);
        let destination = destination_root.join(&link.relative_path);
        let metadata = fs::symlink_metadata(&source).map_err(|error| {
            format!(
                "Failed to inspect retained link '{}' before move: {error}",
                source.display()
            )
        })?;
        if !is_link_entry(&metadata) || fs::read_link(&source).is_err() {
            return Err(format!(
                "Retained reparse entry changed or became unsupported before commit: '{}'",
                source.display()
            ));
        }
        if path_entry_exists(&destination) {
            return Err(format!(
                "Retained link destination already exists in stage: '{}'",
                destination.display()
            ));
        }
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                format!(
                    "Failed to create retained link parent '{}': {error}",
                    parent.display()
                )
            })?;
        }
        rename_transaction_path(&source, &destination).map_err(|error| {
            format!(
                "Failed to move retained link '{}' to '{}': {error}",
                source.display(),
                destination.display()
            )
        })?;
        moved.push(link.relative_path.clone());
    }
    Ok(())
}

pub(crate) fn rollback_retained_links(
    source_root: &Path,
    destination_root: &Path,
    moved: &[PathBuf],
) -> Result<(), String> {
    ensure_non_reparse_dir(source_root)?;
    ensure_non_reparse_dir(destination_root)?;
    for relative in moved.iter().rev() {
        ensure_non_reparse_parent_components(source_root, relative)?;
        ensure_non_reparse_parent_components(destination_root, relative)?;
        let source = source_root.join(relative);
        let destination = destination_root.join(relative);
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                format!(
                    "Failed to recreate retained link parent '{}': {error}",
                    parent.display()
                )
            })?;
        }
        rename_transaction_path(&source, &destination).map_err(|error| {
            format!(
                "Failed to roll retained link '{}' back to '{}': {error}",
                source.display(),
                destination.display()
            )
        })?;
    }
    Ok(())
}

fn recover_retained_links_from_stage(stage_dir: &Path, backup_dir: &Path) -> Result<(), String> {
    if !path_entry_exists(stage_dir) {
        return Ok(());
    }
    ensure_non_reparse_dir(stage_dir)?;
    ensure_non_reparse_dir(backup_dir)?;
    let retained_links = discover_retained_links(stage_dir)?;
    let mut moved = Vec::new();
    move_retained_links(stage_dir, backup_dir, &retained_links, &mut moved)
}

fn discover_retained_links(root: &Path) -> Result<Vec<RetainedLink>, String> {
    let mut links = Vec::new();
    let mut seen = BTreeMap::new();
    discover_retained_links_inner(root, root, &mut links, &mut seen)?;
    Ok(links)
}

fn discover_retained_links_inner(
    root: &Path,
    directory: &Path,
    links: &mut Vec<RetainedLink>,
    seen: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    for entry in fs::read_dir(directory).map_err(|error| {
        format!(
            "Failed to read transaction stage '{}': {error}",
            directory.display()
        )
    })? {
        let entry = entry.map_err(|error| {
            format!(
                "Failed to read transaction stage entry in '{}': {error}",
                directory.display()
            )
        })?;
        let path = entry.path();
        if directory == root && is_reserved_transaction_entry(&entry.file_name()) {
            continue;
        }
        let metadata = fs::symlink_metadata(&path).map_err(|error| {
            format!(
                "Failed to inspect transaction stage entry '{}': {error}",
                path.display()
            )
        })?;
        let relative = path.strip_prefix(root).map_err(|error| {
            format!(
                "Failed to make transaction stage entry '{}' relative to '{}': {error}",
                path.display(),
                root.display()
            )
        })?;
        let display_path = relative_output_path(relative)?;
        let windows_key = com::windows_relative_path_key(&display_path)?;
        if let Some(existing) = seen.insert(windows_key.clone(), display_path.clone())
            && existing != display_path
        {
            return Err(format!(
                "Transaction stage contains case-insensitive Windows path aliases: '{existing}' and '{display_path}'"
            ));
        }
        if is_link_entry(&metadata) {
            fs::read_link(&path).map_err(|error| {
                format!(
                    "Unsupported reparse entry in transaction stage '{}': {error}",
                    path.display()
                )
            })?;
            links.push(RetainedLink {
                relative_path: relative.to_path_buf(),
                display_path,
                windows_key,
            });
        } else if metadata.file_type().is_dir() {
            discover_retained_links_inner(root, &path, links, seen)?;
        }
    }
    Ok(())
}

fn has_key_or_descendant(keys: &BTreeSet<String>, dir_key: &str) -> bool {
    if keys.contains(dir_key) {
        return true;
    }
    let prefix = format!("{dir_key}/");
    keys.range(prefix.clone()..)
        .next()
        .is_some_and(|k| k.starts_with(&prefix))
}

fn is_descendant_of_any(key: &str, ancestors: &HashSet<String>) -> bool {
    let mut current = key;
    while let Some((parent, _)) = current.rsplit_once('/') {
        if ancestors.contains(parent) {
            return true;
        }
        current = parent;
    }
    false
}

fn plan_delta_journal(
    base_index: &BaseIndex,
    stage_scan: &StageScan,
    tombstones: &TombstoneState,
) -> DeltaCommitJournal {
    let mut replaced_dir_keys = HashSet::<String>::new();
    let mut replaced_entries = Vec::<ReplacedEntry>::new();
    let mut deleted_files_set = BTreeMap::<String, String>::new();

    // 1. Detect type-conflict replacements (staged file replacing base dir, or staged dir replacing base file)
    for (key, stage_rel) in &stage_scan.files {
        if let Some(base_dir) = base_index.dirs.get(key) {
            replaced_dir_keys.insert(key.clone());
            replaced_entries.push(ReplacedEntry {
                backup_rel: base_dir.display_path.clone(),
                stage_rel: stage_rel.clone(),
            });
        }
    }
    for key in stage_scan.dirs.keys() {
        if let Some(base_file) = base_index.files.get(key) {
            deleted_files_set.insert(key.clone(), base_file.display_path.clone());
        }
    }

    // 2. Deleted files (tombstoned files not recreated in stage and not under a replaced dir)
    for key in tombstones.files.keys() {
        if stage_scan.files.contains_key(key)
            || replaced_dir_keys.contains(key)
            || is_descendant_of_any(key, &replaced_dir_keys)
        {
            continue;
        }
        if let Some(base_file) = base_index.files.get(key) {
            deleted_files_set.insert(key.clone(), base_file.display_path.clone());
        }
    }
    let deleted_files: Vec<String> = deleted_files_set.into_values().collect();

    // 3. Deleted dirs (deepest-first), excluding dirs recreated in stage or under replaced dirs
    let stage_all_keys: BTreeSet<String> = stage_scan
        .files
        .keys()
        .chain(stage_scan.dirs.keys())
        .cloned()
        .collect();
    let mut deleted_dirs: Vec<String> = tombstones
        .dirs
        .keys()
        .filter(|key| {
            !has_key_or_descendant(&stage_all_keys, key)
                && !replaced_dir_keys.contains(*key)
                && !is_descendant_of_any(key, &replaced_dir_keys)
        })
        .filter_map(|key| base_index.dirs.get(key).map(|d| d.display_path.clone()))
        .collect();
    deleted_dirs.sort_by(|a, b| {
        b.matches('/')
            .count()
            .cmp(&a.matches('/').count())
            .then_with(|| a.cmp(b))
    });

    // 4. Created dirs (shallowest-first)
    let mut created_dirs: Vec<String> = stage_scan
        .dirs
        .iter()
        .filter(|(key, _)| !base_index.dirs.contains_key(*key))
        .map(|(_, rel)| rel.clone())
        .collect();
    created_dirs.sort_by(|a, b| {
        a.matches('/')
            .count()
            .cmp(&b.matches('/').count())
            .then_with(|| a.cmp(b))
    });

    // 5. Replaced regular files & 6. Created files
    let mut created_files = Vec::new();
    for (key, stage_rel) in &stage_scan.files {
        if replaced_dir_keys.contains(key) {
            continue;
        }
        if let Some(base_file) = base_index.files.get(key) {
            replaced_entries.push(ReplacedEntry {
                backup_rel: base_file.display_path.clone(),
                stage_rel: stage_rel.clone(),
            });
        } else {
            created_files.push(stage_rel.clone());
        }
    }

    DeltaCommitJournal {
        deleted_files,
        deleted_dirs,
        created_dirs,
        replaced_entries,
        created_files,
    }
}

fn apply_delta_journal(
    stage_dir: &Path,
    backup_dir: &Path,
    journal: &DeltaCommitJournal,
) -> Result<(), String> {
    ensure_non_reparse_dir(stage_dir)?;
    ensure_non_reparse_dir(backup_dir)?;
    let undo_dir = stage_dir.join(OUTPUT_TRANSACTION_UNDO_DIR);
    match fs::symlink_metadata(fs_path(&undo_dir)) {
        Ok(_) => {
            return Err(format!(
                "Refusing to reuse existing undo directory '{}'",
                undo_dir.display()
            ));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("Failed to inspect '{}': {e}", undo_dir.display())),
    }
    fs::create_dir(fs_path(&undo_dir)).map_err(|e| {
        format!(
            "Failed to create undo directory '{}': {e}",
            undo_dir.display()
        )
    })?;

    for rel in &journal.deleted_files {
        move_entry_with_parents(&backup_dir.join(rel), &undo_dir.join(rel))?;
    }

    for rel in &journal.deleted_dirs {
        let dir = backup_dir.join(rel);
        match fs::remove_dir(fs_path(&dir)) {
            Ok(()) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
                ) => {}
            Err(e) => {
                return Err(format!(
                    "Failed to remove tombstoned directory '{}': {e}",
                    dir.display()
                ));
            }
        }
    }

    for rel in &journal.created_dirs {
        let dir = backup_dir.join(rel);
        fs::create_dir_all(fs_path(&dir))
            .map_err(|e| format!("Failed to create directory '{}': {e}", dir.display()))?;
    }

    for entry in &journal.replaced_entries {
        move_entry_with_parents(
            &backup_dir.join(&entry.backup_rel),
            &undo_dir.join(&entry.backup_rel),
        )?;
        move_entry_with_parents(
            &stage_dir.join(&entry.stage_rel),
            &backup_dir.join(&entry.stage_rel),
        )?;
    }

    inject_output_transaction_failure("mid_delta_apply")?;

    for rel in &journal.created_files {
        move_entry_with_parents(&stage_dir.join(rel), &backup_dir.join(rel))?;
    }

    Ok(())
}

fn plan_untouched_moves_into_stage(
    base_index: &BaseIndex,
    stage_scan: &StageScan,
    tombstones: &TombstoneState,
) -> Vec<String> {
    let mut dirty_keys = BTreeSet::<String>::new();
    dirty_keys.extend(stage_scan.files.keys().cloned());
    dirty_keys.extend(stage_scan.dirs.keys().cloned());
    dirty_keys.extend(tombstones.files.keys().cloned());
    dirty_keys.extend(tombstones.dirs.keys().cloned());
    dirty_keys.extend(base_index.links.keys().cloned());

    let mut moves = Vec::new();
    fn visit(
        dir_key: &str,
        base_index: &BaseIndex,
        dirty_keys: &BTreeSet<String>,
        stage_scan: &StageScan,
        tombstones: &TombstoneState,
        moves: &mut Vec<String>,
    ) {
        let Some(children) = base_index.children_by_dir.get(dir_key) else {
            return;
        };
        for child in children {
            if child.is_link {
                continue;
            }
            if child.is_dir {
                if tombstones.dirs.contains_key(&child.windows_key)
                    || stage_scan.files.contains_key(&child.windows_key)
                {
                    continue;
                }
                if !has_key_or_descendant(dirty_keys, &child.windows_key) {
                    // Entire untouched directory subtree moves in one O(1) rename!
                    moves.push(child.display_path.clone());
                } else {
                    visit(
                        &child.windows_key,
                        base_index,
                        dirty_keys,
                        stage_scan,
                        tombstones,
                        moves,
                    );
                }
            } else if !tombstones.files.contains_key(&child.windows_key)
                && !stage_scan.files.contains_key(&child.windows_key)
                && !stage_scan.dirs.contains_key(&child.windows_key)
            {
                moves.push(child.display_path.clone());
            }
        }
    }

    visit(
        "",
        base_index,
        &dirty_keys,
        stage_scan,
        tombstones,
        &mut moves,
    );
    moves
}

impl OutputTransaction {
    const LOCK_TIMEOUT: Duration = Duration::from_secs(120);

    pub(crate) fn begin(requested_final_dir: &Path) -> Result<Self, String> {
        Self::begin_with_preflight(requested_final_dir, |_| Ok(()))
    }

    pub(crate) fn begin_with_preflight(
        requested_final_dir: &Path,
        preflight: impl FnOnce(&Path) -> Result<(), String>,
    ) -> Result<Self, String> {
        let absolute = if requested_final_dir.is_absolute() {
            requested_final_dir.to_path_buf()
        } else {
            std::env::current_dir()
                .map_err(|e| format!("Failed to resolve current directory: {e}"))?
                .join(requested_final_dir)
        };
        let final_dir = if absolute.exists() {
            let metadata = fs::symlink_metadata(&absolute)
                .map_err(|e| format!("Failed to inspect {}: {}", absolute.display(), e))?;
            if is_link_or_reparse_point(&metadata) {
                return Err(format!(
                    "Generated output path '{}' cannot be a linked directory",
                    requested_final_dir.display()
                ));
            }
            fs::canonicalize(&absolute)
                .map_err(|e| format!("Failed to resolve {}: {}", absolute.display(), e))?
        } else {
            let leaf = absolute.file_name().ok_or_else(|| {
                format!(
                    "Invalid generated output directory '{}'",
                    requested_final_dir.display()
                )
            })?;
            let parent = absolute.parent().unwrap_or_else(|| Path::new("."));
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create {}: {}", parent.display(), e))?;
            fs::canonicalize(parent)
                .map_err(|e| format!("Failed to resolve {}: {}", parent.display(), e))?
                .join(leaf)
        };
        let parent = final_dir.parent().unwrap_or_else(|| Path::new("."));
        let leaf = final_dir
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| {
                format!(
                    "Invalid generated output directory '{}'",
                    requested_final_dir.display()
                )
            })?;
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create {}: {}", parent.display(), e))?;

        let lock_path = parent.join(format!(".{}.dynwinrt-lock", leaf));
        if lock_path.exists() {
            let metadata = fs::symlink_metadata(&lock_path)
                .map_err(|error| format!("Failed to inspect {}: {error}", lock_path.display()))?;
            if is_link_or_reparse_point(&metadata) || !metadata.is_file() {
                return Err(format!(
                    "Invalid generated output lock '{}'",
                    lock_path.display()
                ));
            }
        }
        let lock_file = fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|error| {
                format!(
                    "Failed to open generated output lock '{}': {error}",
                    lock_path.display()
                )
            })?;
        let deadline = Instant::now() + Self::LOCK_TIMEOUT;
        loop {
            match lock_file.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) => {
                    if Instant::now() >= deadline {
                        return Err(format!(
                            "Timed out after {} seconds waiting for generated output lock '{}'",
                            Self::LOCK_TIMEOUT.as_secs(),
                            lock_path.display()
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(std::fs::TryLockError::Error(error)) => {
                    return Err(format!(
                        "Failed to acquire generated output lock '{}': {error}",
                        lock_path.display()
                    ));
                }
            }
        }
        if let Ok(marker) = std::env::var("DYNWINRT_CODEGEN_TEST_OUTPUT_LOCK_MARKER") {
            fs::write(&marker, b"locked").map_err(|error| {
                format!("Failed to write output-lock marker '{marker}': {error}")
            })?;
        }
        if let Ok(delay) = std::env::var("DYNWINRT_CODEGEN_TEST_HOLD_OUTPUT_LOCK_MS") {
            let delay = delay
                .parse::<u64>()
                .map_err(|error| format!("Invalid output-lock delay '{delay}': {error}"))?;
            std::thread::sleep(Duration::from_millis(delay));
        }

        recover_interrupted_output_transaction(parent, leaf, &final_dir, preflight)?;
        ensure_no_orphaned_transaction_artifacts(parent, leaf)?;
        Self::stage(&final_dir, parent, leaf, Some(lock_file))
    }

    /// Render a receipt against the same base, without locking, recovering, or
    /// creating any of the requested output directories.
    pub(crate) fn preview(final_dir: &Path) -> Result<Self, String> {
        let parent = final_dir
            .ancestors()
            .skip(1)
            .find(|p| p.is_dir())
            .ok_or("Cannot find a directory for the dry-run preview")?;
        Self::stage(final_dir, parent, "preview", None)
    }

    fn stage(
        final_dir: &Path,
        parent: &Path,
        leaf: &str,
        lock_file: Option<fs::File>,
    ) -> Result<Self, String> {
        let final_dir = final_dir.to_path_buf();
        let nonce = transaction_nonce(&final_dir);
        let stage_dir = parent.join(format!(".{leaf}.dynwinrt-stage-{nonce}"));
        let backup_dir = parent.join(format!(".{leaf}.dynwinrt-backup-{nonce}"));
        if stage_dir.exists() || backup_dir.exists() {
            return Err("Generated output transaction nonce collision".into());
        }
        fs::create_dir(&stage_dir)
            .map_err(|error| format!("Failed to create {}: {error}", stage_dir.display()))?;
        if let Err(error) = write_transaction_owner(&stage_dir, &nonce) {
            let _ = fs::remove_dir(&stage_dir);
            return Err(error);
        }
        let had_existing_output = final_dir.exists();
        let (base_index, retained_links) = if had_existing_output {
            if !final_dir.is_dir() {
                let _ = remove_owned_transaction_dir(&stage_dir, &nonce);
                return Err(format!(
                    "Generated output path '{}' is not a directory",
                    final_dir.display()
                ));
            }
            if transaction_owner_path(&final_dir).exists() {
                let _ = remove_owned_transaction_dir(&stage_dir, &nonce);
                return Err(format!(
                    "Generated output '{}' contains a reserved transaction ownership marker",
                    final_dir.display()
                ));
            }
            match scan_base_directory(&final_dir) {
                Ok(scanned) => scanned,
                Err(error) => {
                    let _ = remove_owned_transaction_dir(&stage_dir, &nonce);
                    return Err(error);
                }
            }
        } else {
            (BaseIndex::default(), Vec::new())
        };

        Ok(Self {
            final_dir,
            stage_dir,
            backup_dir,
            nonce,
            had_existing_output,
            retained_links,
            base_index,
            tombstones: RwLock::new(TombstoneState::default()),
            generated_files: None,
            lock_file,
            committed: false,
        })
    }

    #[cfg(test)]
    pub(crate) fn stage_dir(&self) -> &Path {
        &self.stage_dir
    }

    pub(crate) fn retained_links(&self) -> &[RetainedLink] {
        &self.retained_links
    }

    pub(crate) fn view(&self) -> OutputView<'_> {
        OutputView::for_transaction(self)
    }

    pub(crate) fn commit(mut self) -> Result<(), String> {
        if self.lock_file.is_none() {
            return Err("Cannot commit an unlocked dry-run preview".into());
        }
        validate_transaction_owner(&self.stage_dir, &self.nonce)?;
        let stage_scan = scan_stage_directory(&self.stage_dir)?;
        let tombstones_snapshot = self.tombstones.read().unwrap().clone();
        let view = OutputView::for_transaction(&self);
        validate_retained_links_with_scan(
            &view,
            &stage_scan,
            &self.retained_links,
            Some(&tombstones_snapshot),
        )?;
        inject_output_transaction_failure("before_publish")?;

        let had_existing_output = self.had_existing_output;
        let cwd_relative = std::env::current_dir()
            .ok()
            .and_then(|cwd| fs::canonicalize(cwd).ok())
            .and_then(|cwd| {
                cwd.strip_prefix(&self.final_dir)
                    .ok()
                    .map(Path::to_path_buf)
            });
        if cwd_relative.is_some() {
            let parent = self.final_dir.parent().unwrap_or_else(|| Path::new("."));
            std::env::set_current_dir(parent).map_err(|e| {
                format!(
                    "Failed to leave generated output directory '{}' before replacement: {}",
                    self.final_dir.display(),
                    e
                )
            })?;
        }
        let cwd_output_dir = self.final_dir.clone();
        let restore_cwd = |relative: &Option<PathBuf>| -> Result<(), String> {
            if let Some(relative) = relative {
                let destination = cwd_output_dir.join(relative);
                std::env::set_current_dir(&destination).map_err(|e| {
                    format!(
                        "Failed to restore current directory '{}': {}",
                        destination.display(),
                        e
                    )
                })?;
            }
            Ok(())
        };

        if !had_existing_output {
            let parent = self.final_dir.parent().unwrap_or_else(|| Path::new("."));
            let leaf = self
                .final_dir
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| {
                    format!(
                        "Invalid generated output directory '{}'",
                        self.final_dir.display()
                    )
                })?;
            let sentinel = write_commit_sentinel(parent, leaf, &self.nonce)?;
            if let Err(error) = rename_transaction_path(&self.stage_dir, &self.final_dir) {
                let _ = remove_commit_sentinel(&sentinel, &self.nonce);
                let restore_error = restore_cwd(&cwd_relative).err();
                return Err(format!(
                    "Failed to replace generated output directory '{}': {}",
                    self.final_dir.display(),
                    error
                ) + &restore_error
                    .map(|error| format!(". {error}"))
                    .unwrap_or_default());
            }
            #[cfg(test)]
            if let Some(hook) = ON_FIRST_PUBLISH_AFTER_RENAME.with(|slot| slot.borrow_mut().take())
            {
                hook(&self.final_dir);
            }
            restore_cwd(&cwd_relative)?;
            remove_transaction_owner(&self.final_dir, &self.nonce)?;
            remove_commit_sentinel(&sentinel, &self.nonce)?;
            self.committed = true;
            if let Err(error) = inject_output_transaction_failure("after_publish") {
                return Err(format!(
                    "{error}. The complete output remains committed at '{}'",
                    self.final_dir.display()
                ));
            }
            return Ok(());
        }

        // Existing output: hide final_dir -> backup_dir before mutating either side.
        write_transaction_owner(&self.final_dir, &self.nonce)?;
        if let Err(error) = rename_transaction_path(&self.final_dir, &self.backup_dir) {
            let _ = remove_transaction_owner(&self.final_dir, &self.nonce);
            let restore_error = restore_cwd(&cwd_relative).err();
            return Err(format!(
                "Failed to stage existing output '{}' for replacement: {}",
                self.final_dir.display(),
                error
            ) + &restore_error
                .map(|error| format!(". {error}"))
                .unwrap_or_default());
        }
        if let Err(error) = inject_output_transaction_failure("after_backup_rename") {
            let rollback_error = rename_transaction_path(&self.backup_dir, &self.final_dir).err();
            if rollback_error.is_none() {
                let _ = remove_transaction_owner(&self.final_dir, &self.nonce);
            }
            let restore_error = restore_cwd(&cwd_relative).err();
            return Err(error
                + &rollback_error
                    .map(|error| {
                        format!(
                            ". Failed to restore output directory '{}': {error}. The original output remains at '{}'",
                            self.final_dir.display(),
                            self.backup_dir.display()
                        )
                    })
                    .unwrap_or_default()
                + &restore_error
                    .map(|error| format!(". {error}"))
                    .unwrap_or_default());
        }

        // Choose O(Changed) merge direction:
        // - DeltaIntoBackup when untouched retained files dominate (standard incremental case).
        // - UntouchedIntoStage when almost all base files were wiped/replaced (e.g. Python clean).
        let untouched_base_files = self
            .base_index
            .files
            .keys()
            .filter(|k| {
                !tombstones_snapshot.files.contains_key(*k) && !stage_scan.files.contains_key(*k)
            })
            .count();
        let tombstoned_base_files = tombstones_snapshot
            .files
            .keys()
            .filter(|k| self.base_index.files.contains_key(*k))
            .count();
        let delta_ops = stage_scan.files.len() + tombstoned_base_files;
        let use_delta_into_backup = untouched_base_files > 0 && delta_ops <= untouched_base_files;

        if use_delta_into_backup {
            // Verify retained links remain intact inside backup_dir before mutating anything.
            for link in &self.retained_links {
                let source = self.backup_dir.join(&link.relative_path);
                let ok = fs::symlink_metadata(&source)
                    .map(|m| is_link_entry(&m) && fs::read_link(&source).is_ok())
                    .unwrap_or(false);
                if !ok {
                    let rollback_error =
                        rename_transaction_path(&self.backup_dir, &self.final_dir).err();
                    if rollback_error.is_none() {
                        let _ = remove_transaction_owner(&self.final_dir, &self.nonce);
                    }
                    let restore_error = restore_cwd(&cwd_relative).err();
                    return Err(format!(
                        "Retained reparse entry changed or became unsupported before commit: '{}'",
                        source.display()
                    ) + &rollback_error
                        .map(|e| format!(". Output rollback failed: {e}"))
                        .unwrap_or_default()
                        + &restore_error.map(|e| format!(". {e}")).unwrap_or_default());
                }
            }
            if let Err(error) = inject_output_transaction_failure("after_link_move") {
                let rollback_error =
                    rename_transaction_path(&self.backup_dir, &self.final_dir).err();
                if rollback_error.is_none() {
                    let _ = remove_transaction_owner(&self.final_dir, &self.nonce);
                }
                let restore_error = restore_cwd(&cwd_relative).err();
                return Err(error
                    + &rollback_error
                        .map(|e| format!(". Output rollback failed: {e}"))
                        .unwrap_or_default()
                    + &restore_error.map(|e| format!(". {e}")).unwrap_or_default());
            }

            let journal = plan_delta_journal(&self.base_index, &stage_scan, &tombstones_snapshot);
            let journal_path = match write_commit_journal(
                &self.stage_dir,
                &CommitJournal::DeltaIntoBackup(journal.clone()),
            ) {
                Ok(path) => path,
                Err(error) => {
                    let rollback_error =
                        rename_transaction_path(&self.backup_dir, &self.final_dir).err();
                    if rollback_error.is_none() {
                        let _ = remove_transaction_owner(&self.final_dir, &self.nonce);
                    }
                    let restore_error = restore_cwd(&cwd_relative).err();
                    return Err(error
                        + &rollback_error
                            .map(|e| format!(". Output rollback failed: {e}"))
                            .unwrap_or_default()
                        + &restore_error.map(|e| format!(". {e}")).unwrap_or_default());
                }
            };

            if let Err(error) = apply_delta_journal(&self.stage_dir, &self.backup_dir, &journal) {
                let rollback_err =
                    rollback_delta_journal(&self.stage_dir, &self.backup_dir, &journal).err();
                let output_rollback_err = rollback_err
                    .is_none()
                    .then(|| {
                        let _ = fs::remove_file(&journal_path);
                        rename_transaction_path(&self.backup_dir, &self.final_dir).err()
                    })
                    .flatten();
                if rollback_err.is_none() && output_rollback_err.is_none() {
                    let _ = remove_transaction_owner(&self.final_dir, &self.nonce);
                }
                let restore_error = restore_cwd(&cwd_relative).err();
                return Err(format!(
                    "Failed to apply staged output delta for '{}': {error}",
                    self.final_dir.display()
                ) + &rollback_err
                    .map(|e| format!(". Delta rollback failed: {e}"))
                    .unwrap_or_default()
                    + if self.final_dir.exists() {
                        ""
                    } else {
                        ". Owner-marked stage and backup residue was preserved for the next locked recovery"
                    }
                    + &output_rollback_err
                        .map(|e| {
                            format!(
                                ". Output rollback failed: {e}. The original output remains at '{}'",
                                self.backup_dir.display()
                            )
                        })
                        .unwrap_or_default()
                    + &restore_error
                        .map(|e| format!(". {e}"))
                        .unwrap_or_default());
            }

            if let Err(error) = rename_transaction_path(&self.backup_dir, &self.final_dir) {
                let rollback_err =
                    rollback_delta_journal(&self.stage_dir, &self.backup_dir, &journal).err();
                if rollback_err.is_none() {
                    let _ = fs::remove_file(&journal_path);
                    if rename_transaction_path(&self.backup_dir, &self.final_dir).is_ok() {
                        let _ = remove_transaction_owner(&self.final_dir, &self.nonce);
                    }
                }
                let restore_error = restore_cwd(&cwd_relative).err();
                return Err(format!(
                    "Failed to publish generated output directory '{}': {error}",
                    self.final_dir.display()
                ) + &rollback_err
                    .map(|e| format!(". Delta rollback failed: {e}"))
                    .unwrap_or_default()
                    + &restore_error.map(|e| format!(". {e}")).unwrap_or_default());
            }

            restore_cwd(&cwd_relative)?;
            remove_transaction_owner(&self.final_dir, &self.nonce)?;
            self.committed = true;
            let post_publish_error = inject_output_transaction_failure("after_publish").err();
            // Rename discarded stage_dir (holding undo backup) -> backup_dir so any
            // cleanup residue uses the standard `.{leaf}.dynwinrt-backup-{nonce}` prefix.
            let cleanup_dir = match rename_transaction_path(&self.stage_dir, &self.backup_dir) {
                Ok(()) => &self.backup_dir,
                Err(_) => &self.stage_dir,
            };
            if let Err(error) = remove_committed_backup(cleanup_dir, &self.nonce) {
                eprintln!(
                    "warning: output committed, but backup cleanup failed for '{}': {error}. \
                     The complete new output remains published; the residue will be retried on the next locked generation.",
                    cleanup_dir.display()
                );
            }
            if let Some(error) = post_publish_error {
                return Err(format!(
                    "{error}. The complete output remains committed at '{}'",
                    self.final_dir.display()
                ));
            }
            return Ok(());
        }

        // Mode B: UntouchedIntoStage (fresh/near-full replacement, e.g. Python clean).
        let untouched_moves =
            plan_untouched_moves_into_stage(&self.base_index, &stage_scan, &tombstones_snapshot);
        let backup_journal_path = if !untouched_moves.is_empty() {
            match write_commit_journal(
                &self.backup_dir,
                &CommitJournal::UntouchedIntoStage {
                    moves: untouched_moves.clone(),
                },
            ) {
                Ok(path) => path,
                Err(error) => {
                    // Clean up any temporary journal file in backup_dir before restoring
                    // backup_dir -> final_dir; if cleanup fails, preserve both owner-marked
                    // stage and backup directories so crash recovery finishes safely.
                    let tmp_cleanup_error = remove_stale_journal_tmp(&self.backup_dir).err();
                    let rollback_error = tmp_cleanup_error
                        .is_none()
                        .then(|| rename_transaction_path(&self.backup_dir, &self.final_dir).err())
                        .flatten();
                    if tmp_cleanup_error.is_none() && rollback_error.is_none() {
                        let _ = remove_transaction_owner(&self.final_dir, &self.nonce);
                    }
                    let restore_error = restore_cwd(&cwd_relative).err();
                    return Err(error
                        + &tmp_cleanup_error
                            .map(|e| format!(". Failed to clean temporary journal: {e}"))
                            .unwrap_or_default()
                        + &rollback_error
                            .map(|e| format!(". Output rollback failed: {e}"))
                            .unwrap_or_default()
                        + &restore_error.map(|e| format!(". {e}")).unwrap_or_default());
                }
            }
        } else {
            self.backup_dir.join(OUTPUT_TRANSACTION_JOURNAL)
        };

        let mut moved_links = Vec::new();
        if let Err(error) = move_retained_links(
            &self.backup_dir,
            &self.stage_dir,
            &self.retained_links,
            &mut moved_links,
        ) {
            let link_rollback_error =
                rollback_retained_links(&self.stage_dir, &self.backup_dir, &moved_links).err();
            let output_rollback_error = link_rollback_error
                .is_none()
                .then(|| {
                    let _ = fs::remove_file(&backup_journal_path);
                    rename_transaction_path(&self.backup_dir, &self.final_dir).err()
                })
                .flatten();
            if link_rollback_error.is_none() && output_rollback_error.is_none() {
                let _ = remove_transaction_owner(&self.final_dir, &self.nonce);
            }
            let restore_error = restore_cwd(&cwd_relative).err();
            return Err(format!(
                "Failed to retain linked filesystem entries while replacing '{}': {}",
                self.final_dir.display(),
                error
            ) + &link_rollback_error
                .map(|error| format!(". Link rollback failed: {error}"))
                .unwrap_or_default()
                + if self.final_dir.exists() {
                    ""
                } else {
                    ". Owner-marked stage and backup residue was preserved for the next locked recovery"
                }
                + &output_rollback_error
                    .map(|error| {
                        format!(
                            ". Output rollback failed: {error}. The original output remains at '{}'",
                            self.backup_dir.display()
                        )
                    })
                    .unwrap_or_default()
                + &restore_error
                    .map(|error| format!(". {error}"))
                    .unwrap_or_default());
        }

        if let Err(error) = inject_output_transaction_failure("after_link_move") {
            let link_rollback_error =
                rollback_retained_links(&self.stage_dir, &self.backup_dir, &moved_links).err();
            let output_rollback_error = link_rollback_error
                .is_none()
                .then(|| {
                    let _ = fs::remove_file(&backup_journal_path);
                    rename_transaction_path(&self.backup_dir, &self.final_dir).err()
                })
                .flatten();
            if link_rollback_error.is_none() && output_rollback_error.is_none() {
                let _ = remove_transaction_owner(&self.final_dir, &self.nonce);
            }
            let restore_error = restore_cwd(&cwd_relative).err();
            return Err(error
                + &link_rollback_error
                    .map(|error| format!(". Link rollback failed: {error}"))
                    .unwrap_or_default()
                + if self.final_dir.exists() {
                    ""
                } else {
                    ". Owner-marked stage and backup residue was preserved for the next locked recovery"
                }
                + &output_rollback_error
                    .map(|error| {
                        format!(
                            ". Output rollback failed: {error}. The original output remains at '{}'",
                            self.backup_dir.display()
                        )
                    })
                    .unwrap_or_default()
                + &restore_error
                    .map(|error| format!(". {error}"))
                    .unwrap_or_default());
        }

        let move_untouched_res = (|| -> Result<(), String> {
            for rel in &untouched_moves {
                move_entry_with_parents(&self.backup_dir.join(rel), &self.stage_dir.join(rel))?;
            }
            inject_output_transaction_failure("mid_untouched_move")?;
            Ok(())
        })();
        if let Err(error) = move_untouched_res {
            let untouched_rb =
                rollback_untouched_journal(&self.stage_dir, &self.backup_dir, &untouched_moves)
                    .err();
            let link_rb = untouched_rb
                .is_none()
                .then(|| {
                    rollback_retained_links(&self.stage_dir, &self.backup_dir, &moved_links).err()
                })
                .flatten();
            let output_rb = (untouched_rb.is_none() && link_rb.is_none())
                .then(|| {
                    let _ = fs::remove_file(&backup_journal_path);
                    rename_transaction_path(&self.backup_dir, &self.final_dir).err()
                })
                .flatten();
            if untouched_rb.is_none() && link_rb.is_none() && output_rb.is_none() {
                let _ = remove_transaction_owner(&self.final_dir, &self.nonce);
            }
            let restore_error = restore_cwd(&cwd_relative).err();
            return Err(format!(
                "Failed to preserve untouched output entries while replacing '{}': {error}",
                self.final_dir.display()
            ) + &untouched_rb
                .map(|e| format!(". Untouched rollback failed: {e}"))
                .unwrap_or_default()
                + &link_rb
                    .map(|e| format!(". Link rollback failed: {e}"))
                    .unwrap_or_default()
                + &output_rb
                    .map(|e| format!(". Output rollback failed: {e}"))
                    .unwrap_or_default()
                + &restore_error.map(|e| format!(". {e}")).unwrap_or_default());
        }

        if let Err(error) = rename_transaction_path(&self.stage_dir, &self.final_dir) {
            rollback_untouched_journal(&self.stage_dir, &self.backup_dir, &untouched_moves)?;
            rollback_retained_links(&self.stage_dir, &self.backup_dir, &moved_links)?;
            let _ = fs::remove_file(&backup_journal_path);
            if let Err(rollback_error) = rename_transaction_path(&self.backup_dir, &self.final_dir)
            {
                return Err(format!(
                    "Failed to replace generated output directory '{}': {}. Rollback also failed: \
                     {}. The original output remains at '{}'",
                    self.final_dir.display(),
                    error,
                    rollback_error,
                    self.backup_dir.display()
                ));
            }
            let _ = remove_transaction_owner(&self.final_dir, &self.nonce);
            let restore_error = restore_cwd(&cwd_relative).err();
            return Err(format!(
                "Failed to replace generated output directory '{}': {}",
                self.final_dir.display(),
                error
            ) + &restore_error
                .map(|error| format!(". {error}"))
                .unwrap_or_default());
        }

        restore_cwd(&cwd_relative)?;
        remove_transaction_owner(&self.final_dir, &self.nonce)?;
        self.committed = true;
        let post_publish_error = inject_output_transaction_failure("after_publish").err();
        if let Err(error) = remove_committed_backup(&self.backup_dir, &self.nonce) {
            eprintln!(
                "warning: output committed, but backup cleanup failed for '{}': {error}. \
                 The complete new output remains published; the residue will be retried on the next locked generation.",
                self.backup_dir.display()
            );
        }
        if let Some(error) = post_publish_error {
            return Err(format!(
                "{error}. The complete output remains committed at '{}'",
                self.final_dir.display()
            ));
        }
        Ok(())
    }
}

impl Drop for OutputTransaction {
    fn drop(&mut self) {
        if !self.committed {
            let mut stage_safe_to_remove = true;
            if self.backup_dir.exists() {
                if self.final_dir.exists() {
                    if validate_transaction_owner(&self.final_dir, &self.nonce).is_ok()
                        && validate_transaction_owner(&self.backup_dir, &self.nonce).is_ok()
                    {
                        let _ = remove_owned_transaction_dir(&self.backup_dir, &self.nonce);
                        let _ = remove_transaction_owner(&self.final_dir, &self.nonce);
                    }
                } else {
                    stage_safe_to_remove = false;
                    if validate_transaction_owner(&self.backup_dir, &self.nonce).is_ok()
                        && recover_journal_and_links_between_stage_and_backup(
                            &self.stage_dir,
                            &self.backup_dir,
                        )
                        .is_ok()
                    {
                        stage_safe_to_remove = true;
                        if rename_transaction_path(&self.backup_dir, &self.final_dir).is_ok() {
                            let _ = remove_transaction_owner(&self.final_dir, &self.nonce);
                        }
                    }
                }
            }
            if stage_safe_to_remove && self.stage_dir.exists() {
                let _ = remove_owned_transaction_dir(&self.stage_dir, &self.nonce);
            }
            if let (Some(parent), Some(leaf)) = (
                self.final_dir.parent(),
                self.final_dir.file_name().and_then(|n| n.to_str()),
            ) {
                let sentinel = commit_sentinel_path(parent, leaf, &self.nonce);
                if validate_commit_sentinel(&sentinel, &self.nonce).is_ok() {
                    // Never delete the commit sentinel until final_dir's owner marker
                    // is explicitly confirmed absent (NotFound) or successfully removed;
                    // transient access/metadata errors must preserve the sentinel so the
                    // next OutputTransaction::begin recovers automatically.
                    let marker = transaction_owner_path(&self.final_dir);
                    let owner_cleared = match fs::symlink_metadata(fs_path(&marker)) {
                        Err(e) if e.kind() == io::ErrorKind::NotFound => true,
                        Ok(_) => remove_transaction_owner(&self.final_dir, &self.nonce).is_ok(),
                        Err(_) => false,
                    };
                    if owner_cleared {
                        let _ = remove_commit_sentinel(&sentinel, &self.nonce);
                    }
                }
            }
        }
        drop(self.lock_file.take());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn tx_test_dir(tag: &str) -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "dynwinrt-output-tx-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn snapshot_files(root: &Path) -> BTreeMap<String, Vec<u8>> {
        fn visit(root: &Path, current: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
            let mut entries = fs::read_dir(current)
                .unwrap()
                .map(Result::unwrap)
                .collect::<Vec<_>>();
            entries.sort_by_key(|e| e.file_name());
            for entry in entries {
                let path = entry.path();
                let meta = fs::symlink_metadata(&path).unwrap();
                if meta.is_dir() {
                    visit(root, &path, out);
                } else {
                    let rel = path
                        .strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    out.insert(rel, fs::read(&path).unwrap());
                }
            }
        }
        let mut out = BTreeMap::new();
        visit(root, root, &mut out);
        out
    }

    #[test]
    fn delta_commit_preserves_untouched_skips_identical_and_applies_mutations() {
        let output = tx_test_dir("delta-commit");
        fs::create_dir_all(output.join("keep_ns")).unwrap();
        fs::create_dir_all(output.join("stale_ns")).unwrap();
        for i in 0..40 {
            fs::write(
                output.join("keep_ns").join(format!("Keep{i}.js")),
                format!("// keep {i}\n"),
            )
            .unwrap();
        }
        fs::write(output.join("unchanged.js"), "same-bytes\n").unwrap();
        fs::write(output.join("updated.js"), "old-bytes\n").unwrap();
        fs::write(output.join("stale_ns").join("dead.js"), "dead\n").unwrap();
        let before = snapshot_files(&output);

        let tx = OutputTransaction::begin(&output).unwrap();
        {
            let view = tx.view();
            // Identical rewrite skips staging completely.
            assert_eq!(
                view.write_str("unchanged.js", "same-bytes\n").unwrap(),
                WriteOutcome::Unchanged
            );
            assert!(!tx.stage_dir().join("unchanged.js").exists());

            // Tombstone then rewrite identical content un-tombstones without staging.
            view.remove_file("keep_ns/Keep0.js").unwrap();
            assert!(!view.is_file("keep_ns/Keep0.js"));
            assert_eq!(
                view.write_str("keep_ns/Keep0.js", "// keep 0\n").unwrap(),
                WriteOutcome::Unchanged
            );
            assert!(view.is_file("keep_ns/Keep0.js"));
            assert!(!tx.stage_dir().join("keep_ns").join("Keep0.js").exists());

            // Modify, create, and delete file + empty dir.
            assert_eq!(
                view.write_str("updated.js", "new-bytes\n").unwrap(),
                WriteOutcome::Written
            );
            assert_eq!(
                view.write_str("new_ns/Added.js", "added\n").unwrap(),
                WriteOutcome::Written
            );
            view.remove_file("stale_ns/dead.js").unwrap();
            assert!(view.remove_dir_if_empty("stale_ns").unwrap());
            assert!(!view.is_dir("stale_ns"));

            // Direct stage write is also picked up safely without touching final_dir.
            fs::write(tx.stage_dir().join("direct.txt"), "direct-stage\n").unwrap();

            // final_dir MUST be 100% immutable prior to commit().
            assert_eq!(snapshot_files(&output), before);
        }
        tx.commit().unwrap();

        assert!(!output.join("stale_ns").exists());
        assert!(!output.join(OUTPUT_TRANSACTION_OWNER).exists());
        assert!(!output.join(OUTPUT_TRANSACTION_JOURNAL).exists());
        assert!(!output.join(OUTPUT_TRANSACTION_UNDO_DIR).exists());
        assert_eq!(
            fs::read_to_string(output.join("unchanged.js")).unwrap(),
            "same-bytes\n"
        );
        assert_eq!(
            fs::read_to_string(output.join("updated.js")).unwrap(),
            "new-bytes\n"
        );
        assert_eq!(
            fs::read_to_string(output.join("new_ns/Added.js")).unwrap(),
            "added\n"
        );
        assert_eq!(
            fs::read_to_string(output.join("direct.txt")).unwrap(),
            "direct-stage\n"
        );
        for i in 0..40 {
            assert_eq!(
                fs::read_to_string(output.join("keep_ns").join(format!("Keep{i}.js"))).unwrap(),
                format!("// keep {i}\n")
            );
        }
        fs::remove_dir_all(&output).unwrap();
    }

    #[test]
    fn aborted_transaction_never_mutates_final_dir_even_after_direct_writes() {
        let output = tx_test_dir("abort-immutability");
        fs::create_dir_all(output.join("sub")).unwrap();
        fs::write(output.join("existing.txt"), "original\n").unwrap();
        fs::write(output.join("sub/nested.txt"), "nested-original\n").unwrap();
        let before = snapshot_files(&output);

        {
            let tx = OutputTransaction::begin(&output).unwrap();
            let view = tx.view();
            view.write_str("existing.txt", "mutated\n").unwrap();
            view.rename_file("sub/nested.txt", "sub/renamed.txt")
                .unwrap();
            view.remove_file("sub/renamed.txt").unwrap();
            view.remove_dir_if_empty("sub").unwrap();
            fs::write(tx.stage_dir().join("existing.txt"), "direct-corrupt\n").unwrap();
            // Drop without committing!
        }

        assert_eq!(snapshot_files(&output), before);
        fs::remove_dir_all(&output).unwrap();
    }

    #[test]
    fn delta_commit_handles_case_rename_and_file_dir_swaps() {
        let output = tx_test_dir("case-and-type-swaps");
        fs::create_dir_all(output.join("keep")).unwrap();
        for i in 0..10 {
            fs::write(output.join("keep").join(format!("k{i}.txt")), "keep").unwrap();
        }
        fs::write(output.join("CaseFile.js"), "old-case\n").unwrap();
        fs::create_dir_all(output.join("was_dir")).unwrap();
        fs::write(output.join("was_dir/child.txt"), "old-child\n").unwrap();
        fs::write(output.join("was_file"), "old-file\n").unwrap();

        let tx = OutputTransaction::begin(&output).unwrap();
        {
            let view = tx.view();
            // Case-only rename (even with identical bytes, must update casing!)
            assert_eq!(
                view.write_str("casefile.js", "old-case\n").unwrap(),
                WriteOutcome::Written
            );
            // Dir -> file replacement
            view.write_str("was_dir", "now-a-file\n").unwrap();
            // File -> dir replacement
            view.remove_file("was_file").unwrap();
            view.write_str("was_file/nested.txt", "now-a-dir\n")
                .unwrap();
        }
        tx.commit().unwrap();

        let root_names: Vec<String> = fs::read_dir(&output)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            root_names.iter().any(|n| n == "casefile.js"),
            "expected exact lowercase filename, found: {root_names:?}"
        );
        assert_eq!(
            fs::read_to_string(output.join("was_dir")).unwrap(),
            "now-a-file\n"
        );
        assert_eq!(
            fs::read_to_string(output.join("was_file/nested.txt")).unwrap(),
            "now-a-dir\n"
        );
        for i in 0..10 {
            assert_eq!(
                fs::read_to_string(output.join("keep").join(format!("k{i}.txt"))).unwrap(),
                "keep"
            );
        }
        fs::remove_dir_all(&output).unwrap();
    }

    #[test]
    fn delta_commit_mid_apply_failure_rolls_back_and_crash_recovers_idempotently() {
        let output = tx_test_dir("delta-mid-failure");
        fs::create_dir_all(output.join("keep")).unwrap();
        for i in 0..15 {
            fs::write(
                output.join("keep").join(format!("k{i}.txt")),
                format!("keep-{i}"),
            )
            .unwrap();
        }
        fs::write(output.join("CaseFile.js"), "orig-case\n").unwrap();
        fs::write(output.join("delete_me.txt"), "orig-delete\n").unwrap();
        fs::create_dir_all(output.join("empty_me")).unwrap();
        fs::write(output.join("empty_me/gone.txt"), "orig-gone\n").unwrap();
        fs::create_dir_all(output.join("was_dir")).unwrap();
        fs::write(output.join("was_dir/inside.txt"), "orig-inside\n").unwrap();
        let before = snapshot_files(&output);

        // 1. Synchronous rollback on injected rename failure mid-delta-apply (after deletes & replacements mutated backup_dir!)
        let tx = OutputTransaction::begin(&output).unwrap();
        {
            let view = tx.view();
            view.write_str("casefile.js", "new-case\n").unwrap();
            view.remove_file("delete_me.txt").unwrap();
            view.remove_file("empty_me/gone.txt").unwrap();
            assert!(view.remove_dir_if_empty("empty_me").unwrap());
            view.write_str("was_dir", "file-now\n").unwrap();
            view.write_str("brand_new/a.txt", "a\n").unwrap();
            view.write_str("brand_new/b.txt", "b\n").unwrap();
        }
        let failing_source = tx.stage_dir().join("brand_new/b.txt");
        INJECTED_RENAME_FAILURE_SOURCE.with(|slot| *slot.borrow_mut() = Some(failing_source));
        let err = tx.commit().unwrap_err();
        INJECTED_RENAME_FAILURE_SOURCE.with(|slot| *slot.borrow_mut() = None);
        assert!(
            err.contains("injected terminal transaction rename failure"),
            "{err}"
        );
        assert_eq!(snapshot_files(&output), before);
        let root_names: Vec<String> = fs::read_dir(&output)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            root_names.iter().any(|n| n == "CaseFile.js"),
            "original filename casing must be restored: {root_names:?}"
        );

        // 2. Simulated process crash midway through delta apply + partial rollback idempotency!
        let parent = output.parent().unwrap();
        let leaf = output.file_name().unwrap().to_string_lossy();
        let nonce = "mid-delta-crash";
        let stage = parent.join(format!(".{leaf}.dynwinrt-stage-{nonce}"));
        let backup = parent.join(format!(".{leaf}.dynwinrt-backup-{nonce}"));
        fs::create_dir_all(stage.join("brand_new")).unwrap();
        fs::write(stage.join("casefile.js"), "new-case\n").unwrap();
        fs::write(stage.join("brand_new/a.txt"), "a\n").unwrap();
        write_transaction_owner(&stage, nonce).unwrap();
        write_transaction_owner(&output, nonce).unwrap();
        fs::rename(&output, &backup).unwrap();

        let journal = DeltaCommitJournal {
            deleted_files: vec!["delete_me.txt".into(), "empty_me/gone.txt".into()],
            deleted_dirs: vec!["empty_me".into()],
            created_dirs: vec!["brand_new".into()],
            replaced_entries: vec![ReplacedEntry {
                backup_rel: "CaseFile.js".into(),
                stage_rel: "casefile.js".into(),
            }],
            created_files: vec!["brand_new/a.txt".into()],
        };
        write_commit_journal(&stage, &CommitJournal::DeltaIntoBackup(journal.clone())).unwrap();
        apply_delta_journal(&stage, &backup, &journal).unwrap();

        // Simulate a partial rollback (run rollback once, verify calling it again via recovery is idempotent!)
        let first_undo = stage
            .join(OUTPUT_TRANSACTION_UNDO_DIR)
            .join("delete_me.txt");
        assert!(first_undo.is_file());
        // Run recovery via OutputTransaction::begin (process restart after crash!)
        let recovered = OutputTransaction::begin(&output).unwrap();
        assert!(!stage.exists());
        assert!(!backup.exists());
        drop(recovered);
        assert_eq!(snapshot_files(&output), before);
        fs::remove_dir_all(&output).unwrap();
    }

    #[test]
    fn untouched_into_stage_commit_and_crash_recovery_preserve_user_dirs() {
        let output = tx_test_dir("untouched-mode-b");
        fs::create_dir_all(output.join(".venv/lib")).unwrap();
        fs::write(output.join(".venv/lib/pkg.py"), "venv-file\n").unwrap();
        fs::create_dir_all(output.join("dist")).unwrap();
        fs::write(output.join("dist/old.whl"), "wheel\n").unwrap();
        fs::write(output.join("manual.txt"), "keep-manual\n").unwrap();
        for i in 0..25 {
            fs::write(output.join(format!("gen_{i}.py")), format!("gen {i}\n")).unwrap();
        }
        let before = snapshot_files(&output);

        // 1. Test crash mid-untouched-move: Mode B moves user dirs, then fails on a staged move.
        let tx = OutputTransaction::begin(&output).unwrap();
        {
            let view = tx.view();
            for i in 0..25 {
                view.remove_file(format!("gen_{i}.py")).unwrap();
            }
            view.write_str("fresh.py", "fresh\n").unwrap();
        }
        let fail_target = tx.backup_dir.join("manual.txt");
        INJECTED_RENAME_FAILURE_SOURCE.with(|slot| *slot.borrow_mut() = Some(fail_target));
        let err = tx.commit().unwrap_err();
        INJECTED_RENAME_FAILURE_SOURCE.with(|slot| *slot.borrow_mut() = None);
        assert!(
            err.contains("injected terminal transaction rename failure"),
            "{err}"
        );
        assert_eq!(snapshot_files(&output), before);

        // 2. Normal Mode B commit succeeds cleanly and preserves all untouched user entries.
        let tx = OutputTransaction::begin(&output).unwrap();
        {
            let view = tx.view();
            for i in 0..25 {
                view.remove_file(format!("gen_{i}.py")).unwrap();
            }
            view.write_str("fresh.py", "fresh\n").unwrap();
        }
        tx.commit().unwrap();

        assert_eq!(
            fs::read_to_string(output.join(".venv/lib/pkg.py")).unwrap(),
            "venv-file\n"
        );
        assert_eq!(
            fs::read_to_string(output.join("dist/old.whl")).unwrap(),
            "wheel\n"
        );
        assert_eq!(
            fs::read_to_string(output.join("manual.txt")).unwrap(),
            "keep-manual\n"
        );
        assert_eq!(
            fs::read_to_string(output.join("fresh.py")).unwrap(),
            "fresh\n"
        );
        assert!(!output.join("gen_0.py").exists());
        assert!(!output.join(OUTPUT_TRANSACTION_JOURNAL).exists());
        fs::remove_dir_all(&output).unwrap();
    }

    #[test]
    fn cross_device_copy_fallback_copies_nested_entries() {
        let root = tx_test_dir("copy-fallback");
        let src = root.join("src_tree");
        let dst = root.join("dst_tree");
        fs::create_dir_all(src.join("a/b")).unwrap();
        fs::write(src.join("a/b/file.txt"), "payload").unwrap();

        copy_entry_recursive_no_follow(&src, &dst).unwrap();
        assert_eq!(
            fs::read_to_string(dst.join("a/b/file.txt")).unwrap(),
            "payload"
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn reserved_control_names_are_rejected_in_base_and_stage_including_case_and_links() {
        // 1. Base directory containing any reserved root control name (case-insensitively,
        // as file, directory, or symlink/reparse point) must fail closed on begin().
        for name in [
            OUTPUT_TRANSACTION_OWNER,
            OUTPUT_TRANSACTION_JOURNAL,
            ".DYNWINRT-COMMIT-JOURNAL.JSON",
            OUTPUT_TRANSACTION_JOURNAL_TMP,
            ".DynWinRT-Commit-Journal.TMP",
            OUTPUT_TRANSACTION_UNDO_DIR,
            ".DYNWINRT-UNDO",
        ] {
            let output = tx_test_dir("reserved-base-file");
            fs::create_dir_all(&output).unwrap();
            fs::write(output.join(name), "collision").unwrap();
            let err = OutputTransaction::begin(&output)
                .err()
                .unwrap_or_else(|| panic!("expected rejection for base file `{name}`"));
            assert!(
                err.contains("reserved transaction"),
                "unexpected error for `{name}`: {err}"
            );
            fs::remove_dir_all(&output).unwrap();

            let output_dir = tx_test_dir("reserved-base-dir");
            fs::create_dir_all(output_dir.join(name)).unwrap();
            let err = OutputTransaction::begin(&output_dir)
                .err()
                .unwrap_or_else(|| panic!("expected rejection for base dir `{name}`"));
            assert!(
                err.contains("reserved transaction"),
                "unexpected error for dir `{name}`: {err}"
            );
            fs::remove_dir_all(&output_dir).unwrap();
        }

        #[cfg(windows)]
        {
            use std::os::windows::fs::symlink_file;
            let root = tx_test_dir("reserved-base-link");
            let output = root.join("output");
            let external = root.join("external.txt");
            fs::create_dir_all(&output).unwrap();
            fs::write(&external, "untouched-external").unwrap();
            let link_path = output.join(OUTPUT_TRANSACTION_JOURNAL);
            if symlink_file(&external, &link_path).is_ok() {
                let err = OutputTransaction::begin(&output)
                    .err()
                    .expect("symlinked reserved journal name in base must fail closed");
                assert!(err.contains("reserved transaction"), "{err}");
                assert_eq!(fs::read_to_string(&external).unwrap(), "untouched-external");
            }
            // Directory junction named `.dynwinrt-undo` in base_dir must also fail closed!
            let junc_output = root.join("junc_out");
            let junc_target = root.join("junc_target");
            fs::create_dir_all(&junc_output).unwrap();
            fs::create_dir_all(&junc_target).unwrap();
            fs::write(junc_target.join("keep.txt"), "keep").unwrap();
            let junc = junc_output.join(OUTPUT_TRANSACTION_UNDO_DIR);
            let status = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .arg(&junc)
                .arg(&junc_target)
                .output()
                .unwrap();
            if status.status.success() {
                let err = OutputTransaction::begin(&junc_output)
                    .err()
                    .expect("junctioned reserved undo dir in base must fail closed");
                assert!(err.contains("reserved transaction"), "{err}");
                assert_eq!(
                    fs::read_to_string(junc_target.join("keep.txt")).unwrap(),
                    "keep"
                );
                let _ = fs::remove_dir(&junc);
            }
            remove_path_no_follow(&root).unwrap();
        }

        // 2. OutputView must refuse writes/mkdirs/removes/renames targeting reserved root names.
        let output = tx_test_dir("reserved-stage-view");
        fs::create_dir_all(&output).unwrap();
        let tx = OutputTransaction::begin(&output).unwrap();
        let view = tx.view();
        for name in [
            ".dynwinrt-transaction-owner",
            ".DYNWINRT-TRANSACTION-OWNER",
            ".dynwinrt-commit-journal.json",
            ".dynwinrt-commit-journal.tmp",
            ".dynwinrt-undo",
            ".dynwinrt-undo/nested.txt",
        ] {
            assert!(view.write_str(name, "bad").is_err(), "write `{name}`");
            assert!(view.create_dir_all(name).is_err(), "mkdir `{name}`");
            assert!(view.remove_file(name).is_err(), "remove `{name}`");
        }
        drop(view);
        drop(tx);
        fs::remove_dir_all(&output).unwrap();
    }

    #[test]
    fn truncated_temp_journal_recovers_cleanly_and_reparse_journal_is_rejected() {
        // 1. Truncated `.dynwinrt-commit-journal.tmp` alongside intact backup_dir recovers cleanly.
        let output = tx_test_dir("truncated-tmp-journal");
        let parent = output.parent().unwrap();
        let leaf = output.file_name().unwrap().to_string_lossy();
        let nonce = "truncated-tmp";
        let stage = parent.join(format!(".{leaf}.dynwinrt-stage-{nonce}"));
        let backup = parent.join(format!(".{leaf}.dynwinrt-backup-{nonce}"));

        fs::create_dir_all(&output).unwrap();
        fs::write(output.join("existing.js"), "original-bytes\n").unwrap();
        let before = snapshot_files(&output);

        fs::create_dir_all(&stage).unwrap();
        fs::write(stage.join("existing.js"), "staged-bytes\n").unwrap();
        write_transaction_owner(&stage, nonce).unwrap();
        write_transaction_owner(&output, nonce).unwrap();
        fs::rename(&output, &backup).unwrap();

        // Simulate crash mid-journal-write: partial temp journal files exist, no final journal.
        fs::write(
            stage.join(OUTPUT_TRANSACTION_JOURNAL_TMP),
            "{\"mode\":\"delta",
        )
        .unwrap();
        fs::write(backup.join(OUTPUT_TRANSACTION_JOURNAL_TMP), "{\"mode\":").unwrap();

        let recovered = OutputTransaction::begin(&output).unwrap();
        assert!(!stage.exists());
        assert!(!backup.exists());
        drop(recovered);
        assert_eq!(snapshot_files(&output), before);
        assert!(!output.join(OUTPUT_TRANSACTION_JOURNAL_TMP).exists());

        // 2. Journal containing unsafe or reserved paths fails closed during validation.
        let bad_dir = tx_test_dir("bad-journal-paths");
        fs::create_dir_all(&bad_dir).unwrap();
        fs::write(
            bad_dir.join(OUTPUT_TRANSACTION_JOURNAL),
            r#"{"mode":"untouched_into_stage","moves":["../escape.txt"]}"#,
        )
        .unwrap();
        assert!(read_commit_journal(&bad_dir.join(OUTPUT_TRANSACTION_JOURNAL)).is_err());

        fs::write(
            bad_dir.join(OUTPUT_TRANSACTION_JOURNAL),
            r#"{"mode":"untouched_into_stage","moves":[".dynwinrt-transaction-owner"]}"#,
        )
        .unwrap();
        assert!(read_commit_journal(&bad_dir.join(OUTPUT_TRANSACTION_JOURNAL)).is_err());

        fs::remove_dir_all(&output).unwrap();
        fs::remove_dir_all(&bad_dir).unwrap();
    }

    #[test]
    fn first_publish_interrupt_windows_recover_cleanly_while_foreign_marker_fails_closed() {
        // 1. Crash AFTER rename(stage_dir, final_dir) and BEFORE removing owner marker on first publish.
        let output = tx_test_dir("first-publish-after-rename");
        let parent = output.parent().unwrap();
        let leaf = output.file_name().unwrap().to_string_lossy();
        let nonce = "first-publish-crash";
        fs::create_dir_all(&output).unwrap();
        fs::write(output.join("published.js"), "complete-output\n").unwrap();
        write_transaction_owner(&output, nonce).unwrap();
        let sentinel = write_commit_sentinel(parent, &leaf, nonce).unwrap();

        let tx = OutputTransaction::begin(&output).unwrap();
        assert!(!sentinel.exists(), "commit sentinel must be cleaned up");
        assert!(
            !transaction_owner_path(&output).exists(),
            "owner marker must be stripped on recovery"
        );
        assert_eq!(
            tx.view().read_to_string("published.js").unwrap(),
            "complete-output\n"
        );
        drop(tx);
        assert_eq!(
            fs::read_to_string(output.join("published.js")).unwrap(),
            "complete-output\n"
        );
        fs::remove_dir_all(&output).unwrap();

        // 2. Crash AFTER writing commit sentinel and BEFORE rename(stage_dir, final_dir).
        let output2 = tx_test_dir("first-publish-before-rename");
        let parent2 = output2.parent().unwrap();
        let leaf2 = output2.file_name().unwrap().to_string_lossy();
        let nonce2 = "first-publish-pre-rename";
        let stage2 = parent2.join(format!(".{leaf2}.dynwinrt-stage-{nonce2}"));
        fs::create_dir_all(&stage2).unwrap();
        fs::write(stage2.join("uncommitted.js"), "not-published\n").unwrap();
        write_transaction_owner(&stage2, nonce2).unwrap();
        let sentinel2 = write_commit_sentinel(parent2, &leaf2, nonce2).unwrap();

        let tx2 = OutputTransaction::begin(&output2).unwrap();
        assert!(!stage2.exists());
        assert!(!sentinel2.exists());
        assert!(!output2.exists());
        drop(tx2);

        // 3. Foreign `.dynwinrt-transaction-owner` with NO matching sentinel MUST still fail closed!
        let output3 = tx_test_dir("foreign-owner-marker");
        fs::create_dir_all(&output3).unwrap();
        fs::write(output3.join("data.js"), "user\n").unwrap();
        write_transaction_owner(&output3, "foreign-nonce").unwrap();
        let err = OutputTransaction::begin(&output3)
            .err()
            .expect("foreign owner marker without sentinel must fail closed");
        assert!(
            err.contains("reserved transaction ownership marker"),
            "{err}"
        );
        fs::remove_dir_all(&output3).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn first_publish_preserves_commit_sentinel_on_owner_marker_sharing_violation() {
        use std::os::windows::fs::OpenOptionsExt;
        use std::sync::{Arc, Mutex};

        let output = tx_test_dir("first-publish-marker-lock");
        let parent = output.parent().unwrap().to_path_buf();
        let leaf = output.file_name().unwrap().to_string_lossy().into_owned();
        let tx = OutputTransaction::begin(&output).unwrap();
        let nonce = tx.nonce.clone();
        tx.view().write_str("published.js", "ok\n").unwrap();

        let held_lock: Arc<Mutex<Option<fs::File>>> = Arc::new(Mutex::new(None));
        let lock_capture = Arc::clone(&held_lock);
        ON_FIRST_PUBLISH_AFTER_RENAME.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |final_dir: &Path| {
                let marker = transaction_owner_path(final_dir);
                let file = fs::OpenOptions::new()
                    .read(true)
                    .share_mode(0)
                    .open(&marker)
                    .expect("lock owner marker");
                *lock_capture.lock().unwrap() = Some(file);
            }));
        });

        let err = tx
            .commit()
            .expect_err("commit must fail while owner marker is locked");
        assert!(err.contains(OUTPUT_TRANSACTION_OWNER), "{err}");

        // After commit() failed and Drop ran while lock was still held, BOTH owner
        // marker and commit sentinel must remain intact for recovery!
        let sentinel = commit_sentinel_path(&parent, &leaf, &nonce);
        assert!(
            sentinel.is_file(),
            "commit sentinel must be preserved while owner marker still exists"
        );
        assert!(transaction_owner_path(&output).is_file());

        // Release sharing lock and confirm the next transaction recovers cleanly.
        drop(held_lock.lock().unwrap().take());
        let recovered = OutputTransaction::begin(&output).unwrap();
        assert!(!sentinel.exists(), "recovery must remove commit sentinel");
        assert!(
            !transaction_owner_path(&output).exists(),
            "recovery must remove owner marker"
        );
        assert_eq!(
            recovered.view().read_to_string("published.js").unwrap(),
            "ok\n"
        );
        drop(recovered);
        fs::remove_dir_all(&output).unwrap();
    }

    #[test]
    fn mode_b_journal_write_failure_cleans_tmp_and_keeps_final_dir_reusable() {
        let output = tx_test_dir("mode-b-journal-fail");
        fs::create_dir_all(output.join(".venv")).unwrap();
        fs::write(output.join(".venv/pkg.py"), "venv\n").unwrap();
        fs::write(output.join("manual.txt"), "keep\n").unwrap();
        for i in 0..25 {
            fs::write(output.join(format!("gen_{i}.py")), format!("gen {i}\n")).unwrap();
        }
        let before = snapshot_files(&output);

        // 1. Fault inside write_commit_journal after `.tmp` creation where `.tmp` can be cleaned:
        // rollback cleans `.tmp`, restores `backup_dir -> final_dir`, and leaves `final_dir` reusable.
        let tx = OutputTransaction::begin(&output).unwrap();
        {
            let view = tx.view();
            for i in 0..25 {
                view.remove_file(format!("gen_{i}.py")).unwrap();
            }
            view.write_str("fresh.py", "fresh\n").unwrap();
        }
        ON_JOURNAL_TMP_WRITE.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(|tmp_path: &Path| {
                assert!(tmp_path.is_file(), "expected temp journal to exist");
                Err("injected journal write/sync failure".into())
            }));
        });
        let err = tx
            .commit()
            .expect_err("injected journal write failure must fail commit");
        assert!(err.contains("injected journal write/sync failure"), "{err}");

        assert!(!output.join(OUTPUT_TRANSACTION_JOURNAL_TMP).exists());
        assert!(!output.join(OUTPUT_TRANSACTION_JOURNAL).exists());
        assert_eq!(snapshot_files(&output), before);

        // 2. Windows: fault inside write_commit_journal where `.tmp` is locked (cannot be removed
        // during rollback): rollback MUST abort `backup_dir -> final_dir` restore so `final_dir`
        // is never polluted with `.tmp`, preserving owner-marked residue until the next recovery.
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use std::sync::{Arc, Mutex};

            let tx2 = OutputTransaction::begin(&output).unwrap();
            let stage2 = tx2.stage_dir.clone();
            let backup2 = tx2.backup_dir.clone();
            {
                let view = tx2.view();
                for i in 0..25 {
                    view.remove_file(format!("gen_{i}.py")).unwrap();
                }
                view.write_str("fresh.py", "fresh\n").unwrap();
            }
            let held_lock: Arc<Mutex<Option<fs::File>>> = Arc::new(Mutex::new(None));
            let lock_capture = Arc::clone(&held_lock);
            ON_JOURNAL_TMP_WRITE.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move |tmp_path: &Path| {
                    let file = fs::OpenOptions::new()
                        .read(true)
                        .share_mode(0)
                        .open(tmp_path)
                        .expect("lock temp journal");
                    *lock_capture.lock().unwrap() = Some(file);
                    Err("injected journal write/sync failure with locked tmp".into())
                }));
            });
            let err2 = tx2
                .commit()
                .expect_err("locked temp journal must abort rollback restore");
            assert!(err2.contains("Failed to clean temporary journal"), "{err2}");
            assert!(
                !output.exists(),
                "backup_dir must not be restored to final_dir while .tmp cannot be removed"
            );
            assert!(backup2.is_dir());
            assert!(stage2.is_dir());

            // Release lock on `.tmp` and verify next OutputTransaction::begin recovers cleanly!
            drop(held_lock.lock().unwrap().take());
            let recovered = OutputTransaction::begin(&output).unwrap();
            assert!(!stage2.exists());
            assert!(!backup2.exists());
            assert!(!output.join(OUTPUT_TRANSACTION_JOURNAL_TMP).exists());
            recovered.commit().unwrap();
            assert_eq!(snapshot_files(&output), before);
        }

        // Next transaction opens and commits cleanly.
        let retry = OutputTransaction::begin(&output).unwrap();
        retry.commit().unwrap();
        assert_eq!(snapshot_files(&output), before);
        fs::remove_dir_all(&output).unwrap();
    }

    #[test]
    fn journal_validator_and_retained_link_recovery_reject_windows_hazards_and_reparse_ancestors() {
        for bad in [
            "",
            "../escape.js",
            r"a\b.js",
            "C:drive.js",
            "CON.js",
            "trailing.",
            "file.js:stream",
            ".dynwinrt-transaction-owner",
            ".DYNWINRT-UNDO/x.js",
        ] {
            assert!(
                validate_journal_relative_path(bad).is_err(),
                "expected rejection for `{bad}`"
            );
        }
        assert!(validate_journal_relative_path("windows/foundation/Uri.js").is_ok());

        #[cfg(windows)]
        {
            use std::os::windows::fs::symlink_file;
            let root = tx_test_dir("reparse-ancestor-link-recovery");
            let src = root.join("src");
            let dst = root.join("dst");
            let outside = root.join("outside");
            fs::create_dir_all(src.join("sub")).unwrap();
            fs::create_dir_all(&dst).unwrap();
            fs::create_dir_all(&outside).unwrap();
            let target_file = outside.join("target.txt");
            fs::write(&target_file, "target").unwrap();
            let src_link = src.join("sub").join("link.txt");
            if symlink_file(&target_file, &src_link).is_ok() {
                let dst_sub_junction = dst.join("sub");
                let status = std::process::Command::new("cmd")
                    .args(["/c", "mklink", "/J"])
                    .arg(&dst_sub_junction)
                    .arg(&outside)
                    .output()
                    .unwrap();
                if status.status.success() {
                    let link = RetainedLink {
                        relative_path: PathBuf::from("sub").join("link.txt"),
                        display_path: "sub/link.txt".into(),
                        windows_key: "sub/link.txt".into(),
                    };
                    let mut moved = Vec::new();
                    let err = move_retained_links(&src, &dst, &[link], &mut moved)
                        .expect_err("reparse ancestor in destination must be rejected");
                    assert!(err.contains("reparse"), "{err}");
                    assert!(src_link.exists());
                    let _ = fs::remove_dir(&dst_sub_junction);
                }
            }
            remove_path_no_follow(&root).unwrap();
        }
    }

    #[test]
    fn parallel_staged_batch_matches_serial_committed_tree_and_skips_unchanged() {
        let entries: Vec<(String, String)> = (0..40)
            .map(|i| {
                let ns = match i % 4 {
                    0 => "windows/foundation",
                    1 => "windows/ui/xaml",
                    2 => "windows/ui/xaml/controls",
                    _ => "windows/storage/streams",
                };
                (
                    format!("{ns}/Type{i:02}.js"),
                    format!("// Generated by dynwinrt-codegen\nexports.Type{i:02} = {i};\n"),
                )
            })
            .collect();

        let serial_dir = tx_test_dir("batch-serial");
        let parallel_dir = tx_test_dir("batch-parallel");

        // 1. Fresh commit: workers=1 vs workers=4 must produce byte-identical trees.
        let tx_serial = OutputTransaction::begin(&serial_dir).unwrap();
        let serial_outcomes = tx_serial
            .view()
            .write_bytes_batch_impl(&entries, 1, None)
            .unwrap();
        assert!(serial_outcomes.iter().all(|o| *o == WriteOutcome::Written));
        tx_serial.commit().unwrap();

        let tx_parallel = OutputTransaction::begin(&parallel_dir).unwrap();
        let parallel_outcomes = tx_parallel
            .view()
            .write_bytes_batch_impl(&entries, 4, None)
            .unwrap();
        assert_eq!(serial_outcomes, parallel_outcomes);
        tx_parallel.commit().unwrap();

        assert_eq!(snapshot_files(&serial_dir), snapshot_files(&parallel_dir));
        assert_eq!(snapshot_files(&parallel_dir).len(), 40);

        // 2. Incremental commit: identical files return Unchanged without staging empty dirs,
        //    while modified + added files are written in parallel and committed atomically.
        let mut delta_entries = entries.clone();
        for i in (0..40).step_by(2) {
            delta_entries[i].1 = format!(
                "// Generated by dynwinrt-codegen\nexports.Type{i:02} = {};\n",
                i + 100
            );
        }
        for i in 40..60 {
            delta_entries.push((
                format!("windows/new_ns/Added{i:02}.js"),
                format!("// Generated by dynwinrt-codegen\nexports.Added{i:02} = {i};\n"),
            ));
        }

        let tx_inc = OutputTransaction::begin(&parallel_dir).unwrap();
        let outcomes = tx_inc
            .view()
            .write_bytes_batch_impl(&delta_entries, 4, None)
            .unwrap();
        for i in 0..40 {
            let expected = if i % 2 == 0 {
                WriteOutcome::Written
            } else {
                WriteOutcome::Unchanged
            };
            assert_eq!(outcomes[i], expected, "entry {i}");
        }
        for i in 40..60 {
            assert_eq!(outcomes[i], WriteOutcome::Written, "added entry {i}");
        }
        // Unchanged base-dir file must not be staged.
        assert!(
            !tx_inc
                .stage_dir()
                .join("windows/ui/xaml/Type01.js")
                .exists()
        );
        // final_dir remains strictly immutable before commit().
        assert_eq!(snapshot_files(&parallel_dir), snapshot_files(&serial_dir));
        tx_inc.commit().unwrap();

        let committed = snapshot_files(&parallel_dir);
        assert_eq!(committed.len(), 60);
        assert_eq!(
            String::from_utf8(committed["windows/foundation/Type00.js"].clone()).unwrap(),
            "// Generated by dynwinrt-codegen\nexports.Type00 = 100;\n"
        );
        assert_eq!(
            String::from_utf8(committed["windows/ui/xaml/Type01.js"].clone()).unwrap(),
            "// Generated by dynwinrt-codegen\nexports.Type01 = 1;\n"
        );
        assert_eq!(
            String::from_utf8(committed["windows/new_ns/Added59.js"].clone()).unwrap(),
            "// Generated by dynwinrt-codegen\nexports.Added59 = 59;\n"
        );

        fs::remove_dir_all(&serial_dir).unwrap();
        fs::remove_dir_all(&parallel_dir).unwrap();
    }

    #[test]
    fn parallel_staged_batch_rejects_case_collisions_duplicates_and_file_dir_conflicts() {
        let output = tx_test_dir("batch-collisions");
        fs::create_dir_all(&output).unwrap();
        fs::write(output.join("existing.js"), "keep\n").unwrap();
        let before = snapshot_files(&output);

        let tx = OutputTransaction::begin(&output).unwrap();
        let view = tx.view();

        // 1. Windows case-insensitive file alias
        let case_alias = vec![("ns/Widget.js", "a"), ("ns/widget.js", "b")];
        let err = view.write_str_batch(&case_alias).unwrap_err();
        assert!(
            err.contains("case-insensitive Windows path aliases"),
            "{err}"
        );

        // 2. Windows case-insensitive parent directory alias
        let dir_alias = vec![("Ns/A.js", "a"), ("ns/B.js", "b")];
        let err = view.write_str_batch(&dir_alias).unwrap_err();
        assert!(
            err.contains("case-insensitive Windows path aliases"),
            "{err}"
        );

        // 3. Exact duplicate path
        let dup = vec![("ns/Same.js", "a"), ("ns/Same.js", "b")];
        let err = view.write_str_batch(&dup).unwrap_err();
        assert!(err.contains("duplicate output path"), "{err}");

        // 4. File vs ancestor directory conflict
        let conflict = vec![("ns/sub", "file"), ("ns/sub/Child.js", "child")];
        let err = view.write_str_batch(&conflict).unwrap_err();
        assert!(err.contains("conflicting file and directory path"), "{err}");

        // 5. Reserved transaction control path
        let reserved = vec![(OUTPUT_TRANSACTION_OWNER, "bad")];
        let err = view.write_str_batch(&reserved).unwrap_err();
        assert!(err.contains("reserved transaction control path"), "{err}");

        // Zero staged artifacts written and final_dir untouched.
        assert!(!tx.stage_dir().join("ns").exists());
        drop(tx);
        assert_eq!(snapshot_files(&output), before);
        fs::remove_dir_all(&output).unwrap();
    }

    #[test]
    fn parallel_staged_batch_io_failure_cleans_stage_preserves_tombstones_and_rolls_back() {
        let output = tx_test_dir("batch-io-fail");
        fs::create_dir_all(output.join("existing_ns")).unwrap();
        fs::write(output.join("existing_ns/Keep.js"), "original\n").unwrap();
        let before = snapshot_files(&output);

        let batch: Vec<(String, String)> = (0..32)
            .map(|i| {
                (
                    format!("new_ns/sub_{}/File{i:02}.js", i % 4),
                    format!("// file {i}\n"),
                )
            })
            .collect();

        let tx = OutputTransaction::begin(&output).unwrap();
        let stage_dir = tx.stage_dir().to_path_buf();
        let parent = output.parent().unwrap().to_path_buf();
        let leaf = output.file_name().unwrap().to_string_lossy().into_owned();
        {
            let view = tx.view();
            // Tombstone an existing file before the failing parallel batch;
            // failing batch must NOT clear unrelated or batch tombstones.
            view.remove_file("existing_ns/Keep.js").unwrap();
            assert!(!view.is_file("existing_ns/Keep.js"));

            let mut failing_batch = batch.clone();
            failing_batch.push(("existing_ns/Keep.js".into(), "original\n".into()));

            let err = view
                .write_bytes_batch_impl(&failing_batch, 4, Some("new_ns/sub_2/file18.js"))
                .unwrap_err();
            assert!(err.contains("Injected staged write failure"), "{err}");

            // Tombstone must NOT have been cleared on failed batch!
            assert!(!view.is_file("existing_ns/Keep.js"));
            // Newly staged files and newly created empty parent dirs must be cleaned up!
            assert!(
                !stage_dir.join("new_ns").exists(),
                "failed parallel batch must clean up newly created stage files/dirs"
            );
            // No commit journal exists in stage_dir.
            assert!(!stage_dir.join(OUTPUT_TRANSACTION_JOURNAL).exists());
        }

        // Dropping the uncommitted transaction rolls back cleanly with zero leaked stage dir!
        drop(tx);
        assert!(
            !stage_dir.exists(),
            "aborted stage_dir must be removed on drop"
        );
        assert!(
            ensure_no_orphaned_transaction_artifacts(&parent, &leaf).is_ok(),
            "no orphaned transaction artifacts may remain after failed parallel batch rollback"
        );
        assert_eq!(snapshot_files(&output), before);
        fs::remove_dir_all(&output).unwrap();
    }

    #[test]
    fn parallel_staged_batch_failure_restores_preexisting_staged_files() {
        let output = tx_test_dir("batch-restore-preexisting");
        fs::create_dir_all(&output).unwrap();

        let tx = OutputTransaction::begin(&output).unwrap();
        let stage_dir = tx.stage_dir().to_path_buf();
        {
            let view = tx.view();
            // Pre-stage a file before the failing parallel batch runs.
            view.write_str("ns/PreStaged.js", "prior staged content\n")
                .unwrap();

            // Build a parallel batch (>= 16 files) that overwrites `ns/PreStaged.js`
            // and also adds new files, with a sibling write failing mid-batch.
            let mut batch: Vec<(String, String)> = (0..24)
                .map(|i| {
                    (
                        format!("new_ns/sub_{}/File{i:02}.js", i % 3),
                        format!("// new file {i}\n"),
                    )
                })
                .collect();
            batch.insert(
                0,
                (
                    "ns/PreStaged.js".to_string(),
                    "corrupted replacement from failing batch\n".to_string(),
                ),
            );

            let err = view
                .write_bytes_batch_impl(&batch, 4, Some("new_ns/sub_1/file13.js"))
                .unwrap_err();
            assert!(err.contains("Injected staged write failure"), "{err}");

            // Pre-existing staged file must be restored to its exact prior bytes.
            assert_eq!(
                fs::read_to_string(stage_dir.join("ns/PreStaged.js")).unwrap(),
                "prior staged content\n"
            );
            // Newly staged files and parent dirs created by the failing batch must be gone.
            assert!(
                !stage_dir.join("new_ns").exists(),
                "newly created staged directory must be cleaned up on batch failure"
            );
        }

        // Committing the transaction must publish only the intact pre-staged file.
        tx.commit().unwrap();
        let committed = snapshot_files(&output);
        assert_eq!(committed.len(), 1);
        assert_eq!(
            String::from_utf8(committed["ns/PreStaged.js"].clone()).unwrap(),
            "prior staged content\n"
        );
        fs::remove_dir_all(&output).unwrap();
    }

    #[test]
    fn parallel_staged_batch_rejects_untombstoned_base_file_parent_and_base_dir_target() {
        let output = tx_test_dir("batch-base-conflicts");
        fs::create_dir_all(output.join("existing_dir")).unwrap();
        fs::write(output.join("existing_dir/Item.js"), "item\n").unwrap();
        fs::write(output.join("blocked_parent"), "not a directory\n").unwrap();
        let before = snapshot_files(&output);

        let tx = OutputTransaction::begin(&output).unwrap();
        let stage_dir = tx.stage_dir().to_path_buf();
        {
            let view = tx.view();

            // 1. Ancestor collides with an untombstoned regular file in base_dir.
            let parent_conflict = vec![("ok/A.js", "a"), ("blocked_parent/Child.js", "child")];
            let err = view.write_str_batch(&parent_conflict).unwrap_err();
            assert!(err.contains("is not a directory"), "{err}");
            assert!(!stage_dir.join("ok").exists());

            // 2. Target file collides with an untombstoned directory in base_dir.
            let dir_conflict = vec![("ok/A.js", "a"), ("existing_dir", "file")];
            let err = view.write_str_batch(&dir_conflict).unwrap_err();
            assert!(err.contains("existing directory"), "{err}");
            assert!(!stage_dir.join("ok").exists());

            // 3. Target file collides with a previously staged directory.
            view.create_dir_all("staged_dir").unwrap();
            let staged_dir_conflict = vec![("ok/A.js", "a"), ("staged_dir", "file")];
            let err = view.write_str_batch(&staged_dir_conflict).unwrap_err();
            assert!(err.contains("staged directory"), "{err}");
            assert!(!stage_dir.join("ok").exists());

            // 4. Once `blocked_parent` is tombstoned, writing under it succeeds cleanly.
            view.remove_file("blocked_parent").unwrap();
            let outcomes = view.write_str_batch(&parent_conflict).unwrap();
            assert_eq!(outcomes, vec![WriteOutcome::Written, WriteOutcome::Written]);
        }

        // Abort so final_dir stays untouched and verify rollback.
        drop(tx);
        assert_eq!(snapshot_files(&output), before);
        fs::remove_dir_all(&output).unwrap();
    }
}
