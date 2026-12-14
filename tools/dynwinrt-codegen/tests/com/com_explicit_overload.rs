// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use dynwinrt_codegen::{codegen::com, com_metadata};
use std::{fs, process::Command};

use crate::support;

#[test]
fn ambiguous_native_overloads_expose_exact_callable_slots() {
    let Some(winmd_path) = support::resolve_win32_winmd() else {
        return;
    };
    let winmd = winmd_path.to_str().unwrap();
    for (namespace, interface_name, method_name, camel_name) in [
        (
            "Windows.Win32.Graphics.Direct2D",
            "ID2D1Device1",
            "CreateDeviceContext",
            "createDeviceContext",
        ),
        (
            "Windows.Win32.Graphics.Direct2D",
            "ID2D1Device7",
            "CreateDeviceContext",
            "createDeviceContext",
        ),
        (
            "Windows.Win32.Graphics.DirectWrite",
            "IDWriteFontCollection1",
            "GetFontFamily",
            "getFontFamily",
        ),
        (
            "Windows.Win32.AI.MachineLearning.WinML",
            "IMLOperatorKernelContext",
            "GetOutputTensor",
            "getOutputTensor",
        ),
        (
            "Windows.Win32.Graphics.DirectComposition",
            "IDCompositionDynamicTexture",
            "SetTexture",
            "setTexture",
        ),
    ] {
        let interface = com_metadata::parse_com_interface(winmd, namespace, interface_name)
            .unwrap()
            .unwrap();
        let output = com::generate_com_interface_files(&interface, winmd)
            .unwrap_or_else(|error| panic!("{interface_name}: {error}"));
        let slots = interface
            .raw_methods
            .as_ref()
            .unwrap()
            .iter()
            .filter(|method| method.metadata_name == method_name)
            .map(|method| method.vtable_index)
            .collect::<Vec<_>>();
        assert!(
            slots.len() >= 2,
            "{interface_name} must exercise inherited overloads"
        );
        for slot in slots {
            let name = format!("{camel_name}AtSlot{slot}");
            assert!(
                output.dts.contains(&format!("{name}(")),
                "{interface_name}: missing {name}"
            );
            assert!(
                output.js.contains(&format!("{name}(")),
                "{interface_name}: missing {name}"
            );
            assert!(
                output
                    .js
                    .contains(&format!("_m{interface_name}({slot}).invoke")),
                "{interface_name}: lost slot {slot}"
            );
            assert!(
                output
                    .js
                    .contains(&format!(".addMethodAt({slot}, '{method_name}'")),
                "{interface_name}: registration changed"
            );
        }

        assert!(!output.dts.contains(&format!("    {camel_name}(")));
        assert!(!output.js.contains(&format!("    {camel_name}(")));
    }
}

#[test]
fn generated_explicit_overload_declarations_typecheck() {
    let Some(winmd_path) = support::resolve_win32_winmd() else {
        return;
    };
    let Some(tsc) = support::resolve_tsc() else {
        return;
    };
    let winmd = winmd_path.to_str().unwrap();
    let output = support::TempDir::new("com-overloads");
    let generation = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args([
            "generate",
            "--winmd",
            winmd,
            "--class-name",
            "Windows.Win32.Graphics.Direct2D.ID2D1Device1,Windows.Win32.Graphics.DirectWrite.IDWriteFontCollection1",
            "--output",
        ])
        .arg(output.path())
        .output()
        .expect("run overload codegen");
    assert!(
        generation.status.success(),
        "{}",
        String::from_utf8_lossy(&generation.stderr)
    );
    let device =
        com_metadata::parse_com_interface(winmd, "Windows.Win32.Graphics.Direct2D", "ID2D1Device1")
            .unwrap()
            .unwrap();
    let slots = device
        .raw_methods
        .as_ref()
        .unwrap()
        .iter()
        .filter(|method| method.metadata_name == "CreateDeviceContext")
        .map(|method| method.vtable_index)
        .collect::<Vec<_>>();
    let calls = slots
        .iter()
        .map(|slot| format!("device.createDeviceContextAtSlot{slot}(0);"))
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(
        output.path().join("usage.ts"),
        format!(
            "import type {{ ID2D1Device1 }} from './com/index.js';\n\
                 declare const device: ID2D1Device1;\n{calls}\n\
                 // @ts-expect-error ambiguous unsuffixed overload is intentionally absent\n\
                 device.createDeviceContext(0);\n\
                 // @ts-expect-error the native enum input remains typed\n\
                 device.createDeviceContextAtSlot{}('invalid');\n",
            slots[0]
        ),
    )
    .unwrap();
    support::write_com_runtime_stub(output.path());
    support::run_strict_tsc(&tsc, output.path());
}
