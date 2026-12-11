// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! End-to-end tests for Python Safe Classic COM codegen (`--lang py`):
//! - Real `Windows.Win32.winmd` interface & coclass generation
//! - Transactional `.dynwinrt-com-py-manifest.json` incremental / `--no-pyi` / `--dry-run` behavior
//! - Fail-closed rejection of unsupported interfaces (`*Unsafe` not yet available in Python),
//!   native audio completion (Phase 3), and flat Win32 exports for `--lang py`
//! - `py_compile`, `mypy --strict`, and `pyright` strict verification against
//!   `bindings/py/python` stubs (W7-1/W7-2 surface)
//! - Optional live Windows COM smoke test when a compiled `dynwinrt` wheel is available

mod common;
mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use dynwinrt_codegen::codegen::com;
use dynwinrt_codegen::com_metadata;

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

/// Stage a self-contained copy of `bindings/py/python/dynwinrt` +
/// `bindings/py/dynwinrt.pyi` (placed as `dynwinrt/dynwinrt.pyi`) in `dest`
/// so `mypy --strict` and `pyright` resolve the exact W7-1/W7-2 stubs without
/// touching `bindings/py/` or requiring a prebuilt wheel.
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

#[test]
fn real_win32_interfaces_and_coclass_generate_valid_python_and_compile() {
    let Some(winmd) = resolve_win32_winmd() else {
        return;
    };
    let tmp = support::TempDir::new("py-com-real-win32");
    let out_dir = tmp.path().join("generated");

    let w7_1_2_targets = [
        ("Windows.Win32.UI.Shell", "TaskbarList"),
        ("Windows.Win32.UI.Shell", "IShellLinkW"),
        ("Windows.Win32.System.Com", "IPersistFile"),
        ("Windows.Win32.System.Com", "IMalloc"),
        ("Windows.Win32.System.Com", "IClassFactory"),
        ("Windows.Win32.System.Com", "IErrorInfo"),
        ("Windows.Win32.System.Com", "ISequentialStream"),
        ("Windows.Win32.UI.Shell", "IDataTransferManagerInterop"),
        (
            "Windows.Win32.System.WinRT",
            "ISystemMediaTransportControlsInterop",
        ),
        ("Windows.Win32.UI.Shell", "IInitializeWithWindow"),
    ];
    let w7_3_cyclic_targets = [
        ("Windows.Win32.System.Com", "IStream"),
        ("Windows.Win32.System.Com", "IDispatch"),
        ("Windows.Win32.System.Com", "IEnumString"),
        ("Windows.Win32.System.Com", "IEnumUnknown"),
    ];

    for (ns, name) in w7_1_2_targets.iter().chain(w7_3_cyclic_targets.iter()) {
        let output = Command::new(codegen_bin())
            .args([
                "generate",
                "--winmd",
                winmd.to_str().unwrap(),
                "--namespace",
                ns,
                "--class-name",
                name,
                "--lang",
                "py",
                "--output",
                out_dir.to_str().unwrap(),
            ])
            .output()
            .expect("invoke dynwinrt-codegen");
        assert!(
            output.status.success(),
            "Failed generating {ns}.{name}:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let com_dir = out_dir.join("com");
    assert!(com_dir.join("py.typed").is_file());
    assert!(com_dir.join(".dynwinrt-com-py-manifest.json").is_file());
    assert!(com_dir.join("__init__.py").is_file());
    assert!(com_dir.join("__init__.pyi").is_file());
    assert!(com_dir.join("_com_runtime.py").is_file());
    assert!(com_dir.join("_com_runtime.pyi").is_file());
    assert!(
        !out_dir.join("package.json").exists(),
        "Python COM must not emit Node package.json"
    );

    // Verify canonical snake_case package layout and key semantics.
    let taskbar_py = fs::read_to_string(com_dir.join("windows/win32/ui/shell/taskbar_list.py"))
        .expect("taskbar_list.py");
    assert!(taskbar_py.contains("class TaskbarList(ITaskbarList4):"));
    assert!(
        taskbar_py.contains("co_create_instance(CLSID_TaskbarList, IID_ITaskbarList4, clsctx)")
    );
    assert!(taskbar_py.contains("def as_interface("));
    assert!(taskbar_py.contains("def try_as("));
    assert!(taskbar_py.contains("def supports("));

    let taskbar3_pyi =
        fs::read_to_string(com_dir.join("windows/win32/ui/shell/i_taskbar_list3.pyi"))
            .expect("i_taskbar_list3.pyi");
    assert!(taskbar3_pyi.contains("def set_progress_value("));
    assert!(taskbar3_pyi.contains("def set_progress_state("));
    assert!(taskbar3_pyi.contains("TBPFLAG"));

    let tbpflag_py =
        fs::read_to_string(com_dir.join("windows/win32/ui/shell/tbpflag.py")).expect("tbpflag.py");
    assert!(tbpflag_py.contains("class TBPFLAG(IntFlag, boundary=KEEP):"));

    let interop_py = fs::read_to_string(
        com_dir.join("windows/win32/ui/shell/i_data_transfer_manager_interop.py"),
    )
    .expect("i_data_transfer_manager_interop.py");
    assert!(interop_py.contains("def create(cls) -> Self:"));
    assert!(interop_py.contains("def get_for_window("));
    assert!(interop_py.contains("take_winrt_and_release"));

    let persist_pyi =
        fs::read_to_string(com_dir.join("windows/win32/system/com/i_persist_file.pyi"))
            .expect("i_persist_file.pyi");
    assert!(persist_pyi.contains("def is_dirty(self) -> int: ..."));
    assert!(persist_pyi.contains("def get_cur_file(self) -> tuple[int, str]: ..."));

    let dispatch_pyi = fs::read_to_string(com_dir.join("windows/win32/system/com/i_dispatch.pyi"))
        .expect("i_dispatch.pyi");
    assert!(dispatch_pyi.contains("def get_ids_of_names("));
    assert!(
        !dispatch_pyi.contains("DynComExcepInfo"),
        "unused DynComExcepInfo must not be imported in IDispatch.pyi:\n{dispatch_pyi}"
    );

    // Every emitted .py file must pass Python py_compile.
    let python = common::resolve_python();
    let compile = Command::new(&python)
        .args(["-m", "compileall", "-q", com_dir.to_str().unwrap()])
        .output()
        .expect("run python -m compileall");
    assert!(
        compile.status.success(),
        "py_compile failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&compile.stdout),
        String::from_utf8_lossy(&compile.stderr)
    );
}

#[test]
fn real_win32_w7_1_2_package_passes_mypy_strict_and_pyright_strict() {
    let Some(winmd) = resolve_win32_winmd() else {
        return;
    };
    let tmp = support::TempDir::new("py-com-typecheck");
    let out_dir = tmp.path().join("generated");
    let stubs_dir = tmp.path().join("runtime_stubs");
    stage_python_runtime_stubs(&stubs_dir);

    let targets = [
        ("Windows.Win32.UI.Shell", "TaskbarList"),
        ("Windows.Win32.UI.Shell", "IShellLinkW"),
        ("Windows.Win32.System.Com", "IPersistFile"),
        ("Windows.Win32.System.Com", "IMalloc"),
        ("Windows.Win32.System.Com", "IClassFactory"),
        ("Windows.Win32.System.Com", "IErrorInfo"),
        ("Windows.Win32.System.Com", "ISequentialStream"),
        ("Windows.Win32.UI.Shell", "IDataTransferManagerInterop"),
        (
            "Windows.Win32.System.WinRT",
            "ISystemMediaTransportControlsInterop",
        ),
        ("Windows.Win32.UI.Shell", "IInitializeWithWindow"),
        ("Windows.Win32.System.Com", "IEnumString"),
        ("Windows.Win32.System.Com", "IEnumUnknown"),
    ];

    for (ns, name) in targets {
        let output = Command::new(codegen_bin())
            .args([
                "generate",
                "--winmd",
                winmd.to_str().unwrap(),
                "--namespace",
                ns,
                "--class-name",
                name,
                "--lang",
                "py",
                "--output",
                out_dir.to_str().unwrap(),
            ])
            .output()
            .expect("invoke dynwinrt-codegen");
        assert!(
            output.status.success(),
            "Failed generating {ns}.{name}:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    // Positive & negative consumer checks exercising generated APIs strictly.
    let positive_file = tmp.path().join("consumer_positive.py");
    fs::write(
        &positive_file,
        r#"from __future__ import annotations

from dynwinrt import DynWinRTValue, WinGUID
from dynwinrt.com import CLSCTX_INPROC_SERVER, DynComAllocation
from dynwinrt.com.unsafe import DynComValue
from com import (
    IClassFactory,
    IDataTransferManagerInterop,
    IEnumString,
    IErrorInfo,
    IInitializeWithWindow,
    IMalloc,
    IPersistFile,
    ISequentialStream,
    IShellLinkW,
    ISystemMediaTransportControlsInterop,
    ITaskbarList3,
    TBPFLAG,
    TaskbarList,
    create_rect,
    create_rect_array,
    create_win32_find_dataw,
)
from com.windows.win32.ui.shell import ITaskbarList4


class _IndexCount:
    def __index__(self) -> int:
        return 3


def check_positive(
    raw: DynComValue,
    stream: ISequentialStream,
    persist: IPersistFile,
    malloc: IMalloc,
    factory: IClassFactory,
    err_info: IErrorInfo,
    enum_str: IEnumString,
    init_win: IInitializeWithWindow,
) -> None:
    with TaskbarList(CLSCTX_INPROC_SERVER) as tb:
        tb.hr_init()
        tb.set_progress_value(1, 50, 100)
        tb.set_progress_state(1, TBPFLAG.TBPF_NORMAL | TBPFLAG.TBPF_PAUSED)
        rect = create_rect()
        rects = create_rect_array(_IndexCount())
        tb.set_thumbnail_clip(1, rect)
        tb.set_thumbnail_clip(1, None)
        as3: ITaskbarList3 = tb.as_interface(ITaskbarList3)
        maybe4: ITaskbarList4 | None = tb.try_as(ITaskbarList4)
        ok: bool = tb.supports(ITaskbarList3)
        _ = (rects, as3, maybe4, ok)

    with IShellLinkW.from_value(raw) as link:
        link.set_description("hello")
        desc: str = link.get_description()
        fd = create_win32_find_dataw()
        path, out_fd = link.get_path(260, fd, 0)
        path2, out_fd2 = link.get_path(260, None, 0)
        _ = (desc, path, out_fd, path2, out_fd2)

    dirty: int = persist.is_dirty()
    hr_cur, cur_file = persist.get_cur_file()
    _ = (dirty, hr_cur, cur_file)

    alloc: DynComAllocation | None = malloc.alloc(64)
    if alloc is not None:
        sz: int = malloc.get_size(alloc)
        did: int = malloc.did_alloc(alloc)
        grown = malloc.realloc(alloc, 128)
        malloc.free(grown)
        _ = (sz, did)
    malloc.heap_minimize()

    created: DynComValue = factory.create_instance(None, IShellLinkW.IID)
    factory.lock_server(True)
    _ = created

    guid: WinGUID = err_info.get_guid()
    src: str = err_info.get_source()
    _ = (guid, src)

    hr_w, written = stream.write(b"abc")
    hr_r, data = stream.read(16)
    _ = (hr_w, written, hr_r, data)

    items: list[str] = enum_str.next(4)
    init_win.initialize(1234)
    _ = items

    with IDataTransferManagerInterop.create() as dtm:
        mgr: DynWinRTValue = dtm.get_for_window(1234)
        _ = mgr
    with ISystemMediaTransportControlsInterop.create() as smtc:
        ctrl: DynWinRTValue = smtc.get_for_window(1234)
        _ = ctrl
"#,
    )
    .expect("write positive consumer");

    let negative_mypy = tmp.path().join("consumer_negative_mypy.py");
    fs::write(
        &negative_mypy,
        r#"from __future__ import annotations

from com import IInitializeWithWindow, ISequentialStream, IShellLinkW, TaskbarList


def check_negative(
    tb: TaskbarList,
    link: IShellLinkW,
    stream: ISequentialStream,
    init_win: IInitializeWithWindow,
) -> None:
    tb.set_progress_value("not_hwnd", 1, 2)  # type: ignore[arg-type]
    link.set_description(123)  # type: ignore[arg-type]
    stream.read("not_int")  # type: ignore[arg-type]
    init_win.initialize(None)  # type: ignore[arg-type]
"#,
    )
    .expect("write mypy negative consumer");

    let negative_pyright = tmp.path().join("consumer_negative_pyright.py");
    fs::write(
        &negative_pyright,
        r#"from __future__ import annotations

from com import IInitializeWithWindow, ISequentialStream, IShellLinkW, TaskbarList


def check_negative(
    tb: TaskbarList,
    link: IShellLinkW,
    stream: ISequentialStream,
    init_win: IInitializeWithWindow,
) -> None:
    tb.set_progress_value("not_hwnd", 1, 2)  # pyright: ignore[reportArgumentType]
    link.set_description(123)  # pyright: ignore[reportArgumentType]
    stream.read("not_int")  # pyright: ignore[reportArgumentType]
    init_win.initialize(None)  # pyright: ignore[reportArgumentType]
"#,
    )
    .expect("write pyright negative consumer");

    let mypy_path = std::env::join_paths([&out_dir, &stubs_dir]).unwrap();
    if let Some(python) = common::resolve_mypy() {
        let result = Command::new(&python)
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
fn cli_supports_no_pyi_and_dry_run_and_rejects_unsupported_python_com_targets() {
    let Some(winmd) = resolve_win32_winmd() else {
        return;
    };
    let tmp = support::TempDir::new("py-com-cli-flags");

    // 1. --dry-run writes nothing to disk.
    let dry_out = tmp.path().join("dry");
    let dry = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--namespace",
            "Windows.Win32.System.Com",
            "--class-name",
            "IMalloc",
            "--lang",
            "py",
            "--dry-run",
            "--output",
            dry_out.to_str().unwrap(),
        ])
        .output()
        .expect("run dry-run");
    assert!(
        dry.status.success(),
        "dry-run failed: {}",
        String::from_utf8_lossy(&dry.stderr)
    );
    assert!(
        !dry_out.exists(),
        "--dry-run must not create output directory"
    );

    // 2. --no-pyi omits .pyi stubs and py.typed, and cleans prior stubs on re-run.
    let out = tmp.path().join("no_pyi");
    let with_pyi = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--namespace",
            "Windows.Win32.System.Com",
            "--class-name",
            "IMalloc",
            "--lang",
            "py",
            "--output",
            out.to_str().unwrap(),
        ])
        .output()
        .expect("run with pyi");
    assert!(with_pyi.status.success());
    assert!(out.join("com/py.typed").is_file());
    assert!(
        out.join("com/windows/win32/system/com/i_malloc.pyi")
            .is_file()
    );

    let no_pyi = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--namespace",
            "Windows.Win32.System.Com",
            "--class-name",
            "IMalloc",
            "--lang",
            "py",
            "--no-pyi",
            "--output",
            out.to_str().unwrap(),
        ])
        .output()
        .expect("run with --no-pyi");
    assert!(
        no_pyi.status.success(),
        "--no-pyi failed: {}",
        String::from_utf8_lossy(&no_pyi.stderr)
    );
    assert!(!out.join("com/py.typed").exists());
    assert!(
        !out.join("com/windows/win32/system/com/i_malloc.pyi")
            .exists()
    );
    assert!(
        out.join("com/windows/win32/system/com/i_malloc.py")
            .is_file()
    );

    // 3. Unsupported safe interface (ITypeInfo) fails closed without falling back to *Unsafe.
    let fail_out = tmp.path().join("unsupported");
    let unsupported = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--namespace",
            "Windows.Win32.System.Com",
            "--class-name",
            "ITypeInfo",
            "--lang",
            "py",
            "--output",
            fail_out.to_str().unwrap(),
        ])
        .output()
        .expect("run unsupported interface");
    assert!(!unsupported.status.success());
    let stderr = String::from_utf8_lossy(&unsupported.stderr);
    assert!(
        stderr.contains("*Unsafe") && stderr.contains("ITypeInfo"),
        "expected clear fail-closed message for ITypeInfo:\n{stderr}"
    );
    assert!(
        !fail_out.exists(),
        "failed batch must not leave partial output"
    );

    // 4. Flat Win32 stays rejected for --lang py.
    let flat_out = tmp.path().join("flat");
    let flat = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--namespace",
            "Windows.Win32.System.SystemInformation",
            "--lang",
            "py",
            "--output",
            flat_out.to_str().unwrap(),
        ])
        .output()
        .expect("run flat win32 with --lang py");
    assert!(!flat.status.success());
    let flat_err = String::from_utf8_lossy(&flat.stderr);
    assert!(
        flat_err.contains("flat Win32"),
        "expected flat Win32 rejection:\n{flat_err}"
    );
}

#[test]
fn real_win32_overloaded_interface_projects_deterministically_for_python() {
    let Some(winmd) = resolve_win32_winmd() else {
        return;
    };
    let session = com_metadata::ComMetadataSession::open(winmd.to_str().unwrap())
        .expect("open Win32 metadata session");
    // ID2D1Device1 has known overloaded CreateDeviceContext methods in Win32Metadata.
    let meta = com_metadata::parse_com_interface_with_com_session(
        &session,
        "Windows.Win32.Graphics.Direct2D",
        "ID2D1Device1",
    )
    .expect("parse ID2D1Device1");
    let output =
        com::generate_py_com_interface_files_with_session(&meta, winmd.to_str().unwrap(), &session)
            .expect("generate Python ID2D1Device1");
    assert!(
        output.py.contains("create_device_context_at_slot_"),
        "expected deterministic slot-disambiguated overloads:\n{}",
        output.py
    );
    assert!(
        !output.py.contains("def create_device_context(self"),
        "ambiguous unsuffixed overload must not be emitted:\n{}",
        output.py
    );
}

#[test]
fn live_windows_com_smoke_test_when_runtime_wheel_is_installed() {
    let Some(winmd) = resolve_win32_winmd() else {
        return;
    };
    let python = common::resolve_python();
    let probe = Command::new(&python)
        .args(["-c", "import dynwinrt.com, dynwinrt.com.unsafe"])
        .output();
    if !matches!(probe, Ok(out) if out.status.success()) {
        eprintln!(
            "Skipping live Python COM smoke test: dynwinrt.com not installed under {}",
            python.display()
        );
        return;
    }

    let tmp = support::TempDir::new("py-com-live-smoke");
    let out_dir = tmp.path().join("generated");
    for (ns, name) in [
        ("Windows.Win32.UI.Shell", "TaskbarList"),
        ("Windows.Win32.UI.Shell", "IShellLinkW"),
        ("Windows.Win32.System.Com", "IPersistFile"),
        ("Windows.Win32.System.Com", "IMalloc"),
        ("Windows.Win32.System.Com", "IClassFactory"),
        ("Windows.Win32.System.Com", "IErrorInfo"),
        ("Windows.Win32.System.Com", "ISequentialStream"),
        ("Windows.Win32.System.Com", "IEnumString"),
        ("Windows.Win32.UI.Shell", "IDataTransferManagerInterop"),
        (
            "Windows.Win32.System.WinRT",
            "ISystemMediaTransportControlsInterop",
        ),
    ] {
        let output = Command::new(codegen_bin())
            .args([
                "generate",
                "--winmd",
                winmd.to_str().unwrap(),
                "--namespace",
                ns,
                "--class-name",
                name,
                "--lang",
                "py",
                "--output",
                out_dir.to_str().unwrap(),
            ])
            .output()
            .expect("invoke dynwinrt-codegen");
        assert!(
            output.status.success(),
            "Failed generating {ns}.{name}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let script = tmp.path().join("live_smoke.py");
    fs::write(
        &script,
        r#"import ctypes, os, sys, tempfile
from pathlib import Path

sys.path.insert(0, os.environ["DYNWINRT_GEN_OUT"])

from dynwinrt.com import COINIT_APARTMENTTHREADED, ComApartment, from_capsule, project_as
from dynwinrt.com.unsafe import (
    DynComInterface,
    DynComMethodSig,
    DynComType,
    DynComValue,
    co_create_instance,
    co_get_class_object,
    co_get_malloc,
    create_error_info,
)
from com import (
    IClassFactory,
    IDataTransferManagerInterop,
    IEnumString,
    IErrorInfo,
    IMalloc,
    IPersistFile,
    ISequentialStream,
    IShellLinkW,
    ISystemMediaTransportControlsInterop,
    ITaskbarList,
    ITaskbarList3,
    SHOW_WINDOW_CMD,
    TaskbarList,
    create_rect_array,
    create_win32_find_dataw,
)

class _IndexOnly:
    def __init__(self, n: int) -> None:
        self._n = n
    def __index__(self) -> int:
        return self._n

with create_rect_array(_IndexOnly(3)) as rects:
    assert len(rects) == 3
try:
    create_rect_array(True)
    raise AssertionError("bool must be rejected by create_rect_array")
except TypeError:
    pass

CLSID_SHELL_LINK = "00021401-0000-0000-C000-000000000046"
CLSID_ACLIST_ISF = "03C036F1-A186-11D0-824A-00AA005B4383"
IID_ISTREAM = "0000000C-0000-0000-C000-000000000046"

with ComApartment(COINIT_APARTMENTTHREADED):
    with TaskbarList() as tb:
        assert tb.supports(ITaskbarList3) is True
        assert tb.supports(ITaskbarList) is True
        assert tb.supports(IShellLinkW) is False
        assert tb.try_as(IShellLinkW) is None
        with tb.as_interface(ITaskbarList3) as tb3:
            assert isinstance(tb3, ITaskbarList3)

    with tempfile.TemporaryDirectory() as td:
        target = Path(td) / "smoke.txt"
        payload = b"hello python com!"
        target.write_bytes(payload)
        raw_link = co_create_instance(CLSID_SHELL_LINK, IShellLinkW.IID)
        with IShellLinkW.from_value(raw_link) as link:
            raw_link.release()
            link.set_description("W7-4 Smoke")
            assert link.get_description() == "W7-4 Smoke"
            link.set_hotkey(0x0241)
            assert link.get_hotkey() == 0x0241
            link.set_show_cmd(SHOW_WINDOW_CMD.SW_SHOWMAXIMIZED)
            assert link.get_show_cmd() == SHOW_WINDOW_CMD.SW_SHOWMAXIMIZED
            link.set_path(str(target))
            with create_win32_find_dataw() as fd:
                got_path, out_fd = link.get_path(260, fd, 0)
                assert Path(got_path).resolve() == target.resolve()
                assert out_fd is not None and out_fd["nFileSizeLow"] == len(payload)
                out_fd.release()
            got_path2, out_fd2 = link.get_path(260, None, 0)
            assert Path(got_path2).resolve() == target.resolve()
            assert out_fd2 is None
            with project_as(link, IPersistFile) as pf:
                assert pf.get_class_id().to_string().upper() == CLSID_SHELL_LINK
                assert pf.is_dirty() in (0, 1)

    raw_cf = co_get_class_object(CLSID_SHELL_LINK, IClassFactory.IID)
    with IClassFactory.from_value(raw_cf) as cf:
        raw_cf.release()
        created = cf.create_instance(None, IShellLinkW.IID)
        with IShellLinkW.from_value(created) as link2:
            created.release()
            link2.set_description("via cf")
            assert link2.get_description() == "via cf"

    raw_malloc = co_get_malloc()
    with IMalloc.from_value(raw_malloc) as malloc:
        raw_malloc.release()
        alloc = malloc.alloc(64)
        assert alloc is not None
        assert malloc.get_size(alloc) >= 64
        assert malloc.did_alloc(alloc) == 1
        alloc.write_bytes(b"dynwinrt", offset=0)
        grown = malloc.realloc(alloc, 128)
        assert grown is not None and alloc.is_released
        assert grown.read_bytes(8) == b"dynwinrt"
        malloc.free(grown)
        assert grown.is_released
        malloc.free(None)
        malloc.heap_minimize()

    raw_ei = create_error_info()
    with IErrorInfo.from_value(raw_ei) as ei:
        raw_ei.release()
        assert ei.get_source() == ""
        assert ei.get_help_context() == 0

    ole32 = ctypes.WinDLL("ole32")
    ole32.CreateStreamOnHGlobal.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.POINTER(ctypes.c_void_p)]
    ole32.CreateStreamOnHGlobal.restype = ctypes.c_long
    raw_stm = ctypes.c_void_p()
    assert ole32.CreateStreamOnHGlobal(None, 1, ctypes.byref(raw_stm)) == 0
    new_cap = ctypes.pythonapi.PyCapsule_New
    new_cap.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_void_p]
    new_cap.restype = ctypes.py_object
    cap = new_cap(raw_stm.value, b"ole32.IStream", None)
    istream_seek = DynComInterface.register_iunknown("IStream_Seek", IID_ISTREAM).add_method_at(
        5,
        "Seek",
        DynComMethodSig().add_in(DynComType.i64()).add_in(DynComType.u32()).add_out(DynComType.u64()),
    )
    with from_capsule(cap, name="ole32.IStream", adopt=True) as stm:
        with ISequentialStream.from_value(stm) as seq:
            hr_w, written = seq.write(b"stream roundtrip")
            assert hr_w == 0 and written == 16
            istream_seek.method(5).invoke(stm, [DynComValue.from_i64(0), DynComValue.from_u32(0)])
            hr_r, data = seq.read(64)
            assert hr_r in (0, 1) and data == b"stream roundtrip"

    raw_enum = co_create_instance(CLSID_ACLIST_ISF, IEnumString.IID)
    with IEnumString.from_value(raw_enum) as enum_str:
        raw_enum.release()
        enum_str.reset()
        items = enum_str.next(4)
        assert isinstance(items, list) and all(isinstance(s, str) for s in items)

    with IDataTransferManagerInterop.create() as dtm:
        assert isinstance(dtm, IDataTransferManagerInterop)
    with ISystemMediaTransportControlsInterop.create() as smtc:
        assert isinstance(smtc, ISystemMediaTransportControlsInterop)
"#,
    )
    .expect("write live smoke script");

    let run = Command::new(&python)
        .env("DYNWINRT_GEN_OUT", &out_dir)
        .arg(&script)
        .output()
        .expect("run live smoke script");
    assert!(
        run.status.success(),
        "live Windows COM smoke test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
}

#[test]
fn hand_written_files_and_py_typed_are_never_overwritten_or_deleted() {
    let Some(winmd) = resolve_win32_winmd() else {
        return;
    };
    let tmp = support::TempDir::new("py-com-ownership");

    // 1. Pre-existing hand-written module file under com/ must fail closed with zero partial writes.
    let case_module = tmp.path().join("case_module");
    let target_mod = case_module.join("com/windows/win32/system/com/i_sequential_stream.py");
    fs::create_dir_all(target_mod.parent().unwrap()).unwrap();
    let user_mod_src = "# hand-written user module\nUSER_SENTINEL = 1\n";
    fs::write(&target_mod, user_mod_src).unwrap();
    let run_mod = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--namespace",
            "Windows.Win32.System.Com",
            "--class-name",
            "ISequentialStream",
            "--lang",
            "py",
            "--output",
            case_module.to_str().unwrap(),
        ])
        .output()
        .expect("invoke dynwinrt-codegen");
    assert!(!run_mod.status.success());
    let mod_err = String::from_utf8_lossy(&run_mod.stderr);
    assert!(
        mod_err.contains("Refusing to overwrite non-generated Python COM file"),
        "unexpected stderr:\n{mod_err}"
    );
    assert_eq!(fs::read_to_string(&target_mod).unwrap(), user_mod_src);
    assert!(
        !case_module
            .join("com/.dynwinrt-com-py-manifest.json")
            .exists()
    );

    // 2. Pre-existing hand-written com/__init__.py must fail closed and stay untouched.
    let case_root_init = tmp.path().join("case_root_init");
    let root_init = case_root_init.join("com/__init__.py");
    fs::create_dir_all(root_init.parent().unwrap()).unwrap();
    let user_init_src = "# custom com package init\nCUSTOM = True\n";
    fs::write(&root_init, user_init_src).unwrap();
    let run_root_init = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--namespace",
            "Windows.Win32.System.Com",
            "--class-name",
            "ISequentialStream",
            "--lang",
            "py",
            "--output",
            case_root_init.to_str().unwrap(),
        ])
        .output()
        .expect("invoke dynwinrt-codegen");
    assert!(!run_root_init.status.success());
    let init_err = String::from_utf8_lossy(&run_root_init.stderr);
    assert!(
        init_err.contains("Refusing to overwrite non-generated Python COM file"),
        "unexpected stderr:\n{init_err}"
    );
    assert_eq!(fs::read_to_string(&root_init).unwrap(), user_init_src);

    // 3. Pre-existing hand-written nested __init__.py must fail closed and stay untouched.
    let case_nested_init = tmp.path().join("case_nested_init");
    let nested_init = case_nested_init.join("com/windows/win32/__init__.py");
    fs::create_dir_all(nested_init.parent().unwrap()).unwrap();
    fs::write(&nested_init, user_init_src).unwrap();
    let run_nested_init = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--namespace",
            "Windows.Win32.System.Com",
            "--class-name",
            "ISequentialStream",
            "--lang",
            "py",
            "--output",
            case_nested_init.to_str().unwrap(),
        ])
        .output()
        .expect("invoke dynwinrt-codegen");
    assert!(!run_nested_init.status.success());
    assert_eq!(fs::read_to_string(&nested_init).unwrap(), user_init_src);
    assert!(
        !case_nested_init
            .join("com/.dynwinrt-com-py-manifest.json")
            .exists()
    );

    // 4. Pre-existing hand-written com/py.typed must NEVER be overwritten (--pyi) or deleted (--no-pyi).
    let case_py_typed = tmp.path().join("case_py_typed");
    let py_typed = case_py_typed.join("com/py.typed");
    fs::create_dir_all(py_typed.parent().unwrap()).unwrap();
    fs::write(&py_typed, "partial\n").unwrap();

    let run_pyi = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--namespace",
            "Windows.Win32.System.Com",
            "--class-name",
            "ISequentialStream",
            "--lang",
            "py",
            "--output",
            case_py_typed.to_str().unwrap(),
        ])
        .output()
        .expect("invoke dynwinrt-codegen --pyi");
    assert!(!run_pyi.status.success());
    let py_typed_err = String::from_utf8_lossy(&run_pyi.stderr);
    assert!(
        py_typed_err.contains("Refusing to overwrite existing non-generated"),
        "unexpected stderr:\n{py_typed_err}"
    );
    assert_eq!(fs::read_to_string(&py_typed).unwrap(), "partial\n");
    assert!(
        !case_py_typed
            .join("com/.dynwinrt-com-py-manifest.json")
            .exists()
    );

    let run_no_pyi = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--namespace",
            "Windows.Win32.System.Com",
            "--class-name",
            "ISequentialStream",
            "--lang",
            "py",
            "--no-pyi",
            "--output",
            case_py_typed.to_str().unwrap(),
        ])
        .output()
        .expect("invoke dynwinrt-codegen --no-pyi");
    assert!(
        run_no_pyi.status.success(),
        "--no-pyi should preserve unowned py.typed and succeed: {}",
        String::from_utf8_lossy(&run_no_pyi.stderr)
    );
    assert_eq!(
        fs::read_to_string(&py_typed).unwrap(),
        "partial\n",
        "--no-pyi must NOT delete pre-existing user py.typed"
    );
}

#[test]
fn no_pyi_mode_switching_keeps_manifest_consistent_and_enforces_typed_invariant() {
    let Some(winmd) = resolve_win32_winmd() else {
        return;
    };
    let tmp = support::TempDir::new("py-com-no-pyi-switch");
    let out = tmp.path().join("gen");

    // Pass 1: Generate ISequentialStream + IStream in typed mode.
    for name in ["ISequentialStream", "IStream"] {
        let res = Command::new(codegen_bin())
            .args([
                "generate",
                "--winmd",
                winmd.to_str().unwrap(),
                "--namespace",
                "Windows.Win32.System.Com",
                "--class-name",
                name,
                "--lang",
                "py",
                "--output",
                out.to_str().unwrap(),
            ])
            .output()
            .expect("pass 1 generate");
        assert!(
            res.status.success(),
            "Pass 1 {name} failed:\n{}",
            String::from_utf8_lossy(&res.stderr)
        );
    }
    assert!(out.join("com/py.typed").is_file());
    assert!(out.join("com/_com_runtime.pyi").is_file());
    assert!(
        out.join("com/windows/win32/system/com/i_stream.pyi")
            .is_file()
    );

    // Pass 2: Switch to --no-pyi on ISequentialStream alone.
    let pass2 = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--namespace",
            "Windows.Win32.System.Com",
            "--class-name",
            "ISequentialStream",
            "--lang",
            "py",
            "--no-pyi",
            "--output",
            out.to_str().unwrap(),
        ])
        .output()
        .expect("pass 2 --no-pyi");
    assert!(
        pass2.status.success(),
        "Pass 2 --no-pyi failed:\n{}",
        String::from_utf8_lossy(&pass2.stderr)
    );
    assert!(!out.join("com/py.typed").exists());
    assert!(!out.join("com/_com_runtime.pyi").exists());
    assert!(
        !out.join("com/windows/win32/system/com/i_stream.pyi")
            .exists()
    );
    assert!(
        out.join("com/windows/win32/system/com/i_stream.py")
            .is_file()
    );

    let manifest_after_pass2: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(out.join("com/.dynwinrt-com-py-manifest.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(manifest_after_pass2["pyi"], false);
    assert_eq!(manifest_after_pass2["owns_py_typed"], false);
    let istream_files = manifest_after_pass2["roots"]["Windows.Win32.System.Com.IStream"]
        .as_array()
        .unwrap();
    assert!(
        istream_files
            .iter()
            .all(|v| !v.as_str().unwrap().ends_with(".pyi")),
        "retained IStream must not hold stranded .pyi entries after --no-pyi: {istream_files:?}"
    );

    // Pass 3a: Running typed incremental ISequentialStream while retained IStream lacks .pyi
    // must fail closed cleanly with an actionable diagnostic (NOT missing _com_runtime.pyi).
    let pass3_partial = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--namespace",
            "Windows.Win32.System.Com",
            "--class-name",
            "ISequentialStream",
            "--lang",
            "py",
            "--output",
            out.to_str().unwrap(),
        ])
        .output()
        .expect("pass 3a partial typed");
    assert!(!pass3_partial.status.success());
    let err3a = String::from_utf8_lossy(&pass3_partial.stderr);
    assert!(
        err3a.contains("Typed incremental Python COM generation requires retained .pyi modules")
            && err3a.contains("Windows.Win32.System.Com.IStream"),
        "expected actionable typed-incremental error:\n{err3a}"
    );
    assert!(
        !out.join("com/py.typed").exists(),
        "failed pass 3a must leave Pass 2 untouched"
    );

    // Pass 3b: Regenerating both roots together in typed mode via --spec restores full .pyi cleanly.
    let spec_path = tmp.path().join("restore_typed.json");
    fs::write(
        &spec_path,
        serde_json::json!({
            "version": 1,
            "classes": [
                "Windows.Win32.System.Com.ISequentialStream",
                "Windows.Win32.System.Com.IStream"
            ]
        })
        .to_string(),
    )
    .unwrap();
    let pass3_full = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--spec",
            spec_path.to_str().unwrap(),
            "--lang",
            "py",
            "--output",
            out.to_str().unwrap(),
        ])
        .output()
        .expect("pass 3b full typed restore");
    assert!(
        pass3_full.status.success(),
        "Pass 3b typed restore failed:\n{}",
        String::from_utf8_lossy(&pass3_full.stderr)
    );
    assert!(out.join("com/py.typed").is_file());
    assert!(out.join("com/_com_runtime.pyi").is_file());
    assert!(
        out.join("com/windows/win32/system/com/i_stream.pyi")
            .is_file()
    );
    assert!(
        out.join("com/windows/win32/system/com/i_sequential_stream.pyi")
            .is_file()
    );

    // Single-root round-trip: --pyi -> --no-pyi -> --pyi succeeds cleanly all 3 passes.
    let single_out = tmp.path().join("single");
    for extra in [&[][..], &["--no-pyi"][..], &[][..]] {
        let mut cmd = Command::new(codegen_bin());
        cmd.args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--namespace",
            "Windows.Win32.System.Com",
            "--class-name",
            "IMalloc",
            "--lang",
            "py",
            "--output",
            single_out.to_str().unwrap(),
        ]);
        cmd.args(extra);
        let res = cmd.output().expect("single-root pass");
        assert!(
            res.status.success(),
            "single-root pass {:?} failed:\n{}",
            extra,
            String::from_utf8_lossy(&res.stderr)
        );
    }
    assert!(single_out.join("com/py.typed").is_file());
    assert!(
        single_out
            .join("com/windows/win32/system/com/i_malloc.pyi")
            .is_file()
    );
}

#[test]
fn overload_pyi_stubs_enforce_positional_only_and_supports_index_under_mypy_and_pyright() {
    let tmp = support::TempDir::new("py-com-overload-typing");
    let out_dir = tmp.path().join("generated");
    let stubs_dir = tmp.path().join("runtime_stubs");
    stage_python_runtime_stubs(&stubs_dir);

    let pkg = out_dir.join("com/tests");
    fs::create_dir_all(&pkg).unwrap();
    fs::write(out_dir.join("com/__init__.py"), "").unwrap();
    fs::write(out_dir.join("com/__init__.pyi"), "").unwrap();
    fs::write(out_dir.join("com/py.typed"), "").unwrap();
    fs::write(pkg.join("__init__.py"), "").unwrap();
    fs::write(pkg.join("__init__.pyi"), "").unwrap();

    // Verify a generated positional-only overload stub with Bool before SupportsIndex.
    fs::write(
        pkg.join("i_bool_int.pyi"),
        r#"# Generated by dynwinrt-codegen — do not edit
from __future__ import annotations

from typing import SupportsIndex, overload

class IBoolInt:
    @overload
    def set_value(self, value: bool, /) -> None: ...
    @overload
    def set_value(self, value: SupportsIndex, /) -> None: ...
"#,
    )
    .unwrap();

    let positive = tmp.path().join("overload_pos.py");
    fs::write(
        &positive,
        r#"from __future__ import annotations

from com.tests.i_bool_int import IBoolInt


class IndexOnly:
    def __index__(self) -> int:
        return 7


def check(obj: IBoolInt) -> None:
    obj.set_value(True)
    obj.set_value(1)
    obj.set_value(IndexOnly())
"#,
    )
    .unwrap();

    let negative_mypy = tmp.path().join("overload_neg_mypy.py");
    fs::write(
        &negative_mypy,
        r#"from __future__ import annotations

from com.tests.i_bool_int import IBoolInt


def check_bad(obj: IBoolInt) -> None:
    obj.set_value(value=1)  # type: ignore[call-overload]
"#,
    )
    .unwrap();

    let negative_pyright = tmp.path().join("overload_neg_pyright.py");
    fs::write(
        &negative_pyright,
        r#"from __future__ import annotations

from com.tests.i_bool_int import IBoolInt


def check_bad(obj: IBoolInt) -> None:
    obj.set_value(value=1)  # pyright: ignore[reportCallIssue]
"#,
    )
    .unwrap();

    let mypy_path = std::env::join_paths([&out_dir, &stubs_dir]).unwrap();
    if let Some(python) = common::resolve_mypy() {
        let res = Command::new(&python)
            .env("MYPYPATH", &mypy_path)
            .args([
                "-m",
                "mypy",
                "--strict",
                "--warn-unused-ignores",
                "--no-incremental",
                "--cache-dir",
                tmp.path().join("mypy_cache").to_str().unwrap(),
                positive.to_str().unwrap(),
                negative_mypy.to_str().unwrap(),
            ])
            .output()
            .expect("run mypy");
        assert!(
            res.status.success(),
            "mypy overload typing failed:\n{}\n{}",
            String::from_utf8_lossy(&res.stdout),
            String::from_utf8_lossy(&res.stderr)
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
        .unwrap();
        let res = Command::new(&pyright)
            .args([
                "-p",
                cfg.to_str().unwrap(),
                positive.to_str().unwrap(),
                negative_pyright.to_str().unwrap(),
            ])
            .output()
            .expect("run pyright");
        assert!(
            res.status.success(),
            "pyright overload typing failed:\n{}\n{}",
            String::from_utf8_lossy(&res.stdout),
            String::from_utf8_lossy(&res.stderr)
        );
    }
}

#[test]
fn winrt_no_pyi_after_typed_classic_com_preserves_com_stubs_and_incremental_generation() {
    let Some(win32_winmd) = resolve_win32_winmd() else {
        return;
    };
    let Some(windows_winmd) = common::resolve_windows_winmd() else {
        return;
    };
    let tmp = support::TempDir::new("py-com-then-winrt-no-pyi");
    let out = tmp.path().join("gen");

    // 1. Generate typed Classic COM (ISequentialStream) into a fresh output directory.
    let com_gen = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            win32_winmd.to_str().unwrap(),
            "--namespace",
            "Windows.Win32.System.Com",
            "--class-name",
            "ISequentialStream",
            "--lang",
            "py",
            "--output",
            out.to_str().unwrap(),
        ])
        .output()
        .expect("generate typed ISequentialStream");
    assert!(
        com_gen.status.success(),
        "typed Classic COM generation failed:\n{}",
        String::from_utf8_lossy(&com_gen.stderr)
    );
    let seq_pyi = out.join("com/windows/win32/system/com/i_sequential_stream.pyi");
    let runtime_pyi = out.join("com/_com_runtime.pyi");
    let com_py_typed = out.join("com/py.typed");
    assert!(seq_pyi.is_file());
    assert!(runtime_pyi.is_file());
    assert!(com_py_typed.is_file());

    // 2. Generate WinRT Windows.Foundation.Uri with --lang py --no-pyi into the SAME output directory
    //    (with no prior WinRT .dynwinrt-generated-files inventory).
    let winrt_gen = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            windows_winmd.to_str().unwrap(),
            "--namespace",
            "Windows.Foundation",
            "--class-name",
            "Uri",
            "--lang",
            "py",
            "--no-pyi",
            "--output",
            out.to_str().unwrap(),
        ])
        .output()
        .expect("generate WinRT Uri --no-pyi");
    assert!(
        winrt_gen.status.success(),
        "WinRT --no-pyi generation failed:\n{}",
        String::from_utf8_lossy(&winrt_gen.stderr)
    );

    // Typed Classic COM stubs and py.typed MUST remain completely intact!
    assert!(
        seq_pyi.is_file(),
        "WinRT --no-pyi must NOT delete com/windows/win32/system/com/i_sequential_stream.pyi"
    );
    assert!(
        runtime_pyi.is_file(),
        "WinRT --no-pyi must NOT delete com/_com_runtime.pyi"
    );
    assert!(
        com_py_typed.is_file(),
        "WinRT --no-pyi must NOT delete com/py.typed"
    );
    assert!(
        out.join("com/__init__.pyi").is_file(),
        "WinRT --no-pyi must NOT delete com/__init__.pyi"
    );

    // 3. Subsequent incremental typed Classic COM generation MUST succeed cleanly.
    let com_inc = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            win32_winmd.to_str().unwrap(),
            "--namespace",
            "Windows.Win32.System.Com",
            "--class-name",
            "IMalloc",
            "--lang",
            "py",
            "--output",
            out.to_str().unwrap(),
        ])
        .output()
        .expect("incremental typed Classic COM IMalloc");
    assert!(
        com_inc.status.success(),
        "subsequent incremental Classic COM generation failed:\n{}",
        String::from_utf8_lossy(&com_inc.stderr)
    );
    assert!(seq_pyi.is_file());
    assert!(runtime_pyi.is_file());
    assert!(com_py_typed.is_file());
    assert!(
        out.join("com/windows/win32/system/com/i_malloc.pyi")
            .is_file()
    );
}

#[test]
fn emit_wheel_fails_closed_for_classic_com_only_and_mixed_winrt_plus_com() {
    let Some(win32_winmd) = resolve_win32_winmd() else {
        return;
    };
    let Some(windows_winmd) = common::resolve_windows_winmd() else {
        return;
    };
    let tmp = support::TempDir::new("py-com-emit-wheel-reject");

    // 1. Classic COM-only + --emit-wheel fails closed.
    let com_only_out = tmp.path().join("com_only");
    let com_only = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            win32_winmd.to_str().unwrap(),
            "--namespace",
            "Windows.Win32.System.Com",
            "--class-name",
            "IMalloc",
            "--lang",
            "py",
            "--emit-wheel",
            "--output",
            com_only_out.to_str().unwrap(),
        ])
        .output()
        .expect("run com-only --emit-wheel");
    assert!(!com_only.status.success());
    let com_only_err = String::from_utf8_lossy(&com_only.stderr);
    assert!(
        com_only_err.contains("--emit-wheel") && com_only_err.contains("Classic COM"),
        "expected clear --emit-wheel rejection for COM-only:\n{com_only_err}"
    );
    assert!(!com_only_out.exists());

    // 2. Mixed WinRT + Classic COM via --spec + --emit-wheel fails closed (never silently omits com/).
    let mixed_out = tmp.path().join("mixed");
    let spec_path = tmp.path().join("mixed_spec.json");
    fs::write(
        &spec_path,
        serde_json::json!({
            "version": 1,
            "classes": [
                "Windows.Foundation.Uri",
                "Windows.Win32.System.Com.ISequentialStream"
            ]
        })
        .to_string(),
    )
    .unwrap();
    let joined_winmd = format!(
        "{};{}",
        windows_winmd.to_str().unwrap(),
        win32_winmd.to_str().unwrap()
    );
    let mixed = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            &joined_winmd,
            "--spec",
            spec_path.to_str().unwrap(),
            "--lang",
            "py",
            "--emit-wheel",
            "--output",
            mixed_out.to_str().unwrap(),
        ])
        .output()
        .expect("run mixed WinRT+COM --emit-wheel");
    assert!(!mixed.status.success());
    let mixed_err = String::from_utf8_lossy(&mixed.stderr);
    assert!(
        mixed_err.contains("--emit-wheel") && mixed_err.contains("Classic COM"),
        "expected clear --emit-wheel rejection for mixed WinRT+COM:\n{mixed_err}"
    );
    assert!(
        !mixed_out.exists(),
        "rejected mixed --emit-wheel run must not write partial output"
    );
}
