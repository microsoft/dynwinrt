// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! End-to-end Rust codegen tests for Wave 8 PR W8-7 Python `*Unsafe`
//! companions, PEP 562 lazy `com/unsafe/__init__.py`, `support.json`
//! (schemaVersion 14), `--no-pyi`, report-only fail-closed persistence,
//! PEP 517 wheel packaging, and strict `mypy --strict` + `pyright` checks.

use crate::common;
use crate::support;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use dynwinrt_codegen::codegen::com;

fn codegen_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
}

fn resolve_win32_winmd() -> Option<PathBuf> {
    if let Some(found) = support::resolve_win32_winmd() {
        return Some(found);
    }
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        let nuget = PathBuf::from(profile)
            .join(".nuget")
            .join("packages")
            .join("Microsoft.Windows.SDK.Win32Metadata.71.0.14-preview")
            .join("Windows.Win32.winmd");
        if nuget.is_file() {
            return Some(nuget);
        }
    }
    None
}

fn stage_python_runtime_stubs(dest: &Path) {
    let py_root = common::python_binding_stubs_dir();
    let src_pkg = py_root.join("python").join("dynwinrt");
    let dst_pkg = dest.join("dynwinrt");
    copy_dir_recursive(&src_pkg, &dst_pkg);
    fs::copy(py_root.join("dynwinrt.pyi"), dst_pkg.join("__init__.pyi"))
        .expect("copy dynwinrt.pyi as dynwinrt/__init__.pyi into staged runtime stub root");
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("create dir");
    for entry in fs::read_dir(src).expect("read dir") {
        let entry = entry.expect("dir entry");
        let name = entry.file_name();
        if name == "__pycache__" || name == ".gitignore" {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst.join(&name);
        if entry.file_type().expect("file type").is_dir() {
            copy_dir_recursive(&src_path, &dst_path);
        } else {
            fs::copy(&src_path, &dst_path).expect("copy file");
        }
    }
}

const REPRESENTATIVE_UNSAFE_TARGETS: &[&str] = &[
    "Windows.Win32.AI.MachineLearning.WinML.IWinMLEvaluationContext",
    "Windows.Win32.System.ClrHosting.IHostMalloc",
    "Windows.Win32.Graphics.Dxgi.IDXGIObject",
    "Windows.Win32.Graphics.DirectWrite.IDWriteFontFace",
    "Windows.Win32.Graphics.Direct2D.ID2D1GdiInteropRenderTarget",
    "Windows.Win32.Graphics.Direct2D.ID2D1HwndRenderTarget",
    "Windows.Win32.Graphics.Direct3D.ID3DBlob",
    "Windows.Win32.Graphics.Imaging.IWICBitmapEncoder",
    "Windows.Win32.NetworkManagement.NetworkPolicyServer.ISdoMachine2",
    "Windows.Win32.Devices.Fax.IStillImageW",
    "Windows.Win32.Data.Xml.XmlLite.IXmlReader",
    "Windows.Win32.System.ComponentServices.ICOMAdminCatalog",
    "Windows.Win32.UI.Shell.IExtractImage",
    "Windows.Win32.System.Com.ITypeInfo",
];

#[test]
fn real_win32_python_unsafe_companions_generate_compile_and_typecheck_strictly() {
    let Some(winmd) = resolve_win32_winmd() else {
        return;
    };
    let tmp = support::TempDir::new("py-com-unsafe-real-win32");
    let out_dir = tmp.path().join("generated");
    let stubs_dir = tmp.path().join("runtime_stubs");
    stage_python_runtime_stubs(&stubs_dir);

    // Include one safe interface (`IMalloc`) alongside all representative unsafe
    // interfaces to verify strict isolation between `com/__init__.py` and
    // `com/unsafe/__init__.py`, plus `as_type=IMalloc` static typing!
    let mut targets = vec!["Windows.Win32.System.Com.IMalloc"];
    targets.extend_from_slice(REPRESENTATIVE_UNSAFE_TARGETS);
    let target_list = targets.join(",");

    let output = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--class-name",
            &target_list,
            "--lang",
            "py",
            "--output",
            out_dir.to_str().unwrap(),
        ])
        .output()
        .expect("invoke dynwinrt-codegen");
    assert!(
        output.status.success(),
        "Failed generating Python COM unsafe suite:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let com_dir = out_dir.join("com");
    let unsafe_dir = com_dir.join("unsafe");

    // 1. Manifest version matches W8-3's version 2 safe-Python manifest contract.
    let manifest: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(com_dir.join(".dynwinrt-com-py-manifest.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(manifest["version"], 2);

    // 2. Strict package isolation: `com/__init__.{py,pyi}` NEVER exports `*Unsafe` or `unsafe`.
    let safe_init_py = fs::read_to_string(com_dir.join("__init__.py")).unwrap();
    let safe_init_pyi = fs::read_to_string(com_dir.join("__init__.pyi")).unwrap();
    assert!(safe_init_py.contains("\"IMalloc\""));
    assert!(!safe_init_py.contains("Unsafe"));
    assert!(!safe_init_py.contains("\"unsafe\""));
    assert!(!safe_init_pyi.contains("Unsafe"));
    assert!(!safe_init_pyi.contains("\"unsafe\""));

    // 3. `com/unsafe/__init__.py` follows PEP 562 & mypy --strict invariants.
    let unsafe_init_py = fs::read_to_string(unsafe_dir.join("__init__.py")).unwrap();
    assert!(unsafe_init_py.contains("import builtins as _builtins"));
    assert!(unsafe_init_py.contains("import typing as _typing"));
    assert!(unsafe_init_py.contains("if _typing.TYPE_CHECKING:"));
    assert!(unsafe_init_py.contains("else:\n    def __getattr__(name: str) -> object:"));
    assert!(
        !unsafe_init_py.contains("from typing import TYPE_CHECKING as"),
        "must never alias TYPE_CHECKING directly"
    );
    for sym in com::PY_UNSAFE_RUNTIME_PUBLIC_EXPORTS {
        assert!(
            unsafe_init_py.contains(&format!("\"{sym}\"")),
            "com/unsafe/__init__.py missing runtime export {sym}"
        );
    }
    for expected_class in [
        "IWinMLEvaluationContextUnsafe",
        "IHostMallocUnsafe",
        "IDXGIObjectUnsafe",
        "IDWriteFontFaceUnsafe",
        "ID2D1GdiInteropRenderTargetUnsafe",
        "ID2D1HwndRenderTargetUnsafe",
        "ID3DBlobUnsafe",
        "IWICBitmapEncoderUnsafe",
        "ISdoMachine2Unsafe",
        "IStillImageWUnsafe",
        "IXmlReaderUnsafe",
        "ICOMAdminCatalogUnsafe",
        "IExtractImageUnsafe",
        "ITypeInfoUnsafe",
    ] {
        assert!(
            unsafe_init_py.contains(&format!("\"{expected_class}\"")),
            "com/unsafe/__init__.py missing {expected_class}"
        );
    }

    // 4. `com/unsafe/support.json` uses UNSAFE_SUPPORT_SCHEMA_VERSION (14, matching JS) with exact allowedModes.
    let support: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(unsafe_dir.join("support.json")).unwrap())
            .unwrap();
    assert_eq!(support["schemaVersion"], com::UNSAFE_SUPPORT_SCHEMA_VERSION);
    assert_eq!(support["schemaVersion"], 14);
    let interfaces = support["interfaces"].as_array().expect("interfaces array");
    assert_eq!(interfaces.len(), REPRESENTATIVE_UNSAFE_TARGETS.len());

    let find_method = |iface_name: &str, method_name: &str| -> serde_json::Value {
        let iface = interfaces
            .iter()
            .find(|i| i["interfaceName"] == iface_name)
            .unwrap_or_else(|| panic!("missing interface {iface_name} in support.json"));
        iface["methods"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["name"] == method_name)
            .cloned()
            .unwrap_or_else(|| panic!("missing method {iface_name}::{method_name}"))
    };

    // Verify zero unmodeled raw fallback (both v14 unmodeledManualContract and legacy UnsafeRawCall)
    // across all generated methods and exact allowedModes.
    for iface in interfaces {
        for method in iface["methods"].as_array().unwrap() {
            for req in method["strategyRequirements"].as_array().unwrap() {
                assert_ne!(
                    req["strategy"], "unmodeledManualContract",
                    "unexpected unmodeledManualContract in {}::{}",
                    iface["interfaceName"], method["name"]
                );
                assert_ne!(
                    req["strategy"], "UnsafeRawCall",
                    "unexpected legacy UnsafeRawCall in {}::{}",
                    iface["interfaceName"], method["name"]
                );
            }
        }
    }
    assert_eq!(
        find_method("Windows.Win32.Data.Xml.XmlLite.IXmlReader", "GetValue")["strategyRequirements"]
            [0]["allowedModes"],
        serde_json::json!(["borrowed", "raw"])
    );
    assert_eq!(
        find_method(
            "Windows.Win32.Graphics.Direct2D.ID2D1GdiInteropRenderTarget",
            "GetDC"
        )["strategyRequirements"][0]["allowedModes"],
        serde_json::json!(["borrowed", "raw"])
    );
    assert_eq!(
        find_method("Windows.Win32.UI.Shell.IExtractImage", "Extract")["strategyRequirements"][0]["allowedModes"],
        serde_json::json!(["DeleteObject", "borrowed", "raw"])
    );
    assert_eq!(
        find_method(
            "Windows.Win32.Graphics.Direct3D.ID3DBlob",
            "GetBufferPointer"
        )["strategyRequirements"][0]["allowedModes"],
        serde_json::json!(["borrowed", "raw"])
    );
    assert_eq!(
        find_method(
            "Windows.Win32.System.ComponentServices.ICOMAdminCatalog",
            "QueryApplicationFile"
        )["strategyRequirements"][0]["allowedModes"],
        serde_json::json!(["safe_array", "borrowed", "raw"])
    );

    // 5. Verify IStillImageW CountConst=128 fixed-length buffer check is emitted.
    let still_image_py =
        fs::read_to_string(unsafe_dir.join("windows/win32/devices/fax/i_still_image_w_unsafe.py"))
            .unwrap();
    assert!(
        still_image_py
            .contains("prepare_buffer(device_name, \"pwszDeviceName\", \"out\", False, 128,"),
        "expected CountConst=128 fixed buffer enforcement in IStillImageWUnsafe:\n{still_image_py}"
    );

    // 6. Verify py_compile succeeds across the entire com/ tree (including com/unsafe/).
    let python = common::resolve_python();
    let compile = Command::new(&python)
        .args(["-m", "compileall", "-q", com_dir.to_str().unwrap()])
        .output()
        .expect("run python -m compileall");
    assert!(
        compile.status.success(),
        "py_compile failed:\n{}\n{}",
        String::from_utf8_lossy(&compile.stdout),
        String::from_utf8_lossy(&compile.stderr)
    );

    // 7. Strict mypy --strict + pyright checks with positive AND negative consumer cases.
    let positive_file = tmp.path().join("unsafe_consumer_positive.py");
    fs::write(
        &positive_file,
        r#"from __future__ import annotations

from dynwinrt import WinGUID
from dynwinrt.com import DynComOwnedHandle
from dynwinrt.com.abi import DynComValue
from dynwinrt.com.unsafe import (
    DynComRawMemory,
    DynComRawOwnedComPointer,
    DynComRawPointer,
)
from com import IMalloc
from com.unsafe import (
    DynComUnsafeError,
    DynComUnsafeExceptionGroup,
    HandleOutput,
    ICOMAdminCatalogUnsafe,
    ID2D1GdiInteropRenderTargetUnsafe,
    ID2D1HwndRenderTargetUnsafe,
    ID3DBlobUnsafe,
    IDWriteFontFaceUnsafe,
    IDXGIObjectUnsafe,
    IExtractImageUnsafe,
    IHostMallocUnsafe,
    ISdoMachine2Unsafe,
    IStillImageWUnsafe,
    IWICBitmapEncoderUnsafe,
    IWinMLEvaluationContextUnsafe,
    IXmlReaderUnsafe,
    InterfaceReplacement,
    PointerOutput,
    UnsafeFailedHandle,
    UnsafeInterfaceReplacementResult,
    UnsafeOwnedMemoryView,
    UnsafeOwnedPointer,
)


def check_positive(
    raw: DynComValue,
    mem: DynComRawMemory,
    ptr: DynComRawPointer,
    owner: DynComRawOwnedComPointer,
    owner2: DynComRawOwnedComPointer,
    iid: WinGUID,
) -> None:
    with IWinMLEvaluationContextUnsafe.from_value(raw) as ctx:
        _raw_v: DynComValue = ctx.raw_value
        _sup = ctx.support
        ctx.bind_value(mem)
        p_raw: DynComRawPointer = ctx.get_value_by_name(mem, ownership="raw")
        p_owned: UnsafeOwnedPointer = ctx.get_value_by_name(mem, ownership="co_task_mem")
        with p_owned.view(64, 8) as owned_view:
            _ov: UnsafeOwnedMemoryView = owned_view
            _ov_sub: UnsafeOwnedMemoryView = owned_view.slice(0, 16, 8)
            _ov_bytes: bytes = owned_view.read_bytes(0, 16)
            ctx.bind_value(owned_view)
            _ = (_ov, _ov_sub, _ov_bytes)
        p_opt: UnsafeOwnedPointer | None = ctx.get_value_by_name(
            mem, ownership="co_task_mem", nullable=True
        )
        _ = (_raw_v, _sup, p_raw, p_owned, p_opt)

    with IHostMallocUnsafe.from_value(raw) as hm:
        blk: DynComRawPointer = hm.alloc(64, 0, ownership="raw")
        hm.free(blk)
        hm.free(ptr)

    with IDXGIObjectUnsafe.from_value(raw) as dxgi:
        projected: IMalloc = dxgi.get_parent(mem, ownership="com", as_type=IMalloc)
        maybe_proj: IMalloc | None = dxgi.get_parent(
            mem, ownership="com", as_type=IMalloc, nullable=True
        )
        raw_com: DynComValue = dxgi.get_parent(mem, ownership="com", iid=iid)
        _ = (projected, maybe_proj, raw_com)

    with IDWriteFontFaceUnsafe.from_value(raw) as ff:
        res = ff.try_get_font_table(
            0,
            mem,
            mem,
            table_data=PointerOutput.borrowed(),
            table_context=PointerOutput.raw(),
        )
        td: DynComRawPointer = res.table_data
        tc: DynComRawPointer = res.table_context
        td2, tc2 = res
        _ = (td, tc, td2, tc2)

    with ID2D1GdiInteropRenderTargetUnsafe.from_value(raw) as gdi:
        dc: DynComRawPointer = gdi.get_dc(0, cleanup="borrowed")
        _ = dc

    with ID2D1HwndRenderTargetUnsafe.from_value(raw) as hwnd_rt:
        h: DynComRawPointer = hwnd_rt.get_hwnd(cleanup="borrowed")
        _ = h

    with ID3DBlobUnsafe.from_value(raw) as blob:
        bp: DynComRawPointer = blob.get_buffer_pointer(ownership="borrowed")
        bsz: int = blob.get_buffer_size()
        _ = (bp, bsz)

    with IWICBitmapEncoderUnsafe.from_value(raw) as enc:
        with enc.create_new_frame(
            mem, InterfaceReplacement(owner, mode="preserves_old")
        ) as rep:
            _prev: DynComRawOwnedComPointer | None = rep.previous
            _curr: DynComRawOwnedComPointer | None = rep.current
            _ = (_prev, _curr)

    with ISdoMachine2Unsafe.from_value(raw) as sdo:
        sdo_res = sdo.sync_config_against_templates(
            "svc",
            InterfaceReplacement(owner, mode="preserves_old"),
            InterfaceReplacement(owner2, mode="unchanged"),
            0,
        )
        r1: UnsafeInterfaceReplacementResult = sdo_res.config_root
        r2: UnsafeInterfaceReplacementResult = sdo_res.templates_root
        _ = (r1, r2)

    with IStillImageWUnsafe.from_value(raw) as sti:
        sti.get_sti_launch_information(mem, mem, mem)
        sti.get_sti_launch_information(mem, None, mem)

    with IXmlReaderUnsafe.from_value(raw) as reader:
        val_ptr: DynComRawPointer = reader.get_value(mem, ownership="borrowed")
        val_ptr2: DynComRawPointer = reader.get_value(None, ownership="raw")
        _ = (val_ptr, val_ptr2)

    with ICOMAdminCatalogUnsafe.from_value(raw) as cat:
        sa: UnsafeOwnedPointer = cat.query_application_file(
            "app.msi", mem, mem, mem, mem, ownership="safe_array"
        )
        _ = sa

    with IExtractImageUnsafe.from_value(raw) as ext:
        bmp: DynComOwnedHandle = ext.extract(cleanup="DeleteObject")
        bmp_raw: DynComRawPointer = ext.extract(cleanup="borrowed")
        _ = (bmp, bmp_raw)

    _ho: HandleOutput[DynComOwnedHandle] = HandleOutput.owned("CloseHandle")
    try:
        raise DynComUnsafeError(0, "fail", None, -2147467259)
    except DynComUnsafeError as exc:
        _outs = exc.unsafe_outputs
        for item in _outs:
            _addr: int = item.address
            _is_null: bool = item.is_null
            _claimed: bool = item.claimed
            _taken: DynComRawPointer = item.take()
            _ = (_addr, _is_null, _claimed, _taken)
        for fh in exc.failed_handles:
            _fh_param: str = fh.parameter
            _fh_val: int = fh.value
            _fh_claimed: bool = fh.claimed
            _fh_handle: DynComOwnedHandle = fh.take()
            _ = (_fh_param, _fh_val, _fh_claimed, _fh_handle)
    try:
        raise DynComUnsafeExceptionGroup(
            "fail", [RuntimeError("a")], unsafe_outputs=(), failed_handles=()
        )
    except DynComUnsafeExceptionGroup as eg:
        _eg_outs = eg.unsafe_outputs
        _eg_handles: tuple[UnsafeFailedHandle, ...] = eg.failed_handles
        _ = (_eg_outs, _eg_handles)
    _ = _ho
"#,
    )
    .expect("write positive consumer");

    let negative_mypy = tmp.path().join("unsafe_consumer_negative_mypy.py");
    fs::write(
        &negative_mypy,
        r#"from __future__ import annotations

from dynwinrt.com.unsafe import DynComRawMemory, DynComRawPointer
from com.unsafe import (
    ID2D1GdiInteropRenderTargetUnsafe,
    ID3DBlobUnsafe,
    IStillImageWUnsafe,
    IXmlReaderUnsafe,
    UnsafeFailedHandle,
    UnsafeFailureOutput,
)


def check_negative(
    reader: IXmlReaderUnsafe,
    gdi: ID2D1GdiInteropRenderTargetUnsafe,
    blob: ID3DBlobUnsafe,
    sti: IStillImageWUnsafe,
    mem: DynComRawMemory,
    ptr: DynComRawPointer,
    fail_out: UnsafeFailureOutput,
) -> None:
    reader.get_value(mem, ownership="co_task_mem")  # type: ignore[call-overload]
    gdi.get_dc(0, cleanup="DeleteDC")  # type: ignore[call-overload]
    blob.get_buffer_pointer(ownership="borrowed", slot=mem)  # type: ignore[call-overload]
    sti.get_sti_launch_information(ptr, mem, mem)  # type: ignore[arg-type]
    ID3DBlobUnsafe()  # type: ignore[call-arg]
    UnsafeFailedHandle()  # type: ignore[call-arg]
    _ = fail_out.pointer  # type: ignore[attr-defined]
"#,
    )
    .expect("write mypy negative consumer");

    let negative_pyright = tmp.path().join("unsafe_consumer_negative_pyright.py");
    fs::write(
        &negative_pyright,
        r#"from __future__ import annotations

from dynwinrt.com.unsafe import DynComRawMemory, DynComRawPointer
from com.unsafe import (
    ID2D1GdiInteropRenderTargetUnsafe,
    ID3DBlobUnsafe,
    IStillImageWUnsafe,
    IXmlReaderUnsafe,
    UnsafeFailedHandle,
    UnsafeFailureOutput,
)


def check_negative(
    reader: IXmlReaderUnsafe,
    gdi: ID2D1GdiInteropRenderTargetUnsafe,
    blob: ID3DBlobUnsafe,
    sti: IStillImageWUnsafe,
    mem: DynComRawMemory,
    ptr: DynComRawPointer,
    fail_out: UnsafeFailureOutput,
) -> None:
    reader.get_value(mem, ownership="co_task_mem")  # pyright: ignore[reportArgumentType]
    gdi.get_dc(0, cleanup="DeleteDC")  # pyright: ignore[reportArgumentType]
    blob.get_buffer_pointer(ownership="borrowed", slot=mem)  # pyright: ignore[reportCallIssue]
    sti.get_sti_launch_information(ptr, mem, mem)  # pyright: ignore[reportArgumentType]
    ID3DBlobUnsafe()  # pyright: ignore[reportCallIssue]
    UnsafeFailedHandle()  # pyright: ignore[reportCallIssue]
    fail_out.pointer  # pyright: ignore[reportAttributeAccessIssue, reportUnknownMemberType]
"#,
    )
    .expect("write pyright negative consumer");

    let mypy_path = std::env::join_paths([&out_dir, &stubs_dir]).unwrap();
    if let Some(mypy_python) = common::resolve_mypy() {
        let result = Command::new(&mypy_python)
            .env("MYPYPATH", &mypy_path)
            .args([
                "-m",
                "mypy",
                "--strict",
                "--warn-unused-ignores",
                "--no-incremental",
                "--cache-dir",
                tmp.path().join("mypy_cache").to_str().unwrap(),
                out_dir.join("com").to_str().unwrap(),
                positive_file.to_str().unwrap(),
                negative_mypy.to_str().unwrap(),
            ])
            .output()
            .expect("run mypy --strict");
        assert!(
            result.status.success(),
            "mypy --strict failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }

    if let Some(pyright) = common::resolve_pyright() {
        let cfg = tmp.path().join("pyrightconfig.json");
        fs::write(
            &cfg,
            serde_json::json!({
                "extraPaths": [out_dir, stubs_dir],
                "typeCheckingMode": "strict",
                "reportUnnecessaryTypeIgnoreComment": true,
            })
            .to_string(),
        )
        .expect("write pyrightconfig.json");
        let result = Command::new(&pyright)
            .args([
                "-p",
                cfg.to_str().unwrap(),
                out_dir.join("com").to_str().unwrap(),
                positive_file.to_str().unwrap(),
                negative_pyright.to_str().unwrap(),
            ])
            .output()
            .expect("run pyright");
        assert!(
            result.status.success(),
            "pyright strict failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }
}

#[test]
fn report_only_stale_cleanup_no_pyi_and_emit_wheel_include_unsafe_and_support_json() {
    let Some(winmd) = resolve_win32_winmd() else {
        return;
    };
    let tmp = support::TempDir::new("py-com-unsafe-lifecycle");

    // 1. Report-only --dry-run creates nothing and returns non-zero.
    let dry_dir = tmp.path().join("report_dry");
    let dry = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--namespace",
            "Windows.Win32.Media.MediaFoundation",
            "--class-name",
            "MFASYNCRESULT",
            "--lang",
            "py",
            "--dry-run",
            "--output",
            dry_dir.to_str().unwrap(),
        ])
        .output()
        .expect("report-only dry-run");
    assert!(!dry.status.success());
    assert!(!dry_dir.exists());
    let dry_stdout = String::from_utf8_lossy(&dry.stdout);
    assert!(dry_stdout.contains("[dry-run] Report-only MFASYNCRESULTUnsafe"));

    // 2. Single-target report-only persists support.json and cleans stale callable files.
    let report_dir = tmp.path().join("report_commit");
    let report = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--namespace",
            "Windows.Win32.Media.MediaFoundation",
            "--class-name",
            "MFASYNCRESULT",
            "--lang",
            "py",
            "--output",
            report_dir.to_str().unwrap(),
        ])
        .output()
        .expect("report-only commit");
    assert!(!report.status.success());
    let unsafe_dir = report_dir.join("com").join("unsafe");
    assert!(unsafe_dir.join("support.json").is_file());

    // Incremental addition of a callable unsafe interface merges support.json cleanly.
    let add_blob = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--namespace",
            "Windows.Win32.Graphics.Direct3D",
            "--class-name",
            "ID3DBlob",
            "--lang",
            "py",
            "--output",
            report_dir.to_str().unwrap(),
        ])
        .output()
        .expect("incremental ID3DBlob");
    assert!(
        add_blob.status.success(),
        "incremental ID3DBlob failed:\n{}",
        String::from_utf8_lossy(&add_blob.stderr)
    );
    let merged: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(unsafe_dir.join("support.json")).unwrap())
            .unwrap();
    let merged_names: BTreeSet<&str> = merged["interfaces"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["interfaceName"].as_str().unwrap())
        .collect();
    assert_eq!(
        merged_names,
        BTreeSet::from([
            "Windows.Win32.Graphics.Direct3D.ID3DBlob",
            "Windows.Win32.Media.MediaFoundation.MFASYNCRESULT",
        ])
    );

    // Simulate a stale callable file owned by MFASYNCRESULT and verify re-running
    // report-only removes it while retaining ID3DBlobUnsafe and merged support.json.
    let manifest_path = report_dir.join("com/.dynwinrt-com-py-manifest.json");
    let mut manifest: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
    let stale_rel = "unsafe/windows/win32/media/media_foundation/mfasyn_cresult_unsafe.py";
    manifest["roots"]["Windows.Win32.Media.MediaFoundation.MFASYNCRESULT"] =
        serde_json::json!([stale_rel]);
    fs::write(
        &manifest_path,
        format!("{}\n", serde_json::to_string_pretty(&manifest).unwrap()),
    )
    .unwrap();
    let stale_path = report_dir.join("com").join(stale_rel);
    fs::create_dir_all(stale_path.parent().unwrap()).unwrap();
    fs::write(
        &stale_path,
        "# Generated by dynwinrt-codegen — do not edit\nraise RuntimeError('stale')\n",
    )
    .unwrap();
    let rerun = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--namespace",
            "Windows.Win32.Media.MediaFoundation",
            "--class-name",
            "MFASYNCRESULT",
            "--lang",
            "py",
            "--output",
            report_dir.to_str().unwrap(),
        ])
        .output()
        .expect("re-run report-only");
    assert!(!rerun.status.success());
    assert!(
        !stale_path.exists(),
        "stale callable file must be removed when root becomes report-only"
    );
    assert!(
        unsafe_dir
            .join("windows/win32/graphics/direct3_d/id3_d_blob_unsafe.py")
            .is_file()
    );

    // 3. Batch mode with a report-only interface fails closed with zero output created.
    let batch_dir = tmp.path().join("batch_fail");
    let batch = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--class-name",
            "Windows.Win32.Graphics.Direct3D.ID3DBlob,Windows.Win32.Media.MediaFoundation.MFASYNCRESULT",
            "--lang",
            "py",
            "--output",
            batch_dir.to_str().unwrap(),
        ])
        .output()
        .expect("batch report-only");
    assert!(!batch.status.success());
    assert!(
        !batch_dir.exists(),
        "batch containing report-only interface must fail closed without creating output"
    );

    // 4. --emit-wheel includes com/unsafe/support.json and com/unsafe/**/*.py(.pyi)
    //    in RECORD, and --no-pyi removes com/unsafe/**/*.pyi cleanly!
    let wheel_dir = tmp.path().join("wheel_pkg");
    let emit = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--class-name",
            "Windows.Win32.System.Com.IMalloc,Windows.Win32.Graphics.Direct3D.ID3DBlob",
            "--lang",
            "py",
            "--emit-wheel",
            "--output",
            wheel_dir.to_str().unwrap(),
        ])
        .output()
        .expect("emit wheel");
    assert!(
        emit.status.success(),
        "emit wheel failed:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );

    let python = common::resolve_python();
    let expected_schema = com::UNSAFE_SUPPORT_SCHEMA_VERSION.to_string();
    let wheel_check = Command::new(&python)
        .args([
            "-c",
            r#"
import glob, json, sys, zipfile
root = sys.argv[1]
expected_schema = int(sys.argv[2])
wheels = glob.glob(f"{root}/dist/*.whl")
assert len(wheels) == 1, wheels
with zipfile.ZipFile(wheels[0]) as zf:
    names = set(zf.namelist())
    pkg = "wheel_pkg"
    for req in (
        f"{pkg}/__init__.py",
        f"{pkg}/com/__init__.py",
        f"{pkg}/com/py.typed",
        f"{pkg}/com/unsafe/__init__.py",
        f"{pkg}/com/unsafe/__init__.pyi",
        f"{pkg}/com/unsafe/_runtime.py",
        f"{pkg}/com/unsafe/_runtime.pyi",
        f"{pkg}/com/unsafe/support.json",
        f"{pkg}/com/unsafe/windows/win32/graphics/direct3_d/id3_d_blob_unsafe.py",
        f"{pkg}/com/unsafe/windows/win32/graphics/direct3_d/id3_d_blob_unsafe.pyi",
    ):
        assert req in names, f"missing {req} in wheel: {sorted(names)}"
    assert not any(".dynwinrt-com-py-manifest.json" in n for n in names)
    rec_name = [n for n in names if n.endswith(".dist-info/RECORD")][0]
    record = zf.read(rec_name).decode()
    assert f"{pkg}/com/unsafe/support.json" in record
    support = json.loads(zf.read(f"{pkg}/com/unsafe/support.json").decode())
    assert support["schemaVersion"] == expected_schema
print("wheel-ok")
"#,
            wheel_dir.to_str().unwrap(),
            &expected_schema,
        ])
        .output()
        .expect("inspect wheel zip");
    assert!(
        wheel_check.status.success(),
        "wheel verification failed:\n{}\n{}",
        String::from_utf8_lossy(&wheel_check.stdout),
        String::from_utf8_lossy(&wheel_check.stderr)
    );

    // Now re-run with --no-pyi into the same directory and verify EVERY .pyi under
    // both `com/` and `com/unsafe/` (and `com/py.typed`) is removed!
    let no_pyi = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--class-name",
            "Windows.Win32.System.Com.IMalloc,Windows.Win32.Graphics.Direct3D.ID3DBlob",
            "--lang",
            "py",
            "--no-pyi",
            "--output",
            wheel_dir.to_str().unwrap(),
        ])
        .output()
        .expect("run --no-pyi");
    assert!(
        no_pyi.status.success(),
        "--no-pyi failed:\n{}",
        String::from_utf8_lossy(&no_pyi.stderr)
    );
    assert!(!wheel_dir.join("com/py.typed").exists());
    assert!(!wheel_dir.join("com/unsafe/__init__.pyi").exists());
    assert!(!wheel_dir.join("com/unsafe/_runtime.pyi").exists());
    assert!(
        !wheel_dir
            .join("com/unsafe/windows/win32/graphics/direct3_d/id3_d_blob_unsafe.pyi")
            .exists()
    );
    assert!(
        wheel_dir
            .join("com/unsafe/windows/win32/graphics/direct3_d/id3_d_blob_unsafe.py")
            .is_file()
    );
}
