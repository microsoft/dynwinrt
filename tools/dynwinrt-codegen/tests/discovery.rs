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
