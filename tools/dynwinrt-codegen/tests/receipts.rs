// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

mod common;
mod support;

use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn cli() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"));
    cmd.env_remove("DYNWINRT_CODEGEN_NPM_VERSION")
        .env_remove("DYNWINRT_CODEGEN_PACKAGE_TARGET");
    cmd
}

fn generate(winmd: &Path, dir: &Path) -> Command {
    let mut cmd = cli();
    cmd.args(["generate", "--winmd"])
        .arg(winmd)
        .arg("--output")
        .arg(dir);
    cmd
}

fn json(out: &Output) -> Value {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout.first(), Some(&b'{'));
    assert!(out.stdout.ends_with(b"}\n"));
    assert_eq!(out.stdout.iter().filter(|&&b| b == b'\n').count(), 1);
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["schemaVersion"], 1);
    value
}

fn check_files(receipt: &Value, dir: &Path) {
    fn walk(root: &Path, dir: &Path, names: &mut Vec<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, names);
            } else {
                names.push(
                    path.strip_prefix(root)
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .replace('\\', "/"),
                );
            }
        }
    }
    let mut names = vec![];
    walk(dir, dir, &mut names);
    names.sort();
    assert_eq!(receipt["generatedFileCount"], names.len());
    assert_eq!(receipt["generatedFiles"], serde_json::json!(names));
    assert!(
        dir.join(receipt["entrypoints"]["root"].as_str().unwrap())
            .is_file()
    );
    if let Some(types) = receipt["entrypoints"]["types"].as_str() {
        assert!(dir.join(types).is_file());
    }
}

#[test]
fn version_flags_match_capabilities_with_and_without_npm_override() {
    for version in [None, Some(""), Some("1.2.3-preview.4")] {
        let run = |args: &[&str]| {
            let mut cmd = cli();
            if let Some(version) = version {
                cmd.env("DYNWINRT_CODEGEN_NPM_VERSION", version);
            }
            cmd.args(args).output().unwrap()
        };
        let expected = match version {
            _ if cfg!(feature = "package-py") => env!("CARGO_PKG_VERSION"),
            None | Some("") => env!("CARGO_PKG_VERSION"),
            Some(value) => value,
        };
        for flag in ["--version", "-V"] {
            let out = run(&[flag]);
            assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
            assert_eq!(
                out.stdout,
                format!("dynwinrt-codegen {expected}\n").as_bytes()
            );
        }
        assert_eq!(
            json(&run(&["capabilities", "--json"]))["codegenVersion"],
            expected
        );
    }
}

#[test]
fn help_lists_only_public_commands_but_keeps_legacy_entrypoints() {
    let help = |args: &[&str]| {
        let out = cli().args(args).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let top = help(&["--help"]);
    let mut commands: Vec<_> = top
        .split_once("Commands:\n")
        .unwrap()
        .1
        .lines()
        .take_while(|line| !line.is_empty())
        .map(|line| line.split_whitespace().next().unwrap())
        .collect();
    commands.sort_unstable();
    assert_eq!(commands, ["capabilities", "generate", "inspect", "search"]);
    assert!(top.contains("--target"));
    for command in ["com-census", "win32-census", "com-capability-census"] {
        assert!(help(&[command, "--help"]).contains("--winmd"));
    }

    let generate = help(&["generate", "--help"]);
    assert_eq!(help(&["help", "generate"]), generate);
    for (heading, flag) in [
        ("Metadata inputs:", "--winmd"),
        ("Target selection:", "--target"),
        ("Output and language:", "-o, --output"),
        ("Bundling and automation:", "--manifest"),
    ] {
        let section = generate.split_once(heading).unwrap().1;
        assert!(
            section
                .lines()
                .skip(1)
                .take_while(|line| line.is_empty() || line.starts_with(' '))
                .any(|line| line.trim_start().starts_with(flag)),
            "{heading} missing {flag}"
        );
    }
    assert!(!generate.contains("--pyi"));
    assert!(!generate.contains("--raw-object-returns"));
    let conflict = cli()
        .args(["generate", "--lang", "py", "--pyi", "--no-pyi"])
        .output()
        .unwrap();
    assert_eq!(conflict.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&conflict.stderr)
            .contains("'--pyi' cannot be used with '--no-pyi'")
    );
}

#[test]
fn capabilities_match_plain_output() {
    let plain = cli().arg("capabilities").output().unwrap();
    let lines = String::from_utf8(plain.stdout).unwrap();
    assert!(lines.ends_with("inspect\ncapabilities.json\ngenerate.json\n"));
    assert!(lines.lines().any(|name| name == "lang.py"));
    assert!(lines.lines().any(|name| name == "python.emit-wheel"));
    if cfg!(feature = "package-py") {
        assert!(
            !lines
                .lines()
                .any(|name| name == "lang.js" || name.starts_with("javascript."))
        );
    } else {
        assert!(lines.lines().any(|name| name == "lang.js"));
        assert!(lines.lines().any(|name| name == "javascript.module-format"));
    }
    let value = json(&cli().args(["capabilities", "--json"]).output().unwrap());
    assert_eq!(
        value["capabilities"],
        serde_json::json!(lines.lines().collect::<Vec<_>>())
    );
    assert_eq!(value["codegenVersion"], env!("CARGO_PKG_VERSION"));
    for key in [
        "jsWinrtSupportVersion",
        "pyRuntimeAbiVersion",
        "win32JsManifestVersion",
        "win32PyManifestVersion",
    ] {
        assert!(value["runtimeAbi"][key].as_u64().unwrap() > 0);
    }
}

#[test]
fn javascript_receipts_preview_and_incremental_manifest() {
    let Some(winmd) = support::resolve_windows_winmd() else {
        return;
    };
    let tmp = support::TempDir::new("receipt-js");
    let manifest = tmp.path().join("receipt.json");
    for format in ["cjs", "esm"] {
        let dir = tmp.path().join(format);
        let run = || {
            let mut cmd = generate(&winmd, &dir);
            cmd.args([
                "--target",
                "Windows.Foundation:Uri",
                "--target",
                "Windows.Storage.Streams:Buffer",
                "--module-format",
                format,
                "--json-verbose",
            ]);
            cmd
        };
        let preview = json(&run().args(["--json", "--dry-run"]).output().unwrap());
        assert_eq!(preview["dryRun"], true);
        assert!(!dir.exists());
        let out = run()
            .args(["--json", "--manifest"])
            .arg(&manifest)
            .output()
            .unwrap();
        let value = json(&out);
        assert_eq!(fs::read(&manifest).unwrap(), out.stdout);
        assert!(String::from_utf8_lossy(&out.stderr).contains("Generated "));
        assert_eq!(value["generatedFiles"], preview["generatedFiles"]);
        check_files(&value, &dir);
        assert_eq!(value["moduleFormat"], format);
        assert_eq!(
            value["runtimeClasses"],
            if format == "esm" {
                "on-demand"
            } else {
                "eager"
            }
        );
        let exports = value["exports"].as_array().unwrap();
        assert_eq!(exports.len(), 2);
        assert_eq!(exports[0]["fullName"], "Windows.Foundation.Uri");
        assert_eq!(exports[0]["symbol"], "Uri");
        assert_eq!(exports[1]["symbol"], "Buffer");
        for export in exports {
            assert!(dir.join(export["module"].as_str().unwrap()).is_file());
        }
        assert!(
            value["importExamples"]["esm"]
                .as_str()
                .unwrap()
                .contains("Uri")
        );
        fs::write(dir.join("unrelated.txt"), "not generated").unwrap();
        let plain = run().arg("--manifest").arg(&manifest).output().unwrap();
        assert!(
            plain.status.success(),
            "{}",
            String::from_utf8_lossy(&plain.stderr)
        );
        assert!(String::from_utf8_lossy(&plain.stdout).contains("Generated "));
        assert_eq!(fs::read(&manifest).unwrap(), out.stdout);
    }
}

#[test]
fn python_spec_receipt_observes_stubs_wheel_and_deprecation() {
    let Some(winmd) = support::resolve_windows_winmd() else {
        return;
    };
    let tmp = support::TempDir::new("receipt-py");
    let spec = tmp.path().join("spec.json");
    fs::write(
        &spec,
        r#"{"version":1,"classes":["Windows.Foundation.Uri","Windows.Globalization.Language","Windows.Foundation.DeferralCompletedHandler","Windows.Foundation.DateTime"],"lang":"py"}"#,
    ).unwrap();
    for pyi in [true, false] {
        let dir = tmp.path().join(if pyi { "with_stubs" } else { "no_stubs" });
        let run = || {
            let mut cmd = generate(&winmd, &dir);
            cmd.arg("--spec").arg(&spec).args([
                "--json",
                "--json-verbose",
                "--emit-wheel",
                "--raw-object-returns",
                if pyi { "--pyi" } else { "--no-pyi" },
            ]);
            cmd
        };
        let preview = json(&run().arg("--dry-run").output().unwrap());
        assert!(!dir.exists());
        assert!(preview["wheelPath"].is_null());
        let value = json(&run().output().unwrap());
        assert_eq!(preview["generatedFileCount"], value["generatedFileCount"]);
        assert_eq!(preview["generatedFiles"], value["generatedFiles"]);
        check_files(&value, &dir);
        assert!(Path::new(value["wheelPath"].as_str().unwrap()).is_file());
        assert_eq!(value["entrypoints"]["types"].is_string(), pyi);
        let exports = value["exports"].as_array().unwrap();
        assert_eq!(exports.len(), 4);
        assert_eq!(exports[0]["symbol"], "DateTime_TYPE");
        assert_eq!(exports[1]["symbol"], "DeferralCompletedHandlerCreate");
        assert_eq!(exports[2]["symbol"], "Uri");
        assert!(
            value["importExamples"]["python"]
                .as_str()
                .unwrap()
                .ends_with(".windows.foundation.date_time import DateTime_TYPE")
        );
        assert!(!value["warnings"].as_array().unwrap().is_empty());
    }
}

#[test]
fn repeated_namespaces_do_not_advertise_transitive_exports() {
    let Some(winmd) = support::resolve_windows_winmd() else {
        return;
    };
    let tmp = support::TempDir::new("receipt-namespaces");
    let dir = tmp.path().join("batch");
    let value = json(
        &generate(&winmd, &dir)
            .args([
                "--json",
                "--namespace",
                "Windows.Data.Json",
                "--namespace",
                "Windows.Foundation.Metadata",
            ])
            .output()
            .unwrap(),
    );
    let namespaces = value["entrypoints"]["namespaces"].as_object().unwrap();
    assert_eq!(namespaces.len(), 2);
    for ns in ["Windows.Data.Json", "Windows.Foundation.Metadata"] {
        assert_eq!(namespaces[ns], serde_json::json!({"winrt":"index.js"}));
        assert!(
            dir.join(namespaces[ns]["winrt"].as_str().unwrap())
                .is_file()
        );
        assert!(value["exports"].as_array().unwrap().iter().any(|e| {
            e["fullName"]
                .as_str()
                .unwrap()
                .starts_with(&format!("{ns}."))
        }));
    }
    assert!(value["exports"].as_array().unwrap().iter().all(|e| {
        namespaces.contains_key(e["fullName"].as_str().unwrap().rsplit_once('.').unwrap().0)
    }));
}

fn check_com_facades(dir: &Path, consumer: &str) {
    let Some(tsc) = support::resolve_tsc() else {
        return;
    };
    fs::write(dir.join("consumer.mts"), consumer).unwrap();
    let mut options = support::StrictTscOptions {
        module: "NodeNext",
        module_resolution: "NodeNext",
        include: vec!["consumer.mts", "globals.d.ts"],
        ..Default::default()
    };
    support::configure_node_types(&mut options, dir, &support::repo_root().join("bindings/js"));
    support::run_strict_tsc_with_options(&tsc, dir, &options);
}

#[test]
fn mixed_namespaces_resolve_each_surface_and_safety_level() {
    let Some(winmd) = support::resolve_win32_winmd() else {
        return;
    };
    let tmp = support::TempDir::new("receipt-mixed");
    let xml = "Windows.Win32.Data.Xml.XmlLite";
    let shell = "Windows.Win32.UI.Shell";
    for lang in ["js", "py"] {
        let dir = tmp.path().join(format!("mixed_{lang}"));
        let receipt = json(
            &generate(&winmd, &dir)
                .args([
                    "--json",
                    "--lang",
                    lang,
                    "--target",
                    &format!("{xml}:IXmlReader,IXmlResolver"),
                    "--target",
                    &format!("{shell}:ITaskbarList,Apis"),
                ])
                .output()
                .unwrap(),
        );
        assert!(receipt.get("generatedFiles").is_none());
        let namespaces = &receipt["entrypoints"]["namespaces"];
        assert_eq!(namespaces[xml].as_object().unwrap().len(), 2);
        assert_eq!(namespaces[shell].as_object().unwrap().len(), 2);
        if lang == "py" {
            assert_eq!(
                receipt["runtimeContract"]["requiredSubpaths"],
                serde_json::json!([
                    "com",
                    "com._projection_v1",
                    "com.abi",
                    "com.unsafe",
                    "win32",
                    "win32.abi"
                ])
            );
        }
        let mut checks = Vec::new();
        for (ns, bucket, symbol) in [
            (xml, "com", "IXmlResolver"),
            (xml, "comUnsafe", "IXmlReaderUnsafe"),
            (shell, "com", "ITaskbarList"),
            (
                shell,
                "win32",
                if lang == "py" {
                    "assoc_is_dangerous"
                } else {
                    "assocIsDangerous"
                },
            ),
        ] {
            let entry = namespaces[ns][bucket].as_str().unwrap();
            let export = receipt["exports"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["symbol"] == symbol)
                .unwrap();
            let module = export["module"].as_str().unwrap();
            let barrel = if lang == "py" {
                dir.join(entry.strip_prefix("mixed_py.").unwrap().replace('.', "/"))
                    .join("__init__.py")
            } else {
                dir.join(entry)
            };
            assert!(fs::read_to_string(barrel).unwrap().contains(symbol));
            checks.push((entry, module, symbol));
        }
        // Codegen-only jobs do not build native bindings. When installed, resolve
        // the barrel and leaf independently and compare the actual exported values.
        let mut command = if lang == "js" {
            let runtime = support::repo_root().join("bindings/js");
            if !runtime.join("dist/winrt.js").is_file() {
                eprintln!("Skipping live JS receipt imports: build bindings/js first");
                continue;
            }
            let mut cmd = Command::new("node");
            cmd.args([
                "-e",
                r#"
const assert = require('node:assert/strict');
const fs = require('node:fs');
fs.mkdirSync('node_modules/@microsoft', {recursive: true});
fs.symlinkSync(process.argv[1], 'node_modules/@microsoft/dynwinrt', 'junction');
for (const [entry, leaf, symbol] of JSON.parse(process.argv[2])) {
  const value = require('./' + entry)[symbol];
  assert.notEqual(value, undefined);
  assert.equal(value, require('./' + leaf)[symbol]);
}
"#,
            ])
            .arg(runtime);
            cmd
        } else {
            let mut cmd = Command::new(common::resolve_python());
            cmd.args(["-c", r#"
import importlib, importlib.util, json, sys
if importlib.util.find_spec("dynwinrt") is None:
    sys.exit(77)
for entry, leaf, symbol in json.loads(sys.argv[1]):
    assert getattr(importlib.import_module(entry), symbol) is getattr(importlib.import_module(leaf), symbol)
"#]).env("PYTHONPATH", tmp.path());
            cmd
        };
        let out = command
            .current_dir(&dir)
            .arg(serde_json::to_string(&checks).unwrap())
            .output()
            .unwrap();
        if lang == "py" && out.status.code() == Some(77) {
            eprintln!("Skipping live Python receipt imports: install dynwinrt first");
            continue;
        }
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        if lang == "js" {
            check_com_facades(
                &dir,
                r#"import { ITaskbarList } from './com/index.mjs';
import { IXmlReaderUnsafe } from './com/unsafe/index.mjs';
import type { PointerOwnershipMode } from './com/unsafe/index.mjs';
void [ITaskbarList, IXmlReaderUnsafe];
// @ts-expect-error Unsafe companions are not exposed by the safe facade.
import { IXmlReaderUnsafe as unsafe } from './com/index.mjs';
"#,
            );
        }
    }
}

#[test]
fn custom_runtime_subpaths_match_emitted_imports() {
    let (Some(winmd), Some(native)) = (
        support::resolve_windows_winmd(),
        support::resolve_win32_winmd(),
    ) else {
        return;
    };
    let tmp = support::TempDir::new("receipt-runtime");
    let custom = "custom-runtime";
    let official = "@microsoft/dynwinrt";
    let uri = "Windows.Foundation:Uri";
    let taskbar = "Windows.Win32.UI.Shell:ITaskbarList";
    let system = "Windows.Win32.System.SystemInformation:Apis";
    let com = vec!["com", "com-support/v1", "com/abi"];
    for (i, (metadata, target, import, package, expected)) in [
        (&winmd, uri, custom, custom, vec![]),
        (&native, taskbar, custom, custom, vec![]),
        (
            &native,
            "Windows.Win32.Data.Xml.XmlLite:IXmlReader",
            custom,
            custom,
            vec![],
        ),
        (&native, system, custom, custom, vec!["abi"]),
        (&winmd, uri, "custom-runtime/sub", custom, vec!["sub"]),
        (
            &winmd,
            uri,
            "@microsoft/dynwinrt/sub",
            official,
            vec!["sub"],
        ),
        (
            &native,
            taskbar,
            "@microsoft/dynwinrt/com",
            official,
            com.clone(),
        ),
        (
            &native,
            taskbar,
            "@microsoft/dynwinrt/com/abi",
            official,
            com,
        ),
        (
            &native,
            system,
            "@microsoft/dynwinrt/win32",
            official,
            vec!["win32", "win32/abi"],
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let dir = tmp.path().join(format!("case{i}"));
        let receipt = json(
            &generate(metadata, &dir)
                .args([
                    "--json",
                    "--json-verbose",
                    "--import-name",
                    import,
                    "--target",
                    target,
                ])
                .output()
                .unwrap(),
        );
        assert_eq!(receipt["runtimeContract"]["package"], package, "{import}");
        assert_eq!(
            receipt["runtimeContract"]["requiredSubpaths"],
            serde_json::json!(expected)
        );
        let mut imports = std::collections::BTreeSet::new();
        for file in receipt["generatedFiles"].as_array().unwrap() {
            let path = file.as_str().unwrap();
            if !path.ends_with(".js") && !path.ends_with(".d.ts") {
                continue;
            }
            let source = fs::read_to_string(dir.join(path)).unwrap();
            for specifier in source.split(['\'', '"']).filter(|s| {
                *s == package
                    || s.strip_prefix(package)
                        .is_some_and(|rest| rest.starts_with('/'))
            }) {
                imports.insert(specifier.to_owned());
            }
        }
        let mut required = std::collections::BTreeSet::from([import.to_owned()]);
        required.extend(expected.iter().map(|s| format!("{package}/{s}")));
        assert_eq!(imports, required, "{target} using {import}");
    }
}

#[test]
fn receipt_rejections_do_not_publish() {
    let Some(winmd) = support::resolve_windows_winmd() else {
        return;
    };
    let tmp = support::TempDir::new("receipt-invalid");
    let dir = tmp.path().join("generated");
    let run = || {
        let mut cmd = generate(&winmd, &dir);
        cmd.args(["--class-name", "Windows.Foundation.Uri"]);
        cmd
    };
    let manifest = tmp.path().join("receipt.json");
    fs::write(&manifest, "old receipt").unwrap();
    for output in [
        run().arg("--json-verbose").output().unwrap(),
        run()
            .args(["--json", "--manifest"])
            .arg(dir.join("receipt.json"))
            .output()
            .unwrap(),
        run()
            .args(["--json", "--dry-run", "--manifest"])
            .arg(&manifest)
            .output()
            .unwrap(),
        run()
            .args(["--json", "--manifest"])
            .arg(&manifest)
            .env("DYNWINRT_CODEGEN_TEST_FAIL_OUTPUT_COMMIT", "before_publish")
            .output()
            .unwrap(),
    ] {
        assert!(
            !output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(output.stdout.is_empty());
    }
    assert_eq!(fs::read_to_string(manifest).unwrap(), "old receipt");
    assert!(!dir.exists());
}

#[test]
fn native_receipts_use_real_safe_unsafe_and_flat_exports() {
    let Some(winmd) = support::resolve_win32_winmd() else {
        return;
    };
    let tmp = support::TempDir::new("receipt-native");
    for lang in ["js", "py"] {
        let dir = tmp.path().join(format!("native_{lang}"));
        let targets = "Windows.Win32.UI.Shell.ITaskbarList,\
            Windows.Win32.Data.Xml.XmlLite.IXmlReader,\
            Windows.Win32.UI.WindowsAndMessaging.Apis,\
            Windows.Win32.Graphics.Gdi.Apis,\
            Windows.Win32.System.SystemInformation.Apis";
        let out = generate(&winmd, &dir)
            .args([
                "--lang",
                lang,
                "--json",
                "--json-verbose",
                "--class-name",
                targets,
            ])
            .output()
            .unwrap();
        let value = json(&out);
        check_files(&value, &dir);
        if lang == "js" {
            for file in value["generatedFiles"].as_array().unwrap() {
                if let Some(stem) = file.as_str().unwrap().strip_suffix("index.mjs") {
                    assert!(dir.join(format!("{stem}index.d.mts")).is_file(), "{file}");
                }
            }
        }
        let exports = value["exports"].as_array().unwrap();
        let ui = "Windows.Win32.UI.WindowsAndMessaging";
        let gdi = "Windows.Win32.Graphics.Gdi";
        for (ns, name, js, py) in [
            (ui, "EnumWindows", "enumWindows", "enum_windows"),
            (
                ui,
                "EnumChildWindows",
                "enumChildWindows",
                "enum_child_windows",
            ),
            (
                ui,
                "EnumThreadWindows",
                "enumThreadWindows",
                "enum_thread_windows",
            ),
            (
                gdi,
                "EnumDisplayMonitors",
                "enumDisplayMonitors",
                "enum_display_monitors",
            ),
        ] {
            let full_name = format!("{ns}.{name}");
            let export = exports
                .iter()
                .find(|e| e["fullName"] == full_name)
                .unwrap_or_else(|| panic!("Missing {lang} export {full_name}"));
            assert_eq!(export["apiSurface"], "win32");
            assert_eq!(export["status"], "safe_complete");
            assert_eq!(export["symbol"], if lang == "py" { py } else { js });
            let entry = value["entrypoints"]["namespaces"][ns]["win32"]
                .as_str()
                .unwrap();
            assert_eq!(
                export["module"],
                if lang == "py" {
                    format!("{entry}.apis")
                } else {
                    entry.replace("/index.js", "/Apis.js")
                }
            );
        }
        for (surface, symbol, status) in [
            ("com", "ITaskbarList", "safe_complete"),
            ("com", "IXmlReaderUnsafe", "unsafe_companion_only"),
            (
                "win32",
                if lang == "py" {
                    "get_tick_count64"
                } else {
                    "getTickCount64"
                },
                "safe_complete",
            ),
        ] {
            let entry = exports
                .iter()
                .find(|e| e["symbol"] == symbol)
                .unwrap_or_else(|| panic!("Missing {symbol}: {exports:?}"));
            assert_eq!(entry["apiSurface"], surface);
            assert_eq!(entry["status"], status);
            let module = entry["module"].as_str().unwrap();
            let file = if lang == "py" {
                dir.join(format!(
                    "{}.py",
                    module.split_once('.').unwrap().1.replace('.', "/")
                ))
            } else {
                dir.join(module)
            };
            assert!(fs::read_to_string(file).unwrap().contains(symbol));
        }
    }
}

#[test]
fn unsafe_only_uses_its_own_entrypoint_and_report_only_stays_an_error() {
    let Some(winmd) = support::resolve_win32_winmd() else {
        return;
    };
    let tmp = support::TempDir::new("receipt-unsafe");
    for lang in ["js", "py"] {
        let dir = tmp.path().join(format!("unsafe_{lang}"));
        let value = json(
            &generate(&winmd, &dir)
                .args([
                    "--lang",
                    lang,
                    "--json",
                    "--json-verbose",
                    "--class-name",
                    "Windows.Win32.Data.Xml.XmlLite.IXmlReader",
                ])
                .output()
                .unwrap(),
        );
        check_files(&value, &dir);
        assert!(
            value["entrypoints"]["root"]
                .as_str()
                .unwrap()
                .starts_with("com/unsafe/")
        );
        let export = &value["exports"][0];
        assert_eq!(export["symbol"], "IXmlReaderUnsafe");
        if lang == "js" {
            check_com_facades(
                &dir,
                r#"import * as esm from './com/index.mjs';
import * as cjs from './com/index.js';
// @ts-expect-error The safe facade exports no unsafe interfaces.
esm.IXmlReaderUnsafe;
// @ts-expect-error The CommonJS facade is empty too.
cjs.IXmlReaderUnsafe;
"#,
            );
        }
        let subpath = if lang == "py" {
            "com.unsafe"
        } else {
            "com/unsafe"
        };
        assert!(
            value["runtimeContract"]["requiredSubpaths"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s == subpath)
        );
        assert!(export["module"].as_str().unwrap().contains(subpath));
        let report = tmp.path().join(format!("report_{lang}"));
        let manifest = tmp.path().join("report.json");
        let result = generate(&winmd, &report)
            .args([
                "--lang",
                lang,
                "--json",
                "--class-name",
                "Windows.Win32.Media.MediaFoundation.MFASYNCRESULT",
                "--manifest",
            ])
            .arg(&manifest)
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert!(result.stdout.is_empty());
        assert!(report.join("com/unsafe/support.json").is_file());
        assert!(!manifest.exists());
    }
}
