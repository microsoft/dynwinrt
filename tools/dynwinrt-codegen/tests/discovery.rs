// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

mod support;

use serde_json::Value;
use std::path::Path;
use std::process::Command;

fn run(path: &Path, args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(args)
        .arg("--winmd")
        .arg(path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn json(path: &Path, args: &[&str]) -> Value {
    let mut args = args.to_vec();
    args.push("--json");
    serde_json::from_str(&run(path, &args)).unwrap()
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

#[test]
fn discovery_rejects_non_apis_projection_and_ambiguous_exact_names() {
    use windows_metadata::{
        MethodAttributes, MethodImplAttributes, PInvokeAttributes, Signature, Type, TypeAttributes,
        writer,
    };
    let scratch = support::TempDir::new("discovery");
    let path = scratch.path().join("fixture.winmd");
    let mut file = writer::File::new("Test");
    let ns = "Windows.Win32.Test";
    let object = file.TypeRef("System", "Object");
    file.TypeDef(
        ns,
        "Other",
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
    std::fs::write(&path, bytes).unwrap();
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
