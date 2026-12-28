// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::support;
use std::{fs, path::PathBuf, process::Command};

fn built_runtime() -> Option<PathBuf> {
    let runtime = std::env::var_os("DYNWINRT_JS_PACKAGE")
        .map(PathBuf::from)
        .unwrap_or_else(|| support::repo_root().join("bindings/js"));
    if !runtime.join("dist/winrt.js").is_file() {
        assert!(
            std::env::var_os("DYNWINRT_JS_PACKAGE").is_none()
                && !matches!(
                    std::env::var("DYNWINRT_REQUIRE_JS_RUNTIME").as_deref(),
                    Ok("1" | "true" | "TRUE")
                ),
            "Missing built JS runtime: {}",
            runtime.display()
        );
        eprintln!("Skipping native teardown test: build bindings/js first");
        return None;
    }
    Some(runtime)
}

fn link_runtime(runtime: &std::path::Path, destination: &std::path::Path) {
    let link = Command::new("node")
        .args([
            "-e",
            "require('node:fs').symlinkSync(process.argv[1], process.argv[2], 'junction')",
        ])
        .arg(runtime)
        .arg(destination)
        .output()
        .expect("link built JS runtime");
    assert!(link.status.success(), "runtime link failed: {link:?}");
}

#[test]
fn projected_handles_release_before_apartment_teardown() {
    let Some(runtime) = built_runtime() else {
        return;
    };
    let Some(sdk) = support::resolve_windows_winmd() else {
        return;
    };
    let work = support::TempDir(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("projection-lifetime-{}", std::process::id())),
    );
    let root = work.path();
    fs::create_dir_all(root.join("node_modules/@microsoft")).unwrap();
    link_runtime(&runtime, &root.join("node_modules/@microsoft/dynwinrt"));
    link_runtime(&runtime, &root.join("node_modules/custom-runtime"));
    if let Some(winmd) = support::resolve_win32_winmd() {
        let output = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
            .args([
                "generate",
                "--class-name",
                "Windows.Win32.System.Com.Apis",
                "--winmd",
            ])
            .arg(winmd)
            .arg("--output")
            .arg(root.join("factories"))
            .output()
            .unwrap();
        assert!(output.status.success(), "COM factories: {output:?}");
    }
    fs::write(
        root.join("owners.cjs"),
        include_str!("apartment_owners.cjs"),
    )
    .unwrap();
    fs::copy(
        support::repo_root().join("bindings/js/__test__/fixtures/owner-async.cjs"),
        root.join("owner-async.cjs"),
    )
    .unwrap();
    fs::write(
        root.join("test.cjs"),
        include_str!("projection_lifetime.cjs"),
    )
    .unwrap();
    let callbacks = root.join("Callbacks.winmd");
    fs::write(
        &callbacks,
        super::delegate_root_selection::full_signature_fixture(),
    )
    .unwrap();
    let inputs = format!("{};{}", callbacks.display(), sdk.display());
    let roots = concat!(
        "Tests.Callbacks.IOutputs,Windows.Foundation.Uri,Windows.Foundation.WwwFormUrlDecoder,Windows.Storage.Pickers.FileOpenPicker,",
        "Windows.Foundation.PropertyValue,Windows.Foundation.IPropertyValue,Windows.Foundation.Collections.PropertySet,",
        "Windows.Foundation.Collections.ValueSet,Windows.Foundation.Collections.StringMap,",
        "Windows.Storage.Streams.DataWriter,Windows.Storage.Streams.DataReader,",
        "Windows.Foundation.MemoryBuffer,Windows.Globalization.Calendar"
    );
    for format in ["cjs", "esm"] {
        for kind in ["packaged", "embedded", "raw"] {
            let directory = format!("{format}-{kind}");
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"));
            cmd.args([
                "generate",
                "--module-format",
                format,
                "--class-name",
                roots,
                "--winmd",
            ])
            .arg(&inputs)
            .arg("--output")
            .arg(root.join(&directory));
            if kind == "embedded" {
                cmd.args(["--import-name", "custom-runtime"]);
            } else if kind == "raw" {
                cmd.arg("--raw-object-returns");
            }
            let output = cmd.output().expect("generate projection lifetime fixture");
            assert!(output.status.success(), "codegen failed: {output:?}");
            for mode in ["0", "1"] {
                if kind == "packaged" {
                    for scenario in [
                        "values",
                        "events",
                        "unbox",
                        "containers",
                        "async",
                        "scheduled",
                        "struct",
                        "getters",
                        "array-getters",
                        "guards",
                        "mixed",
                        "com-cache",
                        "com-values",
                        "com-manual",
                        "com-owners",
                        "com-async",
                        "com-mixed",
                        "com-guards",
                        "gc",
                    ] {
                        for host in ["main", "worker"] {
                            let mut node = Command::new("node");
                            if host == "main" || scenario == "gc" {
                                node.arg("--expose-gc");
                            }
                            let result = node
                                .current_dir(root)
                                .args(["owners.cjs", &directory, mode, scenario, host])
                                .output()
                                .unwrap();
                            assert_eq!(
                                result.status.code(),
                                Some(0),
                                "{scenario}({mode}, {directory}, {host}): {result:?}"
                            );
                        }
                    }
                }
                for scenario in [
                    "object",
                    "close",
                    "iterator",
                    "event",
                    "nested",
                    "advance",
                    "nativeAdvance",
                ] {
                    if kind == "raw" && scenario != "object" {
                        continue;
                    }
                    let result = Command::new("node")
                        .current_dir(root)
                        .args(["test.cjs", &directory, mode, scenario])
                        .output()
                        .unwrap();
                    assert_eq!(
                        result.status.code(),
                        Some(0),
                        "{scenario}({mode}, {directory}): {result:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn generated_inputs_and_factories_release_before_apartment_teardown() {
    let Some(runtime) = built_runtime() else {
        return;
    };
    let Some(sdk) = support::resolve_windows_winmd() else {
        return;
    };
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let work = support::TempDir(
        manifest
            .join("target")
            .join(format!("native-teardown-{}", std::process::id())),
    );
    let root = work.path();
    fs::create_dir_all(root.join("node_modules/@microsoft")).unwrap();
    let fixture = manifest.join("tests/fixtures/nullable_collection_inputs.winmd");
    let callbacks = root.join("Callbacks.winmd");
    fs::write(
        &callbacks,
        super::delegate_root_selection::full_signature_fixture(),
    )
    .unwrap();
    let roots = concat!(
        "Tests.IProbe,Windows.Foundation.Collections.StringMap,Windows.Foundation.Uri,",
        "Windows.Web.Http.HttpClient,Windows.Devices.Geolocation.Geopath,Windows.Devices.Geolocation.Geopoint,",
        "Windows.ApplicationModel.Appointments.Appointment,Windows.Foundation.PropertyValue,",
        "Windows.Foundation.WwwFormUrlDecoder,Windows.Foundation.IStringable,Tests.Callbacks.IOutputs,",
        "Windows.Networking.XboxLive.XboxLiveDeviceAddress,Tests.Callbacks.IRead,",
        "Tests.Callbacks.Only,Tests.Callbacks.Both,",
        "Tests.Callbacks.OptionalFactory,Tests.Callbacks.OptionalBatch,Tests.Callbacks.HolderFactory,Tests.Callbacks.IOrder"
    );
    let inputs = format!(
        "{};{};{}",
        fixture.display(),
        callbacks.display(),
        sdk.display()
    );
    for (format, directory) in [("cjs", "generated"), ("esm", "generated-esm")] {
        let output = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
            .args([
                "generate",
                "--module-format",
                format,
                "--class-name",
                roots,
                "--winmd",
                &inputs,
                "--output",
            ])
            .arg(root.join(directory))
            .output()
            .expect("generate native teardown fixture");
        assert!(output.status.success(), "codegen failed: {output:?}");
    }

    link_runtime(&runtime, &root.join("node_modules/@microsoft/dynwinrt"));
    if let Some(tsc) = support::resolve_tsc() {
        for directory in ["generated", "generated-esm"] {
            fs::write(
                root.join(directory).join("consumer.ts"),
                r#"
import { IRead, Only, Both } from './index.js';
declare const only: Only;
declare const both: Both;
const code: number = only.impl.code;
const combined: number | null = both.readOptional(both.impl.code);
declare const reader: IRead;
const result: number | null = reader.readOptional(7);
const size: number = reader.measure(new Uint8Array([1, 2]));
// @ts-expect-error A byte array is required.
reader.measure(1);
"#,
            )
            .unwrap();
        }
        let mut options = support::StrictTscOptions::default();
        support::configure_node_types(&mut options, root, &runtime);
        support::run_strict_tsc_with_options(&tsc, root, &options);
    }
    fs::write(root.join("test.cjs"), include_str!("native_teardown.cjs")).unwrap();
    // Isolate native process teardown: an assertion before exit cannot catch a late crash.
    for mode in ["0", "1"] {
        for format in ["cjs", "esm"] {
            for scenario in [
                "helperShadowing",
                "siblingShadowing",
                "forwardOrder",
                "reverseOutputs",
                "managedFields",
                "asyncField",
            ] {
                let result = Command::new("node")
                    .current_dir(root)
                    .args(["test.cjs", scenario, mode, format])
                    .output()
                    .expect("run callback output teardown child");
                assert_eq!(
                    result.status.code(),
                    Some(0),
                    "{scenario}({mode}, {format}): {result:?}"
                );
            }
        }
        let result = Command::new("node")
            .current_dir(root)
            .args(["test.cjs", "reverseArray", mode])
            .output()
            .expect("run reverse callback teardown child");
        assert_eq!(
            result.status.code(),
            Some(0),
            "reverseArray({mode}): {result:?}"
        );
    }
    for scenario in [
        "stringMap",
        "uri",
        "maps",
        "vector",
        "progress",
        "geopath",
        "appointment",
        "decoderArray",
        "nullableArray",
        "inspectableArray",
    ] {
        let result = Command::new("node")
            .current_dir(root)
            .args(["test.cjs", scenario])
            .output()
            .expect("run native teardown child");
        assert_eq!(result.status.code(), Some(0), "{scenario}: {result:?}");
    }
}
