// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

mod support;

use serde_json::Value;
use std::path::Path;
use std::process::{Command, Output};

fn invoke(args: &[&str], native: Option<&Path>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"));
    command.args(args).env_remove("DYNWINRT_WIN32_WINMD");
    if let Some(path) = native {
        command.env("DYNWINRT_WIN32_WINMD", path);
    }
    command.output().unwrap()
}

fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn failure(output: Output) -> String {
    assert!(
        !output.status.success() && output.stdout.is_empty(),
        "{output:?}"
    );
    String::from_utf8(output.stderr).unwrap()
}

fn run(path: &Path, args: &[&str]) -> String {
    let mut args = args.to_vec();
    args.extend(["--winmd", path.to_str().unwrap()]);
    success(invoke(&args, None))
}

fn json(path: &Path, args: &[&str]) -> Value {
    let mut args = args.to_vec();
    args.push("--json");
    serde_json::from_str(&run(path, &args)).unwrap()
}

#[test]
fn explicit_discovery_combines_folder_and_files_without_ambient_inputs() {
    let scratch = support::TempDir::new("discovery-folder");
    let dir = scratch.path().to_str().unwrap();
    let missing = scratch.path().join("missing.winmd");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/nullable_collection_inputs.winmd");
    let file = fixture.to_str().unwrap();
    for command in ["search", "inspect"] {
        for (path, diagnostic) in [(file, "not a directory"), (dir, "No .winmd files found")] {
            let err = failure(invoke(&[command, "Tests.IProbe", "--folder", path], None));
            assert!(err.contains(diagnostic), "{err}");
        }
    }
    std::fs::copy(&fixture, scratch.path().join("Probe.WINMD")).unwrap();
    for command in ["search", "inspect"] {
        let explicit = [command, "Tests.IProbe", "--winmd", file];
        assert!(success(invoke(&explicit, Some(&missing))).contains("Tests.IProbe"));
        let args = [command, "Tests.IProbe", "--folder", dir, "--json"];
        assert!(success(invoke(&args, Some(&missing))).contains("Tests.IProbe"));
        let mut invalid = args.to_vec();
        invalid.extend(["--winmd", missing.to_str().unwrap()]);
        assert!(failure(invoke(&invalid, None)).contains("missing.winmd"));
        if let Some(sdk) = support::resolve_windows_winmd() {
            let input = format!(";{};;", sdk.display());
            let args = [
                command,
                "Windows.Foundation.Uri",
                "--folder",
                dir,
                "--winmd",
                &input,
                "--winmd",
                file,
            ];
            assert!(success(invoke(&args, Some(&missing))).contains("Windows.Foundation.Uri"));
        }
    }
}

#[test]
fn discovery_defaults_validate_native_metadata_but_generation_does_not_use_it() {
    let scratch = support::TempDir::new("discovery-defaults");
    let missing = scratch.path().join("missing.winmd");
    // A configured test corpus is not necessarily installed in the SDK search path.
    let installed = Path::new(support::DEFAULT_WINDOWS_WINMD).is_file();
    for kind in ["com", "win32"] {
        let args = ["search", "Probe", "--kind", kind];
        for native in [None, Some(Path::new(""))] {
            let error = failure(invoke(&args, native));
            for hint in ["--winmd", "--folder", "DYNWINRT_WIN32_WINMD"] {
                assert!(error.contains(hint), "{error}");
            }
        }
        assert!(failure(invoke(&args, Some(&missing))).contains("missing.winmd"));
    }
    for args in [
        &["search", "Windows.Foundation.Uri", "--kind", "all"][..],
        &["inspect", "Windows.Foundation.Uri"],
    ] {
        assert!(failure(invoke(args, Some(&missing))).contains("missing.winmd"));
        if installed {
            assert!(success(invoke(args, None)).contains("Windows.Foundation.Uri"));
        }
    }
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/nullable_collection_inputs.winmd");
    let args = ["generate", "--class-name", "Tests.IProbe", "--dry-run"];
    let without = invoke(&args, None);
    assert!(!without.status.success());
    run(&fixture, &args);
    for native in [&fixture, &missing] {
        let result = invoke(&args, Some(native));
        assert_eq!(result.status, without.status);
        assert_eq!(result.stderr, without.stderr);
    }
    if installed {
        let args = ["search", "Windows.Foundation.Uri", "--kind", "winrt"];
        assert!(success(invoke(&args, Some(&missing))).contains("Windows.Foundation.Uri"));
    }
}

#[test]
fn native_discovery_and_census_load_each_canonical_file_once() {
    let Some(native) = support::resolve_win32_winmd() else {
        return;
    };
    let scratch = support::TempDir::new("discovery-alias");
    let folder = scratch.path().join("metadata");
    std::fs::create_dir(&folder).unwrap();
    let relative = "metadata/Windows.Win32.winmd";
    let absolute = scratch.path().join(relative);
    std::fs::copy(native, &absolute).unwrap();
    let file = absolute.to_str().unwrap();
    let query = |args: &[&str]| -> Value {
        let output = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
            .current_dir(scratch.path())
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        serde_json::from_str(&success(output)).unwrap()
    };
    let name = "Windows.Win32.System.Threading.GetCurrentProcess";
    for command in ["search", "inspect"] {
        let control = query(&[command, name, "--winmd", file]);
        let entry = if command == "search" {
            control
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["full_name"] == name)
                .unwrap()
        } else {
            &control
        };
        assert_eq!(entry["status"], "safe-complete");
        assert_eq!(
            query(&[command, name, "--folder", "metadata", "--winmd", file]),
            control
        );
    }
    let control = query(&["win32-census", "--winmd", file]);
    assert_eq!(control["complete_functions"], 9_524);
    assert_eq!(control["eligible_functions"], 18_321);
    for alias in [file, relative] {
        assert_eq!(
            query(&["win32-census", "--winmd", file, "--winmd", alias]),
            control
        );
    }
}

#[test]
fn package_language_defaults_apply_to_discovery_and_com_census() {
    let py = cfg!(feature = "package-py");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/nullable_collection_inputs.winmd");
    let info = json(&fixture, &["inspect", "Tests.IProbe"]);
    assert_eq!(info["lang"], if py { "py" } else { "js" });
    let census = json(&fixture, &["com-census"]);
    if py {
        assert_eq!(census["lang"], "py");
    } else {
        assert!(census.get("lang").is_none());
    }
    let scratch = support::TempDir::new("discovery-default-lang");
    let path = scratch.path().join("fixture.winmd");
    write_discovery_fixture(&path, "Apis");
    let rows = json(&path, &["search", "Windows.Win32.Test.GetCurrentProcessId"]);
    assert_eq!(
        rows[0]["projected_name"],
        if py {
            "get_current_process_id"
        } else {
            "getCurrentProcessId"
        }
    );
}

#[test]
fn native_discovery_defaults_use_the_requested_language() {
    let Some(path) = support::resolve_win32_winmd() else {
        return;
    };
    let api = "Windows.Win32.System.Threading.GetCurrentProcessId";
    for (kind, lang, expected) in [
        ("win32", "py", "get_current_process_id"),
        ("win32", "js", "getCurrentProcessId"),
        ("all", "py", "get_current_process_id"),
    ] {
        let rows: Value = serde_json::from_str(&success(invoke(
            &["search", api, "--kind", kind, "--lang", lang, "--json"],
            Some(&path),
        )))
        .unwrap();
        assert_eq!(rows[0]["projected_name"], expected);
    }
    let com = "Windows.Win32.UI.Shell.ITaskbarList3";
    assert!(success(invoke(&["search", com, "--kind", "com"], Some(&path))).contains(com));
    assert!(success(invoke(&["inspect", com], Some(&path))).contains(com));
    if Path::new(support::DEFAULT_WINDOWS_WINMD).is_file() {
        for command in ["search", "inspect"] {
            assert!(
                success(invoke(&[command, "Windows.Foundation.Uri"], Some(&path)))
                    .contains("Windows.Foundation.Uri")
            );
        }
    }
}

#[test]
fn winrt_search_inspection_and_missing_name() {
    let Some(path) = support::resolve_windows_winmd() else {
        return;
    };
    let rows = json(
        &path,
        &[
            "search",
            "foundATION.uRI",
            "--kind",
            "winrt",
            "--namespace",
            "Windows.Foundation",
            "--limit",
            "1",
        ],
    );
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["full_name"], "Windows.Foundation.Uri");
    assert_eq!(rows[0]["kind"], "class");
    assert_eq!(rows[0]["namespace"], "Windows.Foundation");
    assert!(
        run(&path, &["search", "Windows.Foundation.Uri"])
            .contains("Windows.Foundation.Uri\twinrt\tclass")
    );
    let uri = json(
        &path,
        &["inspect", "Windows.Foundation.Uri", "--lang", "py"],
    );
    let methods = uri["methods"].as_array().unwrap();
    assert!(methods.iter().any(|m| m["kind"] == "constructor"));
    assert!(methods.iter().any(|m| m["projected_name"] == "absolute_uri"
        && m["signature"] == "get_AbsoluteUri() -> String"));
    assert!(
        run(&path, &["inspect", "Windows.Foundation.PropertyType"])
            .contains("UInt8: Windows.Foundation.PropertyType = 1")
    );
    let output = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args([
            "inspect",
            "Windows.Foundation.UriMissing",
            "--json",
            "--winmd",
        ])
        .arg(path)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("not found"));
}

#[test]
fn inspection_names_match_event_and_property_accessors() {
    let Some(path) = support::resolve_windows_winmd() else {
        return;
    };
    for (lang, on, off) in [
        ("js", "onLoggingEnabled", "offLoggingEnabled"),
        ("py", "on_logging_enabled", "off_logging_enabled"),
    ] {
        for (class, expected) in [
            (
                "Windows.Foundation.Diagnostics.LoggingChannel",
                [("add_LoggingEnabled", on), ("remove_LoggingEnabled", off)],
            ),
            (
                "Windows.Storage.Streams.Buffer",
                [("get_Length", "length"), ("put_Length", "length")],
            ),
        ] {
            let details = json(&path, &["inspect", class, "--lang", lang]);
            for (name, projected) in expected {
                let method = details["methods"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|m| m["name"] == name)
                    .unwrap();
                assert_eq!(method["projected_name"], projected, "{lang}: {name}");
            }
        }
    }
}

fn write_discovery_fixture(path: &Path, container: &str) {
    use windows_metadata::{
        MethodAttributes, MethodImplAttributes, PInvokeAttributes, Signature, Type, TypeAttributes,
        writer,
    };
    let mut file = writer::File::new("Test");
    let ns = "Windows.Win32.Test";
    let object = file.TypeRef("System", "Object");
    file.TypeDef(
        ns,
        container,
        writer::TypeDefOrRef::TypeRef(object),
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::Abstract,
    );
    for name in ["GetCurrentProcessId", "Probe"] {
        let method = file.MethodDef(
            name,
            &Signature {
                return_type: Type::U32,
                ..Default::default()
            },
            MethodAttributes::Public,
            MethodImplAttributes::PreserveSig,
        );
        file.ImplMap(
            method,
            PInvokeAttributes::CallConvPlatformapi,
            name,
            "KERNEL32.dll",
        );
    }
    let value = file.TypeRef("System", "ValueType");
    file.TypeDef(
        ns,
        "Probe",
        writer::TypeDefOrRef::TypeRef(value),
        TypeAttributes::Public | TypeAttributes::Sealed,
    );
    // The writer has no MethodAttributes::Static. Locate the two MethodDef
    // rows by their RVA, PreserveSig and Public prefix and set the static bit.
    let mut bytes = file.into_stream();
    let rows = bytes
        .windows(8)
        .enumerate()
        .filter_map(|(i, w)| (w == [0, 0, 0, 0, 0x80, 0, 6, 0]).then_some(i))
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 2);
    for row in rows {
        bytes[row + 6] |= 0x10;
    }
    std::fs::write(path, bytes).unwrap();
}

#[test]
fn discovery_rejects_non_apis_projection_and_ambiguous_exact_names() {
    let scratch = support::TempDir::new("discovery");
    let path = scratch.path().join("fixture.winmd");
    write_discovery_fixture(&path, "Other");
    let name = "Windows.Win32.Test.GetCurrentProcessId";
    let rows = json(&path, &["search", name]);
    assert_eq!(rows[0]["status"], "safe-incomplete");
    for lang in ["js", "py"] {
        let info = json(&path, &["inspect", name, "--lang", lang]);
        assert_eq!(info["status"], "safe-incomplete");
        assert!(
            info["reason"]
                .as_str()
                .unwrap()
                .contains("Apis containers, not Windows.Win32.Test.Other")
        );
        assert_eq!(info["export"], "GetCurrentProcessId");
    }
    let ambiguous = "Windows.Win32.Test.Probe";
    assert_eq!(
        json(&path, &["search", ambiguous])
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let out = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["inspect", ambiguous, "--json", "--winmd"])
        .arg(path)
        .output()
        .unwrap();
    assert!(!out.status.success() && out.stdout.is_empty());
    let error = String::from_utf8_lossy(&out.stderr);
    for fragment in ["Ambiguous", ambiguous, "function", "struct"] {
        assert!(error.contains(fragment), "{error}");
    }
}

#[test]
fn native_discovery_uses_complete_projections_and_reports_blockers() {
    let Some(path) = support::resolve_win32_winmd() else {
        return;
    };
    let rows = json(&path, &["search", "ITaskbarList3", "--kind", "com"]);
    assert_eq!(rows[0]["status"], "safe-complete");
    let class = json(&path, &["inspect", "Windows.Win32.UI.Shell.TaskbarList"]);
    assert_eq!(class["kind"], "coclass");
    assert_eq!(class["clsid"], "56fdf344-fd6d-11d0-958a-006097c9a090");
    assert!(
        class["interfaces"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i == "Windows.Win32.UI.Shell.ITaskbarList3")
    );
    let com = json(
        &path,
        &[
            "inspect",
            "Windows.Win32.System.Com.IAuthenticate",
            "--lang",
            "py",
        ],
    );
    assert_eq!(com["iid"], "79eac9d0-baf9-11ce-8c82-00aa004ba90b");
    assert_eq!(com["status"], "safe-incomplete");
    assert!(com["reason"].as_str().unwrap().contains("pszUsername"));
    let inputs = support::resolve_windows_winmd()
        .map(|windows| format!("{};{}", windows.display(), path.display()))
        .unwrap_or_else(|| path.display().to_string());
    let api = json(
        Path::new(&inputs),
        &[
            "inspect",
            "Windows.Win32.System.Threading.GetCurrentProcessId",
            "--lang",
            "py",
        ],
    );
    assert_eq!(api["export"], "GetCurrentProcessId");
    assert_eq!(api["projected_name"], "get_current_process_id");
    assert_eq!(api["status"], "safe-complete");
    assert!(
        api["dll"]
            .as_str()
            .unwrap()
            .eq_ignore_ascii_case("kernel32.dll")
    );
    let table = run(
        &path,
        &[
            "search",
            "Windows.Win32.UI.Shell.SHAllocShared",
            "--kind",
            "win32",
        ],
    );
    assert!(
        table.contains("safe-incomplete") && table.contains("ownership"),
        "{table}"
    );
}
