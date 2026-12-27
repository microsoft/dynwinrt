// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! End-to-end CLI tests for multi-namespace `--namespace`, `--spec <json>`,
//! fail-closed batch atomicity, mid-delta commit rollback, and bit-for-bit
//! SHA-256 equivalence between sequential incremental and single-invocation
//! batch generation (both JS/TS and Python).

use crate::common;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use sha2::{Digest, Sha256};

fn codegen_bin() -> &'static str {
    env!("CARGO_BIN_EXE_dynwinrt-codegen")
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "dynwinrt-batch-cli-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sha256_tree(root: &Path) -> BTreeMap<String, String> {
    fn visit(root: &Path, current: &Path, out: &mut BTreeMap<String, String>) {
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
                let bytes = fs::read(&path).unwrap();
                let hash = format!("{:x}", Sha256::digest(&bytes));
                out.insert(rel, hash);
            }
        }
    }
    let mut out = BTreeMap::new();
    visit(root, root, &mut out);
    out
}

fn run_codegen(args: &[&str], output: &Path) -> Output {
    Command::new(codegen_bin())
        .arg("generate")
        .args(args)
        .arg("--output")
        .arg(output)
        .env_remove("DYNWINRT_CODEGEN_TEST_FAIL_OUTPUT_COMMIT")
        .env_remove("DYNWINRT_CODEGEN_TEST_FAIL_BACKUP_CLEANUP")
        .output()
        .expect("spawn dynwinrt-codegen")
}

fn assert_ok(out: &Output) {
    assert!(
        out.status.success(),
        "expected success, got {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn mixed_targets_generate_both_languages_and_fail_atomically() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        return;
    };
    let scratch = TempDir::new("targets");
    for lang in ["js", "py"] {
        let output = scratch.path().join(format!("out_{lang}"));
        assert_ok(&run_codegen(
            &[
                "--winmd",
                winmd.to_str().unwrap(),
                "--lang",
                lang,
                "--target",
                "Windows.Foundation:Uri,PropertyValue",
                "--target",
                "Windows.Storage.Streams:Buffer",
                "--target",
                "Windows.Data.Json",
            ],
            &output,
        ));
        let files = if lang == "py" {
            [
                "src/out_py/windows/foundation/uri.py",
                "src/out_py/windows/foundation/property_value.py",
                "src/out_py/windows/storage/streams/buffer.py",
                "src/out_py/windows/data/json/json_object.py",
            ]
        } else {
            [
                "windows/foundation/Uri.js",
                "windows/foundation/PropertyValue.js",
                "windows/storage/streams/Buffer.js",
                "windows/data/json/JsonObject.js",
            ]
        };
        for file in files {
            assert!(output.join(file).is_file(), "{file}");
        }
        let before = sha256_tree(&output);
        let failed = run_codegen(
            &[
                "--winmd",
                winmd.to_str().unwrap(),
                "--lang",
                lang,
                "--target",
                "Windows.Data.Json",
                "--target",
                "Windows.Foundation:MissingExample",
            ],
            &output,
        );
        assert!(!failed.status.success());
        assert_eq!(sha256_tree(&output), before);
    }
    for args in [
        vec!["--target", "Windows.Foundation:Uri,"],
        vec!["--target", ":Uri"],
        vec!["--target", "A", "--namespace", "B"],
        vec!["--target", "A", "--class-name", "B.C"],
        vec!["--target", "A", "--spec", "missing.json"],
    ] {
        let out = run_codegen(&args, &scratch.path().join("invalid"));
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("--target"));
    }
}

#[test]
fn new_selectors_do_not_emit_reference_only_roots() {
    let scratch = TempDir::new("reference-roots");
    let path = scratch.path().join("probe.winmd");
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/nullable_collection_inputs.winmd"),
        &path,
    )
    .unwrap();
    let spec = scratch.path().join("spec.json");
    fs::write(
        &spec,
        r#"{"version":1,"refs":["probe.winmd"],"classes":["Tests.IProbe"]}"#,
    )
    .unwrap();
    let out = scratch.path().join("output");
    for args in [
        vec!["--spec", spec.to_str().unwrap()],
        vec!["--target", "Tests:IProbe", "--ref", path.to_str().unwrap()],
        vec!["--target", "Tests", "--ref", path.to_str().unwrap()],
    ] {
        let result = run_codegen(&args, &out);
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success() && !out.exists(), "{args:?}");
        assert!(
            error.contains("Tests") && error.contains("resolution-only"),
            "{error}"
        );
    }

    // A same-namespace sibling is an emit input unless explicitly marked as a ref.
    use windows_metadata::{TypeAttributes, writer};
    let mut file = writer::File::new("Emit");
    let base = file.TypeRef("System", "Object");
    file.TypeDef(
        "Tests",
        "Widget",
        writer::TypeDefOrRef::TypeRef(base),
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
    );
    let emit = scratch.path().join("emit.winmd");
    fs::write(&emit, file.into_stream()).unwrap();
    let emit = emit.to_str().unwrap();
    assert_ok(&run_codegen(
        &["--target", "Tests:IProbe", "--winmd", emit, "--dry-run"],
        &out,
    ));
    assert_ok(&run_codegen(
        &[
            "--target",
            "Tests",
            "--winmd",
            emit,
            "--ref",
            path.to_str().unwrap(),
        ],
        &out,
    ));
    assert!(out.join("tests/Widget.js").is_file());
    assert!(!out.join("tests/IProbe.js").exists());
}

#[test]
fn spec_resolves_relative_inputs_and_honors_explicit_cli_defaults() {
    let Some(windows) = common::resolve_windows_winmd() else {
        return;
    };
    let scratch = TempDir::new("spec-paths");
    let dir = scratch.path().join("spec");
    fs::create_dir_all(dir.join("refs")).unwrap();
    fs::copy(&windows, dir.join("refs/Windows.winmd")).unwrap();
    fs::write(dir.join("refs/unrelated.winmd"), b"not a metadata input").unwrap();
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/nullable_collection_inputs.winmd"),
        dir.join("probe.winmd"),
    )
    .unwrap();
    let spec = dir.join("targets.json");
    fs::write(
        &spec,
        serde_json::json!({
            "version":1, "winmds":["probe.winmd"], "refs":["refs/Windows.winmd"],
            "classes":["Tests.IProbe"], "lang":"py", "output":"default_pkg"
        })
        .to_string(),
    )
    .unwrap();
    let invoke = |args: &[&str]| {
        Command::new(codegen_bin())
            .current_dir(scratch.path())
            .arg("generate")
            .arg("--spec")
            .arg(&spec)
            .args(args)
            .output()
            .unwrap()
    };
    assert_ok(&invoke(&[]));
    assert!(
        scratch
            .path()
            .join("default_pkg/src/default_pkg/tests/i_probe.py")
            .is_file()
    );
    assert_ok(&invoke(&[
        "--lang",
        "js",
        "--output",
        "explicit",
        "--module-format",
        "esm",
    ]));
    assert!(scratch.path().join("explicit/tests/IProbe.js").is_file());
    fs::write(
        &spec,
        serde_json::json!({
            "version": 1, "winmds": ["probe.winmd"], "refs": ["refs/Windows.winmd"],
            "classes": ["Tests.IProbe"], "module_format": "esm",
            "runtime_classes": "on-demand", "import_name": "@example/native"
        })
        .to_string(),
    )
    .unwrap();
    assert_ok(&invoke(&["--output", "esm"]));
    let esm = fs::read_to_string(scratch.path().join("esm/tests/IProbe.js")).unwrap();
    assert!(esm.contains("from '@example/native'"));
    assert_ok(&invoke(&[
        "--output",
        "cjs",
        "--module-format",
        "cjs",
        "--runtime-classes",
        "eager",
        "--import-name",
        "@microsoft/dynwinrt",
    ]));
    let cjs = fs::read_to_string(scratch.path().join("cjs/tests/IProbe.js")).unwrap();
    assert!(cjs.contains("require('@microsoft/dynwinrt')"));
    let refs = scratch.path().join("refs.txt");
    let reference = dir.join("refs/Windows.winmd");
    fs::write(&refs, reference.to_str().unwrap()).unwrap();
    assert_ok(&invoke(&[
        "--ref",
        reference.to_str().unwrap(),
        "--ref",
        &format!(";{};;", reference.display()),
        "--ref-list",
        refs.to_str().unwrap(),
        "--winmd",
        dir.join("probe.winmd").to_str().unwrap(),
        "--winmd",
        ";spec/probe.winmd;;",
        "--dry-run",
    ]));
    fs::remove_file(dir.join("refs/Windows.winmd")).unwrap();
    let failed = invoke(&["--dry-run"]);
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("Windows.winmd"));

    // A selector-only v1 manifest still sees siblings of an existing CLI reference.
    fs::remove_file(dir.join("refs/unrelated.winmd")).unwrap();
    fs::rename(dir.join("probe.winmd"), dir.join("refs/probe.winmd")).unwrap();
    fs::copy(windows, &reference).unwrap();
    fs::write(&spec, r#"{"version":1,"classes":["Tests.IProbe"]}"#).unwrap();
    assert_ok(&invoke(&[
        "--ref",
        reference.to_str().unwrap(),
        "--dry-run",
    ]));
}

#[test]
fn spec_rejects_invalid_packaging_defaults_before_writing() {
    let scratch = TempDir::new("spec-packaging");
    let spec = scratch.path().join("targets.json");
    let output = scratch.path().join("out");
    for (field, value, expected) in [
        (
            "no_pyi",
            serde_json::json!(true),
            "--pyi and --no-pyi require --lang py",
        ),
        (
            "emit_wheel",
            serde_json::json!(true),
            "--emit-wheel requires --lang py",
        ),
        (
            "winappsdk_version",
            serde_json::json!("2.5"),
            "must be supplied together",
        ),
        (
            "winappsdk_bootstrap_paths",
            serde_json::json!(["sdk"]),
            "must be supplied together",
        ),
        (
            "winappsdk_bootstrap_paths",
            serde_json::json!([" "]),
            "Invalid --spec winappsdk_bootstrap_paths",
        ),
        (
            "winappsdk_bootstrap_paths",
            serde_json::json!(["a;b"]),
            "Invalid --spec winappsdk_bootstrap_paths",
        ),
        (
            "native_dll_paths",
            serde_json::json!([""]),
            "Invalid --spec native_dll_paths",
        ),
        (
            "native_dll_paths",
            serde_json::json!(["a;b"]),
            "Invalid --spec native_dll_paths",
        ),
    ] {
        let mut defaults =
            serde_json::json!({"version":1, "classes":["Tests.IProbe"], "lang":"js"});
        defaults[field] = value;
        fs::write(&spec, defaults.to_string()).unwrap();
        let result = run_codegen(&["--spec", spec.to_str().unwrap()], &output);
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success() && !output.exists(), "{defaults}");
        assert!(error.contains(expected), "{defaults}: {error}");
    }
}

#[test]
fn capabilities_advertises_batch_selectors() {
    let out = Command::new(codegen_bin())
        .arg("capabilities")
        .output()
        .expect("spawn capabilities");
    assert_ok(&out);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout
            .lines()
            .any(|line| line == "selector.multi-namespace"),
        "missing selector.multi-namespace in capabilities:\n{stdout}"
    );
    assert!(
        stdout.lines().any(|line| line == "input.spec"),
        "missing input.spec in capabilities:\n{stdout}"
    );
}

#[test]
fn multi_namespace_js_matches_sequential_incremental_sha256() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        eprintln!("Skipping: Windows.winmd not found");
        return;
    };
    let winmd = winmd.to_string_lossy().into_owned();
    let scratch = TempDir::new("js-equiv");

    let namespaces = [
        "Windows.Foundation",
        "Windows.Globalization",
        "Windows.Data.Xml.Dom",
        "Windows.Security.Cryptography",
    ];

    // 1. Sequential incremental invocations into the same output directory.
    let seq_dir = scratch.path().join("seq");
    for ns in &namespaces {
        let out = run_codegen(
            &["--winmd", &winmd, "--lang", "js", "--namespace", ns],
            &seq_dir,
        );
        assert_ok(&out);
    }

    // 2. Single invocation with repeated --namespace flags (including a duplicate to verify dedup).
    let repeat_dir = scratch.path().join("repeat");
    let out = run_codegen(
        &[
            "--winmd",
            &winmd,
            "--lang",
            "js",
            "--namespace",
            namespaces[0],
            "--namespace",
            namespaces[1],
            "--namespace",
            namespaces[2],
            "--namespace",
            namespaces[3],
            "--namespace",
            namespaces[0],
        ],
        &repeat_dir,
    );
    assert_ok(&out);

    // 3. Single invocation with comma-separated --namespace list.
    let comma_dir = scratch.path().join("comma");
    let comma_arg = namespaces.join(",");
    let out = run_codegen(
        &["--winmd", &winmd, "--lang", "js", "--namespace", &comma_arg],
        &comma_dir,
    );
    assert_ok(&out);

    // 4. Single invocation with --spec JSON manifest.
    let spec_dir = scratch.path().join("spec");
    let spec_file = scratch.path().join("targets.json");
    fs::write(
        &spec_file,
        serde_json::json!({
            "version": 1,
            "namespaces": namespaces,
        })
        .to_string(),
    )
    .unwrap();
    let out = run_codegen(
        &[
            "--winmd",
            &winmd,
            "--lang",
            "js",
            "--spec",
            spec_file.to_str().unwrap(),
        ],
        &spec_dir,
    );
    assert_ok(&out);

    let seq_hashes = sha256_tree(&seq_dir);
    let repeat_hashes = sha256_tree(&repeat_dir);
    let comma_hashes = sha256_tree(&comma_dir);
    let spec_hashes = sha256_tree(&spec_dir);

    assert!(seq_hashes.len() > 20, "expected generated JS+DTS files");
    assert_eq!(
        repeat_hashes, seq_hashes,
        "repeated --namespace diverged from sequential"
    );
    assert_eq!(
        comma_hashes, seq_hashes,
        "comma --namespace diverged from sequential"
    );
    assert_eq!(spec_hashes, seq_hashes, "--spec diverged from sequential");
}

#[test]
fn multi_namespace_and_spec_python_sha256_equivalence() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        eprintln!("Skipping: Windows.winmd not found");
        return;
    };
    let winmd = winmd.to_string_lossy().into_owned();
    let scratch = TempDir::new("py-equiv");

    // Part A: Multi-namespace --namespace vs --spec (both --pyi and --no-pyi),
    // using identical output leaf names so generated package/import names match!
    for pyi in [true, false] {
        let repeat_parent = scratch.path().join(format!("py_ns_repeat_{pyi}"));
        let spec_parent = scratch.path().join(format!("py_ns_spec_{pyi}"));
        fs::create_dir_all(&repeat_parent).unwrap();
        fs::create_dir_all(&spec_parent).unwrap();
        let repeat_dir = repeat_parent.join("sdk_bindings");
        let spec_dir = spec_parent.join("sdk_bindings");

        let mut args = vec![
            "--winmd",
            &winmd,
            "--lang",
            "py",
            "--namespace",
            "Windows.Foundation.Numerics",
            "--namespace",
            "Windows.Devices.Geolocation",
            "--namespace",
            "Windows.Foundation.Numerics",
        ];
        if !pyi {
            args.push("--no-pyi");
        }
        assert_ok(&run_codegen(&args, &repeat_dir));

        let spec_file = scratch.path().join(format!("py_ns_{pyi}.json"));
        fs::write(
            &spec_file,
            serde_json::json!({
                "version": 1,
                "namespaces": [
                    "Windows.Foundation.Numerics",
                    "Windows.Devices.Geolocation"
                ]
            })
            .to_string(),
        )
        .unwrap();
        let mut spec_args = vec![
            "--winmd",
            &winmd,
            "--lang",
            "py",
            "--spec",
            spec_file.to_str().unwrap(),
        ];
        if !pyi {
            spec_args.push("--no-pyi");
        }
        assert_ok(&run_codegen(&spec_args, &spec_dir));

        let repeat_hashes = sha256_tree(&repeat_dir);
        let spec_hashes = sha256_tree(&spec_dir);
        assert!(repeat_hashes.len() > 10);
        assert_eq!(
            repeat_hashes, spec_hashes,
            "Python multi-namespace --namespace vs --spec diverged (pyi={pyi})"
        );
    }

    // Part B: Sequential incremental Python --class-name vs single-invocation --spec classes!
    for pyi in [true, false] {
        let seq_parent = scratch.path().join(format!("py_cls_seq_{pyi}"));
        let batch_parent = scratch.path().join(format!("py_cls_batch_{pyi}"));
        fs::create_dir_all(&seq_parent).unwrap();
        fs::create_dir_all(&batch_parent).unwrap();
        let seq_dir = seq_parent.join("py_batch_pkg");
        let batch_dir = batch_parent.join("py_batch_pkg");

        let classes = [
            "Windows.Foundation.Uri",
            "Windows.Data.Xml.Dom.XmlDocument",
            "Windows.Globalization.Language",
        ];
        for cls in &classes {
            let mut args = vec!["--winmd", &winmd, "--lang", "py", "--class-name", cls];
            if !pyi {
                args.push("--no-pyi");
            }
            assert_ok(&run_codegen(&args, &seq_dir));
        }

        let spec_file = scratch.path().join(format!("py_cls_{pyi}.json"));
        fs::write(
            &spec_file,
            serde_json::json!({
                "version": 1,
                "classes": classes
            })
            .to_string(),
        )
        .unwrap();
        let mut batch_args = vec![
            "--winmd",
            &winmd,
            "--lang",
            "py",
            "--spec",
            spec_file.to_str().unwrap(),
        ];
        if !pyi {
            batch_args.push("--no-pyi");
        }
        assert_ok(&run_codegen(&batch_args, &batch_dir));

        let seq_hashes = sha256_tree(&seq_dir);
        let batch_hashes = sha256_tree(&batch_dir);
        assert_eq!(
            batch_hashes, seq_hashes,
            "Python sequential incremental --class-name diverged from batch --spec (pyi={pyi})"
        );
    }
}

#[test]
fn spec_mixed_namespaces_and_classes_and_dry_run() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        eprintln!("Skipping: Windows.winmd not found");
        return;
    };
    let winmd = winmd.to_string_lossy().into_owned();
    let scratch = TempDir::new("mixed-spec");

    let spec_file = scratch.path().join("mixed.json");
    fs::write(
        &spec_file,
        serde_json::json!({
            "version": 1,
            "namespaces": ["Windows.Foundation.Numerics"],
            "classes": [
                "Windows.Foundation.Uri",
                "Windows.Foundation.Numerics.Vector3"
            ]
        })
        .to_string(),
    )
    .unwrap();

    // --dry-run must validate without creating output directory.
    let dry_dir = scratch.path().join("dry_out");
    let dry = run_codegen(
        &[
            "--winmd",
            &winmd,
            "--lang",
            "js",
            "--spec",
            spec_file.to_str().unwrap(),
            "--dry-run",
        ],
        &dry_dir,
    );
    assert_ok(&dry);
    assert!(
        !dry_dir.exists(),
        "--dry-run must not create output directory"
    );

    // Live JS run generates both Windows.Foundation.Numerics structs and Windows.Foundation.Uri.
    let js_dir = scratch.path().join("js_out");
    assert_ok(&run_codegen(
        &[
            "--winmd",
            &winmd,
            "--lang",
            "js",
            "--spec",
            spec_file.to_str().unwrap(),
        ],
        &js_dir,
    ));
    assert!(js_dir.join("windows/foundation/Uri.js").is_file());
    assert!(
        js_dir
            .join("windows/foundation/numerics/Vector3.js")
            .is_file()
    );

    // Live Python run generates both as well.
    let py_dir = scratch.path().join("py_out");
    assert_ok(&run_codegen(
        &[
            "--winmd",
            &winmd,
            "--lang",
            "py",
            "--spec",
            spec_file.to_str().unwrap(),
        ],
        &py_dir,
    ));
    assert!(
        py_dir
            .join("src/py_out/windows/foundation/uri.py")
            .is_file()
    );
    assert!(
        py_dir
            .join("src/py_out/windows/foundation/numerics/vector3.py")
            .is_file()
    );
}

#[test]
fn batch_cli_rejects_ambiguous_malformed_and_partial_failures_atomically() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        eprintln!("Skipping: Windows.winmd not found");
        return;
    };
    let winmd = winmd.to_string_lossy().into_owned();
    let scratch = TempDir::new("fail-closed");
    let output = scratch.path().join("existing_out");

    // Seed baseline output.
    assert_ok(&run_codegen(
        &[
            "--winmd",
            &winmd,
            "--lang",
            "js",
            "--namespace",
            "Windows.Foundation",
            "--class-name",
            "Uri",
        ],
        &output,
    ));
    let before = sha256_tree(&output);

    let valid_spec = scratch.path().join("valid.json");
    fs::write(
        &valid_spec,
        r#"{"version":1,"namespaces":["Windows.Globalization"]}"#,
    )
    .unwrap();

    // Ambiguous / invalid CLI flag combinations.
    let cli_error_cases: &[(&str, Vec<&str>)] = &[
        (
            "multiple --namespace + bare --class-name",
            vec![
                "--winmd",
                &winmd,
                "--namespace",
                "Windows.Foundation",
                "--namespace",
                "Windows.Storage",
                "--class-name",
                "Uri",
            ],
        ),
        (
            "multiple --namespace + qualified --class-name",
            vec![
                "--winmd",
                &winmd,
                "--namespace",
                "Windows.Foundation",
                "--namespace",
                "Windows.Storage",
                "--class-name",
                "Windows.Foundation.Uri",
            ],
        ),
        (
            "comma multi --namespace + --class-name",
            vec![
                "--winmd",
                &winmd,
                "--namespace",
                "Windows.Foundation,Windows.Storage",
                "--class-name",
                "Uri",
            ],
        ),
        (
            "--spec + --namespace conflict",
            vec![
                "--winmd",
                &winmd,
                "--spec",
                valid_spec.to_str().unwrap(),
                "--namespace",
                "Windows.Foundation",
            ],
        ),
        (
            "--spec + --class-name conflict",
            vec![
                "--winmd",
                &winmd,
                "--spec",
                valid_spec.to_str().unwrap(),
                "--class-name",
                "Windows.Foundation.Uri",
            ],
        ),
        (
            "empty --namespace",
            vec!["--winmd", &winmd, "--namespace", ""],
        ),
        (
            "empty segment in comma --namespace",
            vec![
                "--winmd",
                &winmd,
                "--namespace",
                "Windows.Foundation,,Windows.Storage",
            ],
        ),
    ];

    for (label, args) in cli_error_cases {
        let out = run_codegen(args, &output);
        assert!(
            !out.status.success(),
            "case `{label}` unexpectedly succeeded"
        );
        assert_eq!(
            sha256_tree(&output),
            before,
            "case `{label}` mutated existing output"
        );
    }

    // Malformed / invalid --spec files + partial-batch failure (valid ns + nonexistent class).
    let spec_error_cases: &[(&str, &str)] = &[
        ("invalid json", r#"{"version": 1, broken"#),
        (
            "unsupported version",
            r#"{"version": 2, "namespaces": ["Windows.Foundation"]}"#,
        ),
        (
            "unknown field",
            r#"{"version": 1, "namespaces": ["Windows.Foundation"], "extra": true}"#,
        ),
        (
            "empty spec",
            r#"{"version": 1, "namespaces": [], "classes": []}"#,
        ),
        ("unqualified class", r#"{"version": 1, "classes": ["Uri"]}"#),
        ("empty namespace", r#"{"version": 1, "namespaces": [""]}"#),
        (
            "partial batch with nonexistent class",
            r#"{"version": 1, "namespaces": ["Windows.Globalization"], "classes": ["Windows.Foundation.NonExistentClass999"]}"#,
        ),
    ];

    for (index, (label, body)) in spec_error_cases.iter().enumerate() {
        let spec_path = scratch.path().join(format!("bad_{index}.json"));
        fs::write(&spec_path, body).unwrap();
        let out = run_codegen(
            &[
                "--winmd",
                &winmd,
                "--lang",
                "js",
                "--spec",
                spec_path.to_str().unwrap(),
            ],
            &output,
        );
        assert!(
            !out.status.success(),
            "spec case `{label}` unexpectedly succeeded"
        );
        assert_eq!(
            sha256_tree(&output),
            before,
            "spec case `{label}` mutated existing output"
        );
    }
}

#[test]
fn cli_commit_fault_injection_preserves_existing_output_across_both_merge_modes() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        eprintln!("Skipping: Windows.winmd not found");
        return;
    };
    let winmd = winmd.to_string_lossy().into_owned();
    let scratch = TempDir::new("fault-injection-cli");

    // 1. Mode A (delta_into_backup): large base (Windows.Foundation + Windows.Globalization),
    // small incremental delta (Windows.Foundation.Numerics).
    let delta_out = scratch.path().join("delta_out");
    assert_ok(&run_codegen(
        &[
            "--winmd",
            &winmd,
            "--lang",
            "js",
            "--namespace",
            "Windows.Foundation",
            "--namespace",
            "Windows.Globalization",
        ],
        &delta_out,
    ));
    let delta_before = sha256_tree(&delta_out);

    let failed_delta = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            &winmd,
            "--lang",
            "js",
            "--namespace",
            "Windows.Foundation.Numerics",
            "--output",
        ])
        .arg(&delta_out)
        .env(
            "DYNWINRT_CODEGEN_TEST_FAIL_OUTPUT_COMMIT",
            "mid_delta_apply",
        )
        .output()
        .expect("spawn mid_delta_apply failure");
    assert!(!failed_delta.status.success());
    let stderr = String::from_utf8_lossy(&failed_delta.stderr);
    assert!(
        stderr.contains("mid_delta_apply"),
        "expected injected mid_delta_apply error, got:\n{stderr}"
    );
    assert_eq!(
        sha256_tree(&delta_out),
        delta_before,
        "mid_delta_apply failure must leave existing output 100% byte-for-byte intact"
    );

    // Retry cleanly and verify all 3 namespaces exist.
    assert_ok(&run_codegen(
        &[
            "--winmd",
            &winmd,
            "--lang",
            "js",
            "--namespace",
            "Windows.Foundation.Numerics",
        ],
        &delta_out,
    ));
    assert!(delta_out.join("windows/foundation/Uri.js").is_file());
    assert!(
        delta_out
            .join("windows/globalization/Calendar.js")
            .is_file()
    );
    assert!(
        delta_out
            .join("windows/foundation/numerics/Vector3.js")
            .is_file()
    );

    // 2. Mode B (untouched_into_stage): tiny base (Uri only), larger incremental delta (Windows.Globalization).
    let mode_b_out = scratch.path().join("mode_b_out");
    assert_ok(&run_codegen(
        &[
            "--winmd",
            &winmd,
            "--lang",
            "js",
            "--namespace",
            "Windows.Foundation",
            "--class-name",
            "Uri",
        ],
        &mode_b_out,
    ));
    let mode_b_before = sha256_tree(&mode_b_out);

    let failed_mode_b = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            &winmd,
            "--lang",
            "js",
            "--namespace",
            "Windows.Globalization",
            "--output",
        ])
        .arg(&mode_b_out)
        .env(
            "DYNWINRT_CODEGEN_TEST_FAIL_OUTPUT_COMMIT",
            "mid_untouched_move",
        )
        .output()
        .expect("spawn mid_untouched_move failure");
    assert!(!failed_mode_b.status.success());
    let stderr_b = String::from_utf8_lossy(&failed_mode_b.stderr);
    assert!(
        stderr_b.contains("mid_untouched_move"),
        "expected injected mid_untouched_move error, got:\n{stderr_b}"
    );
    assert_eq!(
        sha256_tree(&mode_b_out),
        mode_b_before,
        "mid_untouched_move failure must leave existing output 100% byte-for-byte intact"
    );

    // Confirm no stage/backup residue survived either rollback.
    for entry in fs::read_dir(scratch.path()).unwrap().map(Result::unwrap) {
        let name = entry.file_name().to_string_lossy().into_owned();
        assert!(
            !name.contains(".dynwinrt-stage-") && !name.contains(".dynwinrt-backup-"),
            "unexpected transaction residue left behind: {name}"
        );
    }

    // Retry cleanly.
    assert_ok(&run_codegen(
        &[
            "--winmd",
            &winmd,
            "--lang",
            "js",
            "--namespace",
            "Windows.Globalization",
        ],
        &mode_b_out,
    ));
    assert!(mode_b_out.join("windows/foundation/Uri.js").is_file());
    assert!(
        mode_b_out
            .join("windows/globalization/Calendar.js")
            .is_file()
    );
}

#[test]
fn spec_mixed_winrt_com_and_win32_in_single_transaction() {
    let Some(windows_winmd) = common::resolve_windows_winmd() else {
        return;
    };
    let Ok(win32_winmd) = std::env::var("DYNWINRT_WIN32_WINMD") else {
        eprintln!("Skipping mixed WinRT+COM+Win32 spec test: DYNWINRT_WIN32_WINMD not set");
        return;
    };
    if !Path::new(&win32_winmd).is_file() {
        return;
    }
    let metadata = format!("{};{}", windows_winmd.display(), win32_winmd);
    let scratch = TempDir::new("mixed-domains-spec");
    let spec_file = scratch.path().join("all_domains.json");
    fs::write(
        &spec_file,
        serde_json::json!({
            "version": 1,
            "winmds": [windows_winmd],
            "namespaces": [
                "Windows.Foundation.Numerics",
                "Windows.Win32.System.Registry"
            ],
            "classes": [
                "Windows.Foundation.Uri",
                "Windows.Win32.UI.Shell.ITaskbarList3"
            ]
        })
        .to_string(),
    )
    .unwrap();

    let output = scratch.path().join("mixed_out");
    assert_ok(&run_codegen(
        &[
            "--winmd",
            &win32_winmd,
            "--lang",
            "js",
            "--spec",
            spec_file.to_str().unwrap(),
        ],
        &output,
    ));
    assert!(output.join("windows/foundation/Uri.js").is_file());
    assert!(
        output
            .join("windows/foundation/numerics/Vector3.js")
            .is_file()
    );
    assert!(output.join("com/index.js").is_file());
    assert!(output.join("win32/index.js").is_file());
    let pkg = fs::read_to_string(output.join("package.json")).unwrap();
    assert!(pkg.contains("\"./com\""), "{pkg}");
    assert!(pkg.contains("\"./win32\""), "{pkg}");
    assert!(pkg.contains("\"./windows/foundation/Uri\""), "{pkg}");

    // Mixing Win32/COM into --lang py must fail closed without mutating output.
    let before = sha256_tree(&output);
    let py_fail = run_codegen(
        &[
            "--winmd",
            &metadata,
            "--lang",
            "py",
            "--spec",
            spec_file.to_str().unwrap(),
        ],
        &output,
    );
    assert!(!py_fail.status.success());
    assert_eq!(sha256_tree(&output), before);

    // Mixed WinRT + flat Win32 + report-only COM target (`MFASYNCRESULT`) in a batch
    // MUST fail closed without committing any `com/`, `win32/`, or `package.json` changes!
    let report_only_spec = scratch.path().join("report_only_batch.json");
    fs::write(
        &report_only_spec,
        serde_json::json!({
            "version": 1,
            "namespaces": [
                "Windows.Foundation.Numerics",
                "Windows.Win32.System.SystemInformation"
            ],
            "classes": [
                "Windows.Globalization.Calendar",
                "Windows.Win32.Media.MediaFoundation.MFASYNCRESULT"
            ]
        })
        .to_string(),
    )
    .unwrap();
    let batch_fail_existing = run_codegen(
        &[
            "--winmd",
            &metadata,
            "--lang",
            "js",
            "--spec",
            report_only_spec.to_str().unwrap(),
        ],
        &output,
    );
    assert!(
        !batch_fail_existing.status.success(),
        "batch containing report-only COM target must fail closed"
    );
    assert_eq!(
        sha256_tree(&output),
        before,
        "batch failure with report-only COM target must leave existing output 100% untouched"
    );

    let fresh_out = scratch.path().join("fresh_report_only_batch");
    let batch_fail_fresh = run_codegen(
        &[
            "--winmd",
            &metadata,
            "--lang",
            "js",
            "--spec",
            report_only_spec.to_str().unwrap(),
        ],
        &fresh_out,
    );
    assert!(!batch_fail_fresh.status.success());
    assert!(
        !fresh_out.exists(),
        "batch failure with report-only COM target must not publish a new output directory"
    );
}

#[test]
fn unknown_or_typoed_winrt_namespace_fails_closed_without_mutating_js_or_python_output() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        eprintln!("Skipping: Windows.winmd not found");
        return;
    };
    let winmd = winmd.to_string_lossy().into_owned();
    let scratch = TempDir::new("unknown-ns");

    // 1. Python single-namespace & batch typo must fail closed WITHOUT wiping existing package files!
    let py_out = scratch.path().join("py_existing");
    assert_ok(&run_codegen(
        &[
            "--winmd",
            &winmd,
            "--lang",
            "py",
            "--namespace",
            "Windows.Foundation.Numerics",
        ],
        &py_out,
    ));
    let py_before = sha256_tree(&py_out);
    assert!(py_before.len() > 10);

    let py_single_typo = run_codegen(
        &[
            "--winmd",
            &winmd,
            "--lang",
            "py",
            "--namespace",
            "Windows.Foundation.TypoDoesNotExist",
        ],
        &py_out,
    );
    assert!(
        !py_single_typo.status.success(),
        "unknown single namespace must exit non-zero for Python"
    );
    assert!(
        String::from_utf8_lossy(&py_single_typo.stderr).contains("not found in loaded metadata"),
        "{}",
        String::from_utf8_lossy(&py_single_typo.stderr)
    );
    assert_eq!(
        sha256_tree(&py_out),
        py_before,
        "unknown namespace must not delete or modify existing Python output"
    );

    let py_batch_typo = run_codegen(
        &[
            "--winmd",
            &winmd,
            "--lang",
            "py",
            "--namespace",
            "Windows.Globalization",
            "--namespace",
            "Windows.NoSuchNamespace",
        ],
        &py_out,
    );
    assert!(
        !py_batch_typo.status.success(),
        "batch with unknown namespace must fail closed for Python"
    );
    assert_eq!(sha256_tree(&py_out), py_before);

    // 2. JS single-namespace & batch typo must also fail closed without mutating existing output!
    let js_out = scratch.path().join("js_existing");
    assert_ok(&run_codegen(
        &[
            "--winmd",
            &winmd,
            "--lang",
            "js",
            "--namespace",
            "Windows.Foundation.Numerics",
        ],
        &js_out,
    ));
    let js_before = sha256_tree(&js_out);

    let js_single_typo = run_codegen(
        &[
            "--winmd",
            &winmd,
            "--lang",
            "js",
            "--namespace",
            "Windows.Foundation.TypoDoesNotExist",
        ],
        &js_out,
    );
    assert!(!js_single_typo.status.success());
    assert_eq!(sha256_tree(&js_out), js_before);

    let js_spec_typo = scratch.path().join("typo_spec.json");
    fs::write(
        &js_spec_typo,
        r#"{"version":1,"namespaces":["Windows.Globalization","Windows.DoesNotExist"]}"#,
    )
    .unwrap();
    let js_batch_typo = run_codegen(
        &[
            "--winmd",
            &winmd,
            "--lang",
            "js",
            "--spec",
            js_spec_typo.to_str().unwrap(),
        ],
        &js_out,
    );
    assert!(!js_batch_typo.status.success());
    assert_eq!(sha256_tree(&js_out), js_before);

    // Fresh output dir must not even be created on unknown namespace!
    let fresh_typo = scratch.path().join("fresh_typo_out");
    let fresh_fail = run_codegen(
        &[
            "--winmd",
            &winmd,
            "--lang",
            "js",
            "--namespace",
            "Windows.DoesNotExist",
        ],
        &fresh_typo,
    );
    assert!(!fresh_fail.status.success());
    assert!(!fresh_typo.exists());
}
