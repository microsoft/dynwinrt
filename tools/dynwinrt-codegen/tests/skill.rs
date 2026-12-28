// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

mod support;

use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use support::{TempDir, repo_root};

fn skill(args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"));
    cmd.arg("skill").args(args);
    cmd
}

fn receipt(out: Output, command: &str) -> Value {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout.iter().filter(|&&b| b == b'\n').count(), 1);
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["schemaVersion"], 1);
    assert_eq!(json["command"], command);
    json
}

fn entries(path: &Path) -> BTreeSet<String> {
    fs::read_dir(path)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect()
}

#[test]
fn source_links_budgets_and_catalog() {
    let docs = repo_root().join("docs/agent-context");
    let dir = docs.join("skills/dynwinrt");
    let text = fs::read_to_string(dir.join("SKILL.md")).unwrap();
    let (header, body) = text
        .strip_prefix("---\n")
        .unwrap()
        .split_once("\n---\n")
        .unwrap();
    let description = header
        .strip_prefix("name: dynwinrt\ndescription: ")
        .unwrap();
    assert!(!description.trim().is_empty() && !description.contains('\n'));
    assert!(description.chars().count() <= 400);
    assert!(body.lines().count() <= 320);
    assert!(
        fs::read_to_string(docs.join("llms.txt"))
            .unwrap()
            .chars()
            .count()
            <= 3200
    );
    let refs = dir.join("references");
    let linked = Regex::new(r"\]\((?:\./)?references/([^)]+)\)")
        .unwrap()
        .captures_iter(body)
        .map(|c| c[1].to_owned())
        .collect::<BTreeSet<_>>();
    assert_eq!(linked, entries(&refs));
    assert_eq!(linked.len(), 5);
    for name in linked {
        assert!(
            fs::read_to_string(refs.join(&name))
                .unwrap()
                .chars()
                .count()
                <= 10000,
            "{name}"
        );
    }
    let errors = fs::read_to_string(refs.join("errors.md")).unwrap();
    let catalog = include_str!("../../../crates/dynwinrt/src/error_catalog.rs");
    for code in Regex::new(r#""((?:ERR_|DYNWINRT_SCOPE_)[A-Z0-9_]+)""#)
        .unwrap()
        .captures_iter(catalog.split("#[cfg(test)]").next().unwrap())
    {
        assert!(
            errors.contains(&format!("`{}`", &code[1])),
            "missing {}",
            &code[1]
        );
    }
}

#[test]
fn printed_manifest_matches_sources_and_python_package() {
    let docs = repo_root().join("docs/agent-context");
    let python = repo_root().join("bindings/py/python/dynwinrt/_agent_context");
    let json = receipt(skill(&["print", "--json"]).output().unwrap(), "skill.print");
    assert_eq!(json["skillName"], "dynwinrt");
    assert_eq!(json["selectedFile"], "SKILL.md");
    let default = skill(&["print"]).output().unwrap();
    assert!(default.status.success());
    assert_eq!(default.stdout, json["content"].as_str().unwrap().as_bytes());
    let files = json["files"].as_array().unwrap();
    assert_eq!(files.len(), 7);
    let mut seen = BTreeSet::new();
    for item in files {
        let name = item["path"].as_str().unwrap();
        assert!(seen.insert(name));
        let relative = if name == "llms.txt" {
            name.to_owned()
        } else {
            format!("skills/dynwinrt/{name}")
        };
        let bytes = fs::read(docs.join(&relative)).unwrap();
        assert_eq!(fs::read(python.join(&relative)).unwrap(), bytes, "{name}");
        assert_eq!(item["bytes"], bytes.len());
        assert_eq!(item["sha256"], format!("{:x}", Sha256::digest(&bytes)));
        let printed = skill(&["print", "--file", name]).output().unwrap();
        assert!(printed.status.success());
        assert_eq!(printed.stdout, bytes);
    }
    let selected = receipt(
        skill(&["print", "--json", "--file", "references/errors.md"])
            .output()
            .unwrap(),
        "skill.print",
    );
    assert_eq!(selected["selectedFile"], "references/errors.md");
    assert_eq!(
        selected["content"],
        fs::read_to_string(docs.join("skills/dynwinrt/references/errors.md")).unwrap()
    );
    for invalid in [
        "missing",
        "../llms.txt",
        "references/../SKILL.md",
        r"references\winrt.md",
        "/SKILL.md",
    ] {
        let output = skill(&["print", "--file", invalid, "--json"])
            .output()
            .unwrap();
        assert!(
            !output.status.success() && output.stdout.is_empty(),
            "{invalid}"
        );
    }
}

fn install(root: &Path, args: &[&str]) -> Output {
    skill(&["install", "--json", "--target-dir"])
        .arg(root)
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn agent_paths_and_idempotence() {
    for (agent, root) in [
        ("agents", ".agents"),
        ("codex", ".agents"),
        ("copilot", ".github"),
        ("claude", ".claude"),
    ] {
        let temp = TempDir::new("skill");
        let args = ["--agent", agent];
        let first = receipt(install(temp.path(), &args), "skill.install");
        assert_eq!(first["status"], "ok");
        assert_eq!(first["dryRun"], false);
        let target = temp.path().join(root).join("skills").join("dynwinrt");
        assert_eq!(first["targets"], serde_json::json!([target]));
        assert_eq!(first["writtenFiles"].as_array().unwrap().len(), 6);
        assert!(!target.join("llms.txt").exists());
        let second = receipt(install(temp.path(), &args), "skill.install");
        assert_eq!(second["writtenFiles"], serde_json::json!([]));
        assert_eq!(second["unchangedFiles"], first["writtenFiles"]);
    }
}

#[test]
fn all_preflights_before_writing_and_preserves_unrelated_files() {
    let temp = TempDir::new("skill");
    let root = temp.path().join("new");
    let args = ["--agent", "all", "--include-llms"];
    let preview = ["--agent", "all", "--include-llms", "--dry-run"];
    let plan = receipt(install(&root, &preview), "skill.install");
    assert_eq!(plan["dryRun"], true);
    assert_eq!(plan["targets"].as_array().unwrap().len(), 3);
    assert_eq!(plan["writtenFiles"].as_array().unwrap().len(), 21);
    assert!(!root.exists());
    let last = root.join(".claude/skills/dynwinrt");
    fs::create_dir_all(&last).unwrap();
    let conflict = last.join("llms.txt");
    fs::write(&conflict, "custom").unwrap();
    fs::write(last.join("notes"), "keep").unwrap();
    for options in [preview.as_slice(), args.as_slice()] {
        let out = install(&root, options);
        assert!(!out.status.success() && out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains("--force"));
        assert_eq!(fs::read(&conflict).unwrap(), b"custom");
        assert_eq!(entries(&root), BTreeSet::from([".claude".into()]));
        assert!(!last.join("SKILL.md").exists());
    }
    let result = receipt(
        install(&root, &["--agent", "all", "--include-llms", "--force"]),
        "skill.install",
    );
    assert_eq!(result["writtenFiles"], plan["writtenFiles"]);
    assert_eq!(fs::read(last.join("notes")).unwrap(), b"keep");
    let rerun = receipt(install(&root, &args), "skill.install");
    assert_eq!(rerun["unchangedFiles"], result["writtenFiles"]);
    let links = Regex::new(r"\]\(([^)]+)\)").unwrap();
    for target in result["targets"].as_array().unwrap() {
        let dir = Path::new(target.as_str().unwrap());
        let index = fs::read_to_string(dir.join("llms.txt")).unwrap();
        let mut local = BTreeSet::new();
        for link in links.captures_iter(&index) {
            let href = &link[1];
            if !href.starts_with("https://") {
                assert!(dir.join(href).is_file(), "broken installed link: {href}");
                local.insert(href.to_owned());
            }
        }
        assert_eq!(local.len(), 6);
        assert!(local.contains("SKILL.md"));
        for file in entries(&dir.join("references")) {
            assert!(local.contains(&format!("references/{file}")));
            assert_eq!(
                fs::read(dir.join("references").join(&file)).unwrap(),
                fs::read(
                    repo_root()
                        .join("docs/agent-context/skills/dynwinrt/references")
                        .join(file)
                )
                .unwrap()
            );
        }
    }
}

#[cfg(windows)]
#[test]
fn force_preflights_readonly_files_before_replacing_anything() {
    let temp = TempDir::new("skill-readonly");
    let root = temp.path();
    receipt(install(root, &[]), "skill.install");
    let dir = root.join(".agents/skills/dynwinrt");
    let skill = dir.join("SKILL.md");
    let reference = dir.join("references/winrt.md");
    let original = fs::metadata(&reference).unwrap().permissions();
    let mut readonly = original.clone();
    readonly.set_readonly(true);

    fs::set_permissions(&reference, readonly.clone()).unwrap();
    let identical = install(root, &["--force"]);
    let preserved = fs::metadata(&reference).unwrap().permissions().readonly();
    fs::set_permissions(&reference, original.clone()).unwrap();
    assert!(preserved);
    assert_eq!(
        receipt(identical, "skill.install")["writtenFiles"],
        serde_json::json!([])
    );

    fs::write(&skill, "local skill").unwrap();
    fs::write(&reference, "local reference").unwrap();
    for args in [&["--force", "--dry-run"][..], &["--force"]] {
        fs::set_permissions(&reference, readonly.clone()).unwrap();
        let out = install(root, args);
        let preserved = fs::metadata(&reference).unwrap().permissions().readonly();
        fs::set_permissions(&reference, original.clone()).unwrap();
        assert!(!out.status.success() && out.stdout.is_empty(), "{out:?}");
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(
            error.contains("winrt.md") && error.contains("read-only"),
            "{error}"
        );
        assert!(preserved);
        assert_eq!(fs::read(&skill).unwrap(), b"local skill");
        assert_eq!(fs::read(&reference).unwrap(), b"local reference");
    }
}

fn link_directory(link: &Path, target: &Path) -> bool {
    #[cfg(windows)]
    let created = Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .is_ok_and(|output| output.status.success());
    #[cfg(unix)]
    let created = std::os::unix::fs::symlink(target, link).is_ok();
    if !created {
        eprintln!("Skipping link check: could not create {}", link.display());
    }
    created
}

#[test]
fn linked_workspace_parent_is_allowed_but_managed_links_are_not() {
    let temp = TempDir::new("skill");
    let workspace = TempDir::new("workspace");
    let outside = TempDir::new("outside");
    let link = temp.path().join("linked");
    if !link_directory(&link, workspace.path()) {
        return;
    }
    let root = link.join("project");
    receipt(install(&root, &[]), "skill.install");
    assert!(
        workspace
            .path()
            .join("project/.agents/skills/dynwinrt/SKILL.md")
            .is_file()
    );

    let blocked = link.join("blocked");
    fs::create_dir_all(blocked.join(".agents")).unwrap();
    if !link_directory(&blocked.join(".agents").join("skills"), outside.path()) {
        return;
    }
    for args in [vec!["--force"], vec!["--dry-run"]] {
        let out = install(&blocked, &args);
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("link or reparse point"));
        assert!(entries(outside.path()).is_empty());
    }
}

#[test]
fn target_directory_cannot_be_a_file() {
    let temp = TempDir::new("skill");
    let file = temp.path().join("project");
    fs::write(&file, "keep").unwrap();
    let out = install(&file, &["--dry-run", "--force"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("not a directory"));
    assert_eq!(fs::read(file).unwrap(), b"keep");
}
