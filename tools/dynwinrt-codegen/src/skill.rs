// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::output_tx::{fs_path, is_link_or_reparse_point};
use clap::{Subcommand, ValueEnum};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

macro_rules! skill_file {
    ($path:literal) => {
        (
            $path,
            include_str!(concat!(
                "../../../docs/agent-context/skills/dynwinrt/",
                $path
            )),
        )
    };
}

const LLMS: &str = include_str!("../../../docs/agent-context/llms.txt");
const FILES: &[(&str, &str)] = &[
    skill_file!("SKILL.md"),
    skill_file!("references/com.md"),
    skill_file!("references/desktop-agent.md"),
    skill_file!("references/errors.md"),
    skill_file!("references/win32.md"),
    skill_file!("references/winrt.md"),
    ("llms.txt", LLMS),
];

#[derive(Clone, Copy, ValueEnum)]
pub enum Agent {
    Agents,
    Copilot,
    Claude,
    Codex,
    All,
}

impl Agent {
    fn roots(self) -> &'static [&'static str] {
        match self {
            Self::Agents | Self::Codex => &[".agents"],
            Self::Copilot => &[".github"],
            Self::Claude => &[".claude"],
            Self::All => &[".agents", ".github", ".claude"],
        }
    }
}

#[derive(Subcommand)]
pub enum Skill {
    /// Print SKILL.md, llms.txt or a bundled references/<name>.md.
    Print {
        #[arg(long, default_value = "SKILL.md")]
        file: String,
        /// Include the selected content and the full SHA-256 manifest.
        #[arg(long)]
        json: bool,
    },
    /// Install the skill under the selected agent's project directory.
    Install {
        #[arg(long, value_enum, default_value = "agents")]
        agent: Agent,
        #[arg(long, default_value = ".")]
        target_dir: PathBuf,
        /// Also put llms.txt beside each installed SKILL.md.
        #[arg(long)]
        include_llms: bool,
        /// Replace differing files, never links or directories.
        #[arg(long)]
        force: bool,
        /// Validate and report the plan without writing.
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
}

impl Skill {
    pub fn run(self) -> Result<(), String> {
        match self {
            Self::Print { file, json } => {
                let (_, content) = FILES
                    .iter()
                    .find(|(path, _)| *path == file)
                    .ok_or_else(|| format!("unknown bundled skill file: {file}"))?;
                if json {
                    let files = FILES
                        .iter()
                        .map(|(path, text)| {
                            json!({
                                "path": path, "bytes": text.len(),
                                "sha256": format!("{:x}", Sha256::digest(text.as_bytes())),
                            })
                        })
                        .collect::<Vec<_>>();
                    println!(
                        "{}",
                        json!({
                            "schemaVersion": 1, "command": "skill.print", "skillName": "dynwinrt",
                            "files": files, "selectedFile": file, "content": content,
                        })
                    );
                } else {
                    print!("{content}");
                }
            }
            Self::Install {
                agent,
                target_dir,
                include_llms,
                force,
                dry_run,
                json,
            } => {
                let targets = agent
                    .roots()
                    .iter()
                    .map(|root| target_dir.join(root).join("skills").join("dynwinrt"))
                    .collect::<Vec<_>>();
                let mut writes = Vec::new();
                let mut unchanged = Vec::new();
                let index = include_llms.then(|| LLMS.replace("](skills/dynwinrt/", "]("));
                for target in &targets {
                    for &(name, content) in FILES {
                        let content = match (name, index.as_deref()) {
                            ("llms.txt", None) => continue,
                            ("llms.txt", Some(text)) => text,
                            _ => content,
                        };
                        let path = name
                            .split('/')
                            .fold(target.clone(), |dir, part| dir.join(part));
                        match plan(&target_dir, &path, content, force)
                            .map_err(|e| format!("{}: {e}", path.display()))?
                        {
                            Change::Unchanged => unchanged.push(path),
                            change => writes.push((path, content, change)),
                        }
                    }
                }
                let mut written = Vec::new();
                for (path, content, change) in writes {
                    if !dry_run {
                        write_file(&target_dir, &path, content, change)
                            .map_err(|e| format!("{}: {e}", path.display()))?;
                    }
                    written.push(path);
                }
                if json {
                    println!(
                        "{}",
                        json!({
                            "schemaVersion": 1, "command": "skill.install", "status": "ok",
                            "dryRun": dry_run, "targets": targets, "writtenFiles": written,
                            "unchangedFiles": unchanged,
                        })
                    );
                } else {
                    let action = if dry_run { "would write" } else { "wrote" };
                    for path in written {
                        eprintln!("{action} {}", path.display());
                    }
                    for path in unchanged {
                        eprintln!("unchanged {}", path.display());
                    }
                }
            }
        }
        Ok(())
    }
}

enum Change {
    Unchanged,
    Create,
    Replace,
}

fn plan(root: &Path, path: &Path, content: &str, force: bool) -> io::Result<Change> {
    let Some(meta) = validate(root, path)? else {
        return Ok(Change::Create);
    };
    if fs::read(fs_path(path))? == content.as_bytes() {
        return Ok(Change::Unchanged);
    }
    if force {
        if meta.permissions().readonly() {
            return Err(io::Error::other("cannot replace a read-only file"));
        }
        return Ok(Change::Replace);
    }
    Err(io::Error::other("file differs; use --force to replace it"))
}

// The caller selects the workspace, which may itself be reached through a junction.
// Only the managed entries below it must be free of links and reparse points.
fn validate(root: &Path, path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::metadata(fs_path(root)) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            return Err(io::Error::other(format!(
                "not a directory: {}",
                root.display()
            )));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    }
    let mut entry = root.to_path_buf();
    for component in path.strip_prefix(root).map_err(io::Error::other)? {
        entry.push(component);
        let metadata = match fs::symlink_metadata(fs_path(&entry)) {
            Ok(metadata) => metadata,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        if is_link_or_reparse_point(&metadata) {
            return Err(io::Error::other(format!(
                "link or reparse point: {}",
                entry.display()
            )));
        }
        if entry == path && metadata.is_file() {
            return Ok(Some(metadata));
        }
        if entry == path || !metadata.is_dir() {
            return Err(io::Error::other(format!(
                "unexpected file type: {}",
                entry.display()
            )));
        }
    }
    Ok(None)
}

fn write_file(root: &Path, path: &Path, content: &str, change: Change) -> io::Result<()> {
    let parent = path.parent().unwrap();
    fs::create_dir_all(fs_path(parent))?;
    validate(root, path)?;
    let destination = fs_path(path);
    if !matches!(change, Change::Replace) {
        return fs::File::create_new(destination)?.write_all(content.as_bytes());
    }
    // Replace the directory entry rather than truncating a possible hard link.
    let temp = fs_path(&parent.join(format!(".dynwinrt-{}.tmp", std::process::id())));
    let mut file = fs::File::create_new(&temp)?;
    let result = file.write_all(content.as_bytes());
    drop(file);
    result
        .and_then(|()| fs::rename(&temp, destination))
        .inspect_err(|_| {
            let _ = fs::remove_file(temp);
        })
}
