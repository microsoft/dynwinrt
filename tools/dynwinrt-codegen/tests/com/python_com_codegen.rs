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

use crate::common;
use crate::support;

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

    let all_targets = w7_1_2_targets
        .iter()
        .chain(w7_3_cyclic_targets.iter())
        .map(|(ns, name)| format!("{ns}.{name}"))
        .collect::<Vec<_>>()
        .join(",");
    let output = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--class-name",
            &all_targets,
            "--lang",
            "py",
            "--output",
            out_dir.to_str().unwrap(),
        ])
        .output()
        .expect("invoke dynwinrt-codegen");
    assert!(
        output.status.success(),
        "Failed generating {all_targets}:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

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

    // Exercise sequential explicit-root CLI passes across distinct Win32 namespaces
    // into the same output directory to verify cross-namespace incremental retention,
    // manifest ownership, re-export preservation, and strict mypy/pyright/import parity.
    let namespace_batches = [
        (
            "Windows.Win32.UI.Shell",
            &[
                "TaskbarList",
                "IShellLinkW",
                "IDataTransferManagerInterop",
                "IInitializeWithWindow",
            ][..],
        ),
        (
            "Windows.Win32.System.Com",
            &[
                "IPersistFile",
                "IMalloc",
                "IClassFactory",
                "IErrorInfo",
                "ISequentialStream",
                "IEnumString",
                "IEnumUnknown",
            ][..],
        ),
        (
            "Windows.Win32.System.WinRT",
            &["ISystemMediaTransportControlsInterop"][..],
        ),
        (
            "Windows.Win32.Graphics.Imaging",
            &["IWICBitmapFrameEncode", "IWICPalette", "IWICMetadataWriter"][..],
        ),
        (
            "Windows.Win32.Graphics.Direct2D",
            &["ID2D1SvgStrokeDashArray"][..],
        ),
        ("Windows.Win32.System.Wmi", &["IEnumWbemClassObject"][..]),
        (
            "Windows.Win32.System.Com.StructuredStorage",
            &["IPropertyBag"][..],
        ),
        ("Windows.Win32.Devices.Tapi", &["IEnumAddress"][..]),
        ("Windows.Win32.Media.DirectShow", &["IMediaSeeking"][..]),
    ];

    for (ns, names) in namespace_batches {
        let class_list = names.join(",");
        let output = Command::new(codegen_bin())
            .args([
                "generate",
                "--winmd",
                winmd.to_str().unwrap(),
                "--namespace",
                ns,
                "--class-name",
                &class_list,
                "--lang",
                "py",
                "--output",
                out_dir.to_str().unwrap(),
            ])
            .output()
            .expect("invoke dynwinrt-codegen");
        assert!(
            output.status.success(),
            "Failed generating {ns} ({class_list}):\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let com_dir = out_dir.join("com");
    let manifest: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(com_dir.join(".dynwinrt-com-py-manifest.json")).unwrap(),
    )
    .unwrap();
    let roots = manifest["roots"]
        .as_object()
        .expect("manifest roots object");
    let root_init_py = fs::read_to_string(com_dir.join("__init__.py")).unwrap();
    let root_init_pyi = fs::read_to_string(com_dir.join("__init__.pyi")).unwrap();
    for (ns, names) in namespace_batches {
        for name in names {
            let root_key = format!("{ns}.{name}");
            let owned = roots
                .get(&root_key)
                .and_then(|v| v.as_array())
                .unwrap_or_else(|| {
                    panic!("manifest missing retained root {root_key} after cross-namespace passes")
                });
            assert!(
                !owned.is_empty(),
                "manifest root {root_key} should own generated files"
            );
            for rel in owned {
                let rel_str = rel.as_str().expect("manifest path string");
                assert!(
                    com_dir.join(rel_str).is_file(),
                    "retained manifest file missing for {root_key}: {rel_str}"
                );
            }
            assert!(
                root_init_py.contains(name) && root_init_pyi.contains(name),
                "com/__init__.py(i) lost cross-namespace re-export {name}"
            );
        }
    }

    // Verify retained cross-namespace symbols remain importable after all sequential passes.
    let import_probe = format!(
        "{RUNTIMELESS_COM_STUB_PREAMBLE}\n{}",
        r#"
_install_stub_runtime()
sys.path.insert(0, sys.argv[1])
import dynwinrt, importlib.util
def reject_contract(lo, hi, caps):
    assert (lo, hi, caps) == (1, 2, ("com-projection-support-v1",))
    raise RuntimeError("missing COM support")
dynwinrt._require_runtime_contract = reject_contract
try:
    import com._com_runtime
except RuntimeError as error:
    assert str(error) == "missing COM support"
else:
    raise AssertionError("COM runtime contract not enforced")
assert "dynwinrt.com._projection_v1" not in sys.modules
dynwinrt._require_runtime_contract = lambda lo, hi, caps: None
from com import _com_runtime as first
spec = importlib.util.spec_from_file_location("other.com._com_runtime", first.__file__)
second = importlib.util.module_from_spec(spec)
spec.loader.exec_module(second)
class Sink:
    @staticmethod
    def implementation(handlers):
        return first.create_com_implementation("Sink", "iid1", first.LazyComInterface(object), (), handlers)
foreign = second.create_com_implementation("Other", "iid2", second.LazyComInterface(object), (), {})
try:
    first.implement_com(Sink, None, {}, (foreign,))
except TypeError as error:
    assert "Invalid generated COM implementation descriptor" in str(error)
else:
    raise AssertionError("accepted descriptor from a different package")
from com import (
    IClassFactory,
    IDataTransferManagerInterop,
    IEnumString,
    IEnumUnknown,
    IErrorInfo,
    IInitializeWithWindow,
    IMalloc,
    IPersistFile,
    ISequentialStream,
    IShellLinkW,
    ISystemMediaTransportControlsInterop,
    TaskbarList,
)
from com.windows.win32.ui.shell import ITaskbarList4
for sym in (
    IClassFactory,
    IDataTransferManagerInterop,
    IEnumString,
    IEnumUnknown,
    IErrorInfo,
    IInitializeWithWindow,
    IMalloc,
    IPersistFile,
    ISequentialStream,
    IShellLinkW,
    ISystemMediaTransportControlsInterop,
    ITaskbarList4,
    TaskbarList,
):
    assert sym is not None
print("cross-namespace-import-ok")
"#
    );
    let import_out = Command::new(common::resolve_python())
        .env_remove("PYTHONPATH")
        .args(["-I", "-c", &import_probe])
        .arg(&out_dir)
        .output()
        .expect("import cross-namespace retained COM package");
    assert!(
        import_out.status.success(),
        "cross-namespace import parity check failed:\n{}\n{}",
        String::from_utf8_lossy(&import_out.stdout),
        String::from_utf8_lossy(&import_out.stderr)
    );
    assert!(String::from_utf8_lossy(&import_out.stdout).contains("cross-namespace-import-ok"));

    // Positive & negative consumer checks exercising generated APIs strictly.
    let positive_file = tmp.path().join("consumer_positive.py");
    fs::write(
        &positive_file,
        r#"from __future__ import annotations

import sys
from dynwinrt import DynWinRTValue, WinGUID
from dynwinrt.com import CLSCTX_INPROC_SERVER, DynComAllocation, HWND
from dynwinrt.com.abi import DynComValue
from com import (
    ID2D1SvgStrokeDashArray, D2D1_SVG_LENGTH, IWICPalette,
    IEnumWbemClassObject, IWbemClassObject, IEnumAddress, ITAddress, IWICMetadataWriter, IPropertyBag,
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
    IMediaSeeking,
    IWICBitmapFrameEncode,
    RECT,
    TBPFLAG,
    TaskbarList,
    WIN32_FIND_DATAW,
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
    frame: IWICBitmapFrameEncode,
    seeking: IMediaSeeking,
    dashes: ID2D1SvgStrokeDashArray,
    palette: IWICPalette,
    rows: IEnumWbemClassObject,
    addresses: IEnumAddress,
    writer: IWICMetadataWriter,
    bag: IPropertyBag,
) -> None:
    lengths: list[D2D1_SVG_LENGTH] = dashes.get_dashes_at_slot_9(3, 0)
    floats: list[float] = dashes.get_dashes_at_slot_10(3, 0)
    colors: list[int] = palette.get_colors(4)
    batch: tuple[int, list[IWbemClassObject]] = rows.next(-1, 2)
    row = batch[1][0]
    row.put("Caption", 0, None, 0)
    bag.write("Caption", row.get("Caption", 0)[0])
    row.put("Caption", 0, bag.read("Caption", None), 0)
    result = row.next(0)
    if len(result) == 5:
        result[2].release()
    different: int = row.inherits_from("Base")
    schema, prop_id, value = writer.get_value_by_index(0)
    writer.set_value(None, prop_id, writer.get_value(schema, prop_id))
    _ = different, value
    contacts: list[ITAddress] = addresses.next(2)
    skipped: int = addresses.skip(1)
    _ = lengths, floats, colors, batch, contacts, skipped
    fmt: WinGUID = frame.set_pixel_format("6fddc324-4e03-4bfe-b185-3d77768dc90f")
    frame.set_pixel_format(fmt)
    supported: int = seeking.is_format_supported(str(fmt))
    active: int = seeking.is_using_time_format(str(fmt))
    capabilities: tuple[int, int] = seeking.check_capabilities(1)
    _ = supported, active, capabilities
    positions: tuple[int, int | None, int | None] = seeking.set_positions(None, 0, 42, 1)
    seeking.set_positions(0, 1, positions[2], 0)
    hwnd = HWND(1)
    with TaskbarList(CLSCTX_INPROC_SERVER) as tb:
        tb.hr_init()
        tb.set_progress_value(hwnd, 50, 100)
        tb.set_progress_state(hwnd, TBPFLAG.TBPF_NORMAL | TBPFLAG.TBPF_PAUSED)
        rect: RECT = create_rect(left=1, top=2, right=3, bottom=4)
        rect.left = 10
        rects = create_rect_array(_IndexCount())
        rects[0].right = 42
        native_mv: memoryview = memoryview(rects.native_array)
        native_mv.release()
        if sys.version_info >= (3, 12):
            rect_mv: memoryview = memoryview(rects)
            rect_mv.release()
        tb.set_thumbnail_clip(hwnd, rect)
        tb.set_thumbnail_clip(hwnd, None)
        as3: ITaskbarList3 = tb.as_interface(ITaskbarList3)
        maybe4: ITaskbarList4 | None = tb.try_as(ITaskbarList4)
        ok: bool = tb.supports(ITaskbarList3)
        _ = (rects, as3, maybe4, ok)

    with IShellLinkW.from_value(raw) as link:
        link.set_description("hello")
        desc: str = link.get_description()
        fd: WIN32_FIND_DATAW = create_win32_find_dataw()
        fd.ft_creation_time.dw_low_date_time = 7
        fd.c_file_name_text = "sample.txt"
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
    init_win.initialize(HWND(1234))
    _ = items

    with IDataTransferManagerInterop.create() as dtm:
        mgr: DynWinRTValue = dtm.get_for_window(HWND(1234))
        _ = mgr
    with ISystemMediaTransportControlsInterop.create() as smtc:
        ctrl: DynWinRTValue = smtc.get_for_window(HWND(1234))
        _ = ctrl
"#,
    )
    .expect("write positive consumer");

    let negative_mypy = tmp.path().join("consumer_negative_mypy.py");
    fs::write(
        &negative_mypy,
        r#"from __future__ import annotations

from dynwinrt.com import HBITMAP, HICON, HWND
from com import IEnumWbemClassObject, IWICPalette
from com import IInitializeWithWindow, ISequentialStream, IShellLinkW, TaskbarList, WIN32_FIND_DATAW, IMediaSeeking, IWICBitmapFrameEncode


def check_negative(
    tb: TaskbarList,
    link: IShellLinkW,
    stream: ISequentialStream,
    init_win: IInitializeWithWindow,
    hicon: HICON,
    hbitmap: HBITMAP,
    fd: WIN32_FIND_DATAW,
    frame: IWICBitmapFrameEncode,
    seeking: IMediaSeeking,
    rows: IEnumWbemClassObject,
    palette: IWICPalette,
) -> None:
    rows.next(1)  # type: ignore[call-arg]
    rows.next(-1, 1)[1][0].get("Caption", 0, None)  # type: ignore[call-arg]
    palette.get_colors(b"external")  # type: ignore[arg-type]
    frame.set_pixel_format(None)  # type: ignore[arg-type]
    seeking.set_positions(None, 0, 0)  # type: ignore[call-arg]
    current: int = seeking.set_positions(None, 0, 42, 1)[1]  # type: ignore[assignment]
    _ = current
    tb.set_progress_value("not_hwnd", 1, 2)  # type: ignore[arg-type]
    tb.set_progress_value(hicon, 1, 2)  # type: ignore[arg-type]
    tb.set_progress_value(hbitmap, 1, 2)  # type: ignore[arg-type]
    tb.set_thumbnail_clip(HWND(1), fd)  # type: ignore[arg-type]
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

from dynwinrt.com import HBITMAP, HICON, HWND
from com import IEnumWbemClassObject, IWICPalette
from com import IInitializeWithWindow, ISequentialStream, IShellLinkW, TaskbarList, WIN32_FIND_DATAW, IMediaSeeking, IWICBitmapFrameEncode


def check_negative(
    tb: TaskbarList,
    link: IShellLinkW,
    stream: ISequentialStream,
    init_win: IInitializeWithWindow,
    hicon: HICON,
    hbitmap: HBITMAP,
    fd: WIN32_FIND_DATAW,
    frame: IWICBitmapFrameEncode,
    seeking: IMediaSeeking,
    rows: IEnumWbemClassObject,
    palette: IWICPalette,
) -> None:
    rows.next(1)  # pyright: ignore[reportCallIssue]
    rows.next(-1, 1)[1][0].get("Caption", 0, None)  # pyright: ignore[reportCallIssue]
    palette.get_colors(b"external")  # pyright: ignore[reportArgumentType]
    frame.set_pixel_format(None)  # pyright: ignore[reportArgumentType]
    seeking.set_positions(None, 0, 0)  # pyright: ignore[reportCallIssue]
    current: int = seeking.set_positions(None, 0, 42, 1)[1]  # pyright: ignore[reportAssignmentType]
    _ = current
    tb.set_progress_value("not_hwnd", 1, 2)  # pyright: ignore[reportArgumentType]
    tb.set_progress_value(hicon, 1, 2)  # pyright: ignore[reportArgumentType]
    tb.set_progress_value(hbitmap, 1, 2)  # pyright: ignore[reportArgumentType]
    tb.set_thumbnail_clip(HWND(1), fd)  # pyright: ignore[reportArgumentType]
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

        let py311_buffer = tmp.path().join("consumer_py311_buffer_mypy.py");
        fs::write(
            &py311_buffer,
            r#"from __future__ import annotations

from com import create_rect_array


def check_py311_buffer() -> None:
    rects = create_rect_array(1)
    native_mv: memoryview = memoryview(rects.native_array)
    native_mv.release()
    _bad = memoryview(rects)  # type: ignore[arg-type]
    _ = _bad
"#,
        )
        .expect("write py311 buffer mypy check");
        let py311_result = Command::new(&python)
            .env("MYPYPATH", &mypy_path)
            .args([
                "-m",
                "mypy",
                "--strict",
                "--python-version",
                "3.11",
                "--warn-unused-ignores",
                "--no-incremental",
                "--cache-dir",
                tmp.path().join("mypy_cache_311").to_str().unwrap(),
                out_dir.join("com").to_str().unwrap(),
                positive_file.to_str().unwrap(),
                py311_buffer.to_str().unwrap(),
            ])
            .output()
            .expect("run mypy --strict --python-version 3.11");
        assert!(
            py311_result.status.success(),
            "mypy --strict --python-version 3.11 failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&py311_result.stdout),
            String::from_utf8_lossy(&py311_result.stderr)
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

    // 3. Report-only interface (MFASYNCRESULT) fails closed with non-zero exit code
    //    and persists only its support.json report without emitting a callable class.
    let fail_out = tmp.path().join("unsupported");
    let unsupported = Command::new(codegen_bin())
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
            fail_out.to_str().unwrap(),
        ])
        .output()
        .expect("run report-only interface");
    assert!(!unsupported.status.success());
    let stderr = String::from_utf8_lossy(&unsupported.stderr);
    assert!(
        stderr.contains("emitted a support report but no callable class")
            && stderr.contains("MFASYNCRESULT"),
        "expected clear report-only fail-closed message for MFASYNCRESULT:\n{stderr}"
    );
    assert!(fail_out.join("com/unsafe/support.json").is_file());
    assert!(
        !fail_out
            .join("com/unsafe/windows/win32/media/media_foundation/mfasyn_cresult_unsafe.py")
            .exists(),
        "report-only interface must not emit a callable Python class"
    );

    // 4. Flat Win32 for --lang py routes cleanly to isolated `win32/` without polluting `com/`.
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
    assert!(
        flat.status.success(),
        "expected flat Win32 --lang py to succeed:\n{}\n{}",
        String::from_utf8_lossy(&flat.stdout),
        String::from_utf8_lossy(&flat.stderr)
    );
    assert!(
        flat_out
            .join("win32/windows/win32/system/system_information/apis.py")
            .is_file()
    );
    assert!(!flat_out.join("com").exists());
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
    .unwrap()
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
        .args(["-c", "import dynwinrt.com, dynwinrt.com.abi"])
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
    let smoke_targets = [
        "Windows.Win32.UI.Shell.TaskbarList",
        "Windows.Win32.UI.Shell.IShellLinkW",
        "Windows.Win32.System.Com.IPersistFile",
        "Windows.Win32.System.Com.IMalloc",
        "Windows.Win32.System.Com.IClassFactory",
        "Windows.Win32.System.Com.IErrorInfo",
        "Windows.Win32.System.Com.ISequentialStream",
        "Windows.Win32.System.Com.IEnumString",
        "Windows.Win32.UI.Shell.IDataTransferManagerInterop",
        "Windows.Win32.System.WinRT.ISystemMediaTransportControlsInterop",
    ]
    .join(",");
    let output = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--class-name",
            &smoke_targets,
            "--lang",
            "py",
            "--output",
            out_dir.to_str().unwrap(),
        ])
        .output()
        .expect("invoke dynwinrt-codegen");
    assert!(
        output.status.success(),
        "Failed generating {smoke_targets}: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let script = tmp.path().join("live_smoke.py");
    fs::write(
        &script,
        r#"import ctypes, os, sys, tempfile
from pathlib import Path

sys.path.insert(0, os.environ["DYNWINRT_GEN_OUT"])

from dynwinrt.com import COINIT_APARTMENTTHREADED, ComApartment, from_capsule, project_as
from dynwinrt.com.abi import (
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

const RUNTIMELESS_COM_STUB_PREAMBLE: &str = r#"
import sys, types

def _install_stub_runtime():
    dyn = types.ModuleType("dynwinrt")
    dyn._require_runtime_contract = lambda lo, hi, caps: None
    class _FakeGuid:
        def __init__(self, s): self._s = s
        @staticmethod
        def parse(s): return _FakeGuid(s)
        def to_string(self): return self._s
    dyn.WinGUID = _FakeGuid
    dyn.DynWinRTValue = type("DynWinRTValue", (), {})
    dyn._require_runtime_contract = lambda *a, **k: None
    com_mod = types.ModuleType("dynwinrt.com")
    com_mod.CLSCTX_INPROC_SERVER = 1
    for _name in (
        "DynComAllocation",
        "DynComNativeStruct",
        "DynComNativeStructArray",
        "DynComNativeUnion",
        "DynComOwnedHandle",
        "DynComVariant",
        "DynComSafeArrayBound",
        "DynComSafeArray",
        "DynComPropVariant",
        "DynComDispatchParams",
        "DynComExcepInfo",
        "DynComDispatchInvokeResult",
        "DynComStatStg",
        "DynComFormatEtc",
        "DynComStgMedium",
        "DynComAudioFormat",
        "DynComCapturePacketCopy",
        "DynComBitmapCopy",
        "DynComSinkHandle",
    ):
        setattr(com_mod, _name, type(_name, (), {}))
    com_mod.from_winrt = lambda x: x
    com_mod.project_as = lambda v, cls: v
    abi_mod = types.ModuleType("dynwinrt.com.abi")
    for _name in (
        "DynComInterface",
        "DynComMethodHandle",
        "DynComMethodSig",
        "DynComType",
        "DynComValue",
        "DynComBorrowedCopyPlan",
        "DynComAsync",
    ):
        setattr(abi_mod, _name, type(_name, (), {}))
    abi_mod.co_create_instance = lambda *a, **k: None
    abi_mod.co_get_class_object = lambda *a, **k: None
    abi_mod.co_get_malloc = lambda *a, **k: None
    abi_mod.create_error_info = lambda *a, **k: None
    abi_mod.get_error_info = lambda *a, **k: None
    abi_mod.set_error_info = lambda *a, **k: None
    abi_mod.malloc_alloc = lambda *a, **k: None
    abi_mod.malloc_get_size = lambda *a, **k: None
    abi_mod.malloc_realloc = lambda *a, **k: None
    abi_mod.create_sink_handle = lambda *a, **k: None
    abi_mod.create_object_handle = lambda *a, **k: None
    abi_mod.copy_callback_wide_string = lambda *a, **k: None
    abi_mod.copy_callback_ansi_string = lambda *a, **k: None
    abi_mod.copy_callback_guid = lambda *a, **k: None
    abi_mod.copy_callback_bstr = lambda *a, **k: None
    abi_mod.projection_iid = lambda cls: getattr(cls, "IID", None)
    abi_mod.register_projection = lambda cls, iid: None
    sys.modules["dynwinrt"] = dyn
    sys.modules["dynwinrt.com"] = com_mod
    sys.modules["dynwinrt.com.abi"] = abi_mod
    com_mod.__path__ = ["../../bindings/py/python/dynwinrt/com"]
"#;

#[test]
fn emit_wheel_supports_com_only_mixed_winrt_plus_com_no_pyi_and_venv_install() {
    let Some(win32_winmd) = resolve_win32_winmd() else {
        return;
    };
    let Some(windows_winmd) = common::resolve_windows_winmd() else {
        return;
    };
    let python = common::resolve_python();
    let tmp = support::TempDir::new("py-com-emit-wheel");

    // 1. Classic COM-only --emit-wheel: generates valid PEP 427 wheel namespaced under
    //    <import_name>/com/, excludes .dynwinrt-com-py-manifest.json, installs offline
    //    into a fresh venv, and imports cleanly (both runtime-less stub and native runtime).
    let com_only_out = tmp.path().join("com_only_pkg");
    let com_only = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            win32_winmd.to_str().unwrap(),
            "--class-name",
            "Windows.Win32.UI.Shell.TaskbarList,Windows.Win32.System.Com.IMalloc,Windows.Win32.System.Com.ISequentialStream",
            "--lang",
            "py",
            "--emit-wheel",
            "--output",
            com_only_out.to_str().unwrap(),
        ])
        .output()
        .expect("run com-only --emit-wheel");
    assert!(
        com_only.status.success(),
        "COM-only --emit-wheel failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&com_only.stdout),
        String::from_utf8_lossy(&com_only.stderr)
    );
    assert!(
        String::from_utf8_lossy(&com_only.stdout).contains("Emitted wheel "),
        "expected Emitted wheel message:\n{}",
        String::from_utf8_lossy(&com_only.stdout)
    );
    let com_pyproject = fs::read_to_string(com_only_out.join("pyproject.toml")).unwrap();
    assert!(
        com_pyproject.contains("import-name = \"com_only_pkg\"")
            && com_pyproject.contains("com-package-dir = \"com\""),
        "{com_pyproject}"
    );
    assert!(
        !com_pyproject
            .lines()
            .any(|line| line.starts_with("package-dir =")),
        "COM-only pyproject.toml must not declare WinRT package-dir:\n{com_pyproject}"
    );
    assert!(com_only_out.join("_dynwinrt_build.py").is_file());

    let com_wheel = fs::read_dir(com_only_out.join("dist"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "whl"))
        .expect("COM-only wheel under dist/");
    assert!(
        com_wheel
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with("-py3-none-any.whl"),
        "{}",
        com_wheel.display()
    );

    let inspect_com_wheel = r#"
import base64, csv, hashlib, io, pathlib, sys, zipfile
wheel = pathlib.Path(sys.argv[1])
expect_pyi = sys.argv[2] == "1"
with zipfile.ZipFile(wheel) as zf:
    assert zf.testzip() is None
    names = set(zf.namelist())
    assert "com_only_pkg/__init__.py" in names
    assert "com_only_pkg/com/__init__.py" in names
    assert "com_only_pkg/com/_com_runtime.py" in names
    assert "com_only_pkg/com/windows/win32/ui/shell/taskbar_list.py" in names
    assert "com_only_pkg/com/windows/win32/system/com/i_malloc.py" in names
    assert "com_only_pkg/com/windows/win32/system/com/i_sequential_stream.py" in names
    assert not any(n.startswith("com/") for n in names), f"must not occupy top-level com/: {names}"
    assert "com_only_pkg/com/.dynwinrt-com-py-manifest.json" not in names, names
    assert not any(n.startswith(("src/", "_dynwinrt_build")) for n in names), names
    assert not any(n.endswith(".dist-info/entry_points.txt") for n in names), names
    if expect_pyi:
        assert "com_only_pkg/py.typed" in names
        assert "com_only_pkg/__init__.pyi" in names
        assert "com_only_pkg/com/py.typed" in names
        assert "com_only_pkg/com/__init__.pyi" in names
        assert "com_only_pkg/com/_com_runtime.pyi" in names
        assert "com_only_pkg/com/windows/win32/ui/shell/taskbar_list.pyi" in names
    else:
        assert "com_only_pkg/py.typed" not in names
        assert "com_only_pkg/com/py.typed" not in names
        assert not any(n.endswith(".pyi") for n in names), names
    top_level = zf.read(next(n for n in names if n.endswith(".dist-info/top_level.txt"))).decode("utf-8")
    assert top_level == "com_only_pkg\n", repr(top_level)
    metadata = zf.read(next(n for n in names if n.endswith(".dist-info/METADATA"))).decode("utf-8")
    assert "Name: com-only-pkg\n" in metadata, metadata
    assert "Requires-Python: >=3.11,<3.16\n" in metadata, metadata
    assert "Requires-Dist: dynwinrt>=" in metadata, metadata
    record_name = next(n for n in names if n.endswith(".dist-info/RECORD"))
    rows = list(csv.reader(io.StringIO(zf.read(record_name).decode("utf-8"))))
    recorded = set()
    for path, digest, size in rows:
        if path == record_name:
            assert digest == "" and size == ""
            continue
        data = zf.read(path)
        expected_digest = "sha256=" + base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b"=").decode("ascii")
        assert digest == expected_digest, f"{path}: {digest} != {expected_digest}"
        assert int(size) == len(data), f"{path}: {size} != {len(data)}"
        recorded.add(path)
    assert recorded | {record_name} == names
print("com-wheel-ok")
"#;
    let check_com = Command::new(&python)
        .args(["-I", "-c", inspect_com_wheel])
        .arg(&com_wheel)
        .arg("1")
        .output()
        .expect("inspect COM-only wheel");
    assert!(
        check_com.status.success(),
        "COM-only wheel check failed:\n{}\n{}",
        String::from_utf8_lossy(&check_com.stdout),
        String::from_utf8_lossy(&check_com.stderr)
    );

    // Install COM-only wheel offline into a fresh isolated venv and import generated COM classes!
    let com_venv = tmp.path().join("com_venv");
    let mk_venv = Command::new(&python)
        .args(["-m", "venv"])
        .arg(&com_venv)
        .output()
        .expect("create com venv");
    assert!(mk_venv.status.success());
    let com_venv_py = com_venv.join("Scripts/python.exe");
    let pip_install_com = Command::new(&com_venv_py)
        .args(["-m", "pip", "install", "--no-deps", "--no-index"])
        .arg(&com_wheel)
        .output()
        .expect("pip install com wheel");
    assert!(
        pip_install_com.status.success(),
        "pip install COM wheel failed:\n{}\n{}",
        String::from_utf8_lossy(&pip_install_com.stdout),
        String::from_utf8_lossy(&pip_install_com.stderr)
    );

    // Detect if real dynwinrt.com runtime is installed in the test Python.
    let runtime_site = Command::new(&python)
        .args([
            "-c",
            "import pathlib, dynwinrt, dynwinrt.com, dynwinrt.com.abi; print(pathlib.Path(dynwinrt.__file__).resolve().parent.parent)",
        ])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|s| !s.is_empty());

    let import_com_probe = format!(
        "{RUNTIMELESS_COM_STUB_PREAMBLE}\n{}",
        r#"
import importlib.metadata, pathlib

runtime_site = sys.argv[1]
if runtime_site:
    sys.path.append(runtime_site)
else:
    _install_stub_runtime()

try:
    import com  # type: ignore[import-not-found]
    raise AssertionError(f"Packaged COM wheel must not pollute top-level 'com': {com}")
except ModuleNotFoundError:
    pass

dist = importlib.metadata.distribution("com-only-pkg")
assert dist.metadata["Name"] == "com-only-pkg"
import com_only_pkg
pkg_file = pathlib.Path(com_only_pkg.__file__).resolve()
assert "site-packages" in pkg_file.parts, pkg_file
assert (pkg_file.parent / "py.typed").is_file()
assert not (pkg_file.parent / "com" / ".dynwinrt-com-py-manifest.json").exists()
assert (pkg_file.parent / "com" / "py.typed").is_file()

from com_only_pkg import com as com_subpkg
assert com_subpkg is com_only_pkg.com
from com_only_pkg.com import IMalloc, ISequentialStream, ITaskbarList3, TaskbarList
from com_only_pkg.com.windows.win32.ui.shell import ITaskbarList4
assert TaskbarList.CLSID is not None
assert ITaskbarList3.IID is not None
assert ITaskbarList4.IID is not None
assert IMalloc.IID is not None
assert ISequentialStream.IID is not None
print("venv-com-import-ok")
"#
    );
    // Always verify the runtime-less fallback path (matches runtime-less CI),
    // AND also verify with the real native runtime when installed!
    let mut probe_modes = vec![""];
    if let Some(ref rt_site) = runtime_site {
        probe_modes.push(rt_site.as_str());
    }
    for rt in probe_modes {
        let venv_import = Command::new(&com_venv_py)
            .env_remove("PYTHONPATH")
            .args(["-I", "-c", &import_com_probe, rt])
            .output()
            .expect("import installed COM wheel in fresh venv");
        assert!(
            venv_import.status.success(),
            "fresh venv COM wheel import (runtime_site={rt:?}) failed:\n{}\n{}",
            String::from_utf8_lossy(&venv_import.stdout),
            String::from_utf8_lossy(&venv_import.stderr)
        );
        assert!(String::from_utf8_lossy(&venv_import.stdout).contains("venv-com-import-ok"));
    }

    // Strict mypy + pyright check on generated _dynwinrt_build.py AND consumer importing from installed wheel!
    let stubs_dir = tmp.path().join("wheel_runtime_stubs");
    stage_python_runtime_stubs(&stubs_dir);
    let wheel_consumer = tmp.path().join("wheel_consumer.py");
    fs::write(
        &wheel_consumer,
        r#"from __future__ import annotations

from com_only_pkg import com as com_pkg
from com_only_pkg.com import IMalloc, ISequentialStream, ITaskbarList3, TaskbarList
from com_only_pkg.com.windows.win32.ui.shell import ITaskbarList4


def check(malloc: IMalloc, stream: ISequentialStream) -> None:
    _ = (com_pkg, TaskbarList, ITaskbarList3, ITaskbarList4, malloc.alloc(16), stream.read(8))
"#,
    )
    .unwrap();
    let site_packages = com_venv.join("Lib/site-packages");
    let wheel_mypy_path = std::env::join_paths([&site_packages, &stubs_dir]).unwrap();
    if let Some(mypy_py) = common::resolve_mypy() {
        let res = Command::new(&mypy_py)
            .env("MYPYPATH", &wheel_mypy_path)
            .args([
                "-m",
                "mypy",
                "--strict",
                "--warn-unused-ignores",
                "--no-incremental",
                "--cache-dir",
                tmp.path().join("wheel_mypy_cache").to_str().unwrap(),
                com_only_out.join("_dynwinrt_build.py").to_str().unwrap(),
                wheel_consumer.to_str().unwrap(),
            ])
            .output()
            .expect("run mypy on _dynwinrt_build.py and installed COM wheel consumer");
        assert!(
            res.status.success(),
            "mypy --strict failed on _dynwinrt_build.py / installed wheel:\n{}\n{}",
            String::from_utf8_lossy(&res.stdout),
            String::from_utf8_lossy(&res.stderr)
        );
    }
    if let Some(pyright) = common::resolve_pyright() {
        let cfg = tmp.path().join("wheel_pyrightconfig.json");
        fs::write(
            &cfg,
            serde_json::json!({
                "extraPaths": [site_packages, stubs_dir],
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
                com_only_out.join("_dynwinrt_build.py").to_str().unwrap(),
                wheel_consumer.to_str().unwrap(),
            ])
            .output()
            .expect("run pyright on _dynwinrt_build.py and installed COM wheel consumer");
        assert!(
            res.status.success(),
            "pyright strict failed on _dynwinrt_build.py / installed wheel:\n{}\n{}",
            String::from_utf8_lossy(&res.stdout),
            String::from_utf8_lossy(&res.stderr)
        );
    }

    // Also verify offline PEP 517 sdist -> wheel rebuild via _dynwinrt_build.py for COM-only!
    let sdist_dir = tmp.path().join("com_sdist");
    let rebuilt_dir = tmp.path().join("com_rebuilt");
    fs::create_dir_all(&sdist_dir).unwrap();
    fs::create_dir_all(&rebuilt_dir).unwrap();
    let sdist_out = Command::new(&python)
        .current_dir(&com_only_out)
        .args([
            "-I",
            "-c",
            "import sys; sys.path.insert(0, '.'); import _dynwinrt_build; print(_dynwinrt_build.build_sdist(sys.argv[1]))",
        ])
        .arg(&sdist_dir)
        .output()
        .expect("build COM sdist");
    assert!(
        sdist_out.status.success(),
        "COM sdist build failed:\n{}",
        String::from_utf8_lossy(&sdist_out.stderr)
    );
    let sdist_tar = fs::read_dir(&sdist_dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.to_string_lossy().ends_with(".tar.gz"))
        .expect("COM sdist tar.gz");
    let rebuild_whl = Command::new(&python)
        .args([
            "-m",
            "pip",
            "wheel",
            "--no-deps",
            "--no-index",
            "--wheel-dir",
        ])
        .arg(&rebuilt_dir)
        .arg(&sdist_tar)
        .output()
        .expect("rebuild COM wheel from sdist");
    assert!(
        rebuild_whl.status.success(),
        "rebuild COM wheel from sdist failed:\n{}",
        String::from_utf8_lossy(&rebuild_whl.stderr)
    );
    let rebuilt_com_wheel = fs::read_dir(&rebuilt_dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|e| e == "whl"))
        .expect("rebuilt COM wheel");
    let check_rebuilt = Command::new(&python)
        .args(["-I", "-c", inspect_com_wheel])
        .arg(&rebuilt_com_wheel)
        .arg("1")
        .output()
        .expect("inspect rebuilt COM wheel");
    assert!(
        check_rebuilt.status.success(),
        "rebuilt COM wheel check failed:\n{}",
        String::from_utf8_lossy(&check_rebuilt.stderr)
    );

    // 2. --no-pyi --emit-wheel strips .pyi stubs and py.typed cleanly from the emitted wheel
    //    and preserves unrelated user wheels in dist/.
    let user_wheel = com_only_out.join("dist/user_unrelated-1.0.0-py3-none-any.whl");
    fs::write(&user_wheel, b"user-wheel").unwrap();
    let com_no_pyi = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            win32_winmd.to_str().unwrap(),
            "--class-name",
            "Windows.Win32.UI.Shell.TaskbarList,Windows.Win32.System.Com.IMalloc,Windows.Win32.System.Com.ISequentialStream",
            "--lang",
            "py",
            "--no-pyi",
            "--emit-wheel",
            "--output",
            com_only_out.to_str().unwrap(),
        ])
        .output()
        .expect("run com-only --no-pyi --emit-wheel");
    assert!(
        com_no_pyi.status.success(),
        "COM-only --no-pyi --emit-wheel failed:\n{}",
        String::from_utf8_lossy(&com_no_pyi.stderr)
    );
    assert_eq!(fs::read(&user_wheel).unwrap(), b"user-wheel");
    let check_no_pyi = Command::new(&python)
        .args(["-I", "-c", inspect_com_wheel])
        .arg(&com_wheel)
        .arg("0")
        .output()
        .expect("inspect COM --no-pyi wheel");
    assert!(
        check_no_pyi.status.success(),
        "COM --no-pyi wheel check failed:\n{}",
        String::from_utf8_lossy(&check_no_pyi.stderr)
    );

    // 3. Mixed WinRT + Classic COM via --spec + --emit-wheel packages BOTH WinRT and <pkg>.com!
    let mixed_out = tmp.path().join("mixed_pkg");
    let spec_path = tmp.path().join("mixed_spec.json");
    fs::write(
        &spec_path,
        serde_json::json!({
            "version": 1,
            "classes": [
                "Windows.Foundation.Uri",
                "Windows.Win32.System.Com.ISequentialStream",
                "Windows.Win32.UI.Shell.TaskbarList"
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
    assert!(
        mixed.status.success(),
        "mixed WinRT+COM --emit-wheel failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&mixed.stdout),
        String::from_utf8_lossy(&mixed.stderr)
    );
    let mixed_pyproject = fs::read_to_string(mixed_out.join("pyproject.toml")).unwrap();
    assert!(
        mixed_pyproject.contains("import-name = \"mixed_pkg\"")
            && mixed_pyproject.contains("package-dir = \"src\"")
            && mixed_pyproject.contains("com-package-dir = \"com\""),
        "{mixed_pyproject}"
    );
    let mixed_wheel = fs::read_dir(mixed_out.join("dist"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "whl"))
        .expect("mixed wheel under dist/");

    let inspect_mixed_wheel = r#"
import base64, csv, hashlib, io, pathlib, sys, zipfile
wheel = pathlib.Path(sys.argv[1])
with zipfile.ZipFile(wheel) as zf:
    assert zf.testzip() is None
    names = set(zf.namelist())
    assert "mixed_pkg/__init__.py" in names
    assert "mixed_pkg/py.typed" in names
    assert "mixed_pkg/windows/foundation/uri.py" in names
    assert "mixed_pkg/windows/foundation/uri.pyi" in names
    assert "mixed_pkg/_pyinstaller/hook-mixed_pkg.py" in names
    assert "mixed_pkg/com/__init__.py" in names
    assert "mixed_pkg/com/__init__.pyi" in names
    assert "mixed_pkg/com/_com_runtime.py" in names
    assert "mixed_pkg/com/py.typed" in names
    assert "mixed_pkg/com/windows/win32/system/com/i_sequential_stream.py" in names
    assert "mixed_pkg/com/windows/win32/ui/shell/taskbar_list.py" in names
    assert not any(n.startswith("com/") for n in names), f"must not occupy top-level com/: {names}"
    assert "mixed_pkg/com/.dynwinrt-com-py-manifest.json" not in names
    top_level = zf.read(next(n for n in names if n.endswith(".dist-info/top_level.txt"))).decode("utf-8")
    assert top_level == "mixed_pkg\n", repr(top_level)
    ep = zf.read(next(n for n in names if n.endswith(".dist-info/entry_points.txt"))).decode("utf-8")
    assert "hook-dirs = mixed_pkg._pyinstaller:get_hook_dirs" in ep, ep
    record_name = next(n for n in names if n.endswith(".dist-info/RECORD"))
    rows = list(csv.reader(io.StringIO(zf.read(record_name).decode("utf-8"))))
    recorded = set()
    for path, digest, size in rows:
        if path == record_name:
            assert digest == "" and size == ""
            continue
        data = zf.read(path)
        expected_digest = "sha256=" + base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b"=").decode("ascii")
        assert digest == expected_digest
        assert int(size) == len(data)
        recorded.add(path)
    assert recorded | {record_name} == names
print("mixed-wheel-ok")
"#;
    let check_mixed = Command::new(&python)
        .args(["-I", "-c", inspect_mixed_wheel])
        .arg(&mixed_wheel)
        .output()
        .expect("inspect mixed wheel");
    assert!(
        check_mixed.status.success(),
        "mixed wheel check failed:\n{}\n{}",
        String::from_utf8_lossy(&check_mixed.stdout),
        String::from_utf8_lossy(&check_mixed.stderr)
    );

    // Install mixed wheel offline into a fresh venv and verify BOTH mixed_pkg WinRT and mixed_pkg.com install!
    let mixed_venv = tmp.path().join("mixed_venv");
    assert!(
        Command::new(&python)
            .args(["-m", "venv"])
            .arg(&mixed_venv)
            .output()
            .unwrap()
            .status
            .success()
    );
    let mixed_venv_py = mixed_venv.join("Scripts/python.exe");
    let pip_install_mixed = Command::new(&mixed_venv_py)
        .args(["-m", "pip", "install", "--no-deps", "--no-index"])
        .arg(&mixed_wheel)
        .output()
        .expect("pip install mixed wheel");
    assert!(
        pip_install_mixed.status.success(),
        "pip install mixed wheel failed:\n{}",
        String::from_utf8_lossy(&pip_install_mixed.stderr)
    );
    assert!(
        mixed_venv
            .join("Lib/site-packages/mixed_pkg/windows/foundation/uri.py")
            .is_file()
    );
    assert!(
        mixed_venv
            .join("Lib/site-packages/mixed_pkg/com/windows/win32/ui/shell/taskbar_list.py")
            .is_file()
    );
    assert!(!mixed_venv.join("Lib/site-packages/com").exists());
    assert!(
        !mixed_venv
            .join("Lib/site-packages/mixed_pkg/com/.dynwinrt-com-py-manifest.json")
            .exists()
    );
    if let Some(ref rt_site) = runtime_site {
        let live_mixed = Command::new(&mixed_venv_py)
            .env_remove("PYTHONPATH")
            .args([
                "-I",
                "-c",
                "import sys; sys.path.append(sys.argv[1]); \
                 from mixed_pkg.windows.foundation import Uri; \
                 from mixed_pkg.com import TaskbarList, ISequentialStream; \
                 from mixed_pkg import com as com_sub; \
                 assert com_sub.TaskbarList is TaskbarList; \
                 assert Uri('https://example.com').host == 'example.com'; \
                 assert TaskbarList.CLSID is not None and ISequentialStream.IID is not None; \
                 print('mixed-live-import-ok')",
                rt_site,
            ])
            .output()
            .expect("live import from mixed wheel");
        assert!(
            live_mixed.status.success(),
            "mixed wheel live import failed:\n{}\n{}",
            String::from_utf8_lossy(&live_mixed.stdout),
            String::from_utf8_lossy(&live_mixed.stderr)
        );
    }

    // Verify mixed editable install (-e) agrees on the exact same `mixed_pkg` + `mixed_pkg.com` import path!
    let mixed_edit_venv = tmp.path().join("mixed_edit_venv");
    assert!(
        Command::new(&python)
            .args(["-m", "venv"])
            .arg(&mixed_edit_venv)
            .output()
            .unwrap()
            .status
            .success()
    );
    let mixed_edit_py = mixed_edit_venv.join("Scripts/python.exe");
    let pip_edit_mixed = Command::new(&mixed_edit_py)
        .args(["-m", "pip", "install", "--no-deps", "--no-index", "-e"])
        .arg(&mixed_out)
        .output()
        .expect("pip install -e mixed");
    assert!(
        pip_edit_mixed.status.success(),
        "pip install -e mixed failed:\n{}",
        String::from_utf8_lossy(&pip_edit_mixed.stderr)
    );
    let edit_mixed_stub_probe = format!(
        "{RUNTIMELESS_COM_STUB_PREAMBLE}\n{}",
        r#"
_install_stub_runtime()
try:
    import com  # type: ignore[import-not-found]
    raise AssertionError(f"Mixed editable install must not expose top-level com: {com}")
except ModuleNotFoundError:
    pass
from mixed_pkg.com import TaskbarList, ISequentialStream
assert TaskbarList.CLSID is not None and ISequentialStream.IID is not None
print("mixed-editable-stub-ok")
"#
    );
    let edit_stub_out = Command::new(&mixed_edit_py)
        .env_remove("PYTHONPATH")
        .args(["-I", "-c", &edit_mixed_stub_probe])
        .output()
        .expect("probe mixed editable install (runtime-less)");
    assert!(
        edit_stub_out.status.success(),
        "mixed editable runtime-less probe failed:\n{}\n{}",
        String::from_utf8_lossy(&edit_stub_out.stdout),
        String::from_utf8_lossy(&edit_stub_out.stderr)
    );
    if let Some(ref rt_site) = runtime_site {
        let edit_mixed_probe = Command::new(&mixed_edit_py)
            .env_remove("PYTHONPATH")
            .args([
                "-I",
                "-c",
                "import sys; sys.path.append(sys.argv[1]); \
                 from mixed_pkg.windows.foundation import Uri; \
                 from mixed_pkg.com import TaskbarList, ISequentialStream; \
                 from mixed_pkg import com as com_sub; \
                 assert com_sub.ISequentialStream is ISequentialStream; \
                 assert Uri('https://example.com').host == 'example.com'; \
                 assert TaskbarList.CLSID is not None; \
                 print('mixed-editable-ok')",
                rt_site,
            ])
            .output()
            .expect("probe mixed editable install");
        assert!(
            edit_mixed_probe.status.success(),
            "mixed editable probe failed:\n{}\n{}",
            String::from_utf8_lossy(&edit_mixed_probe.stdout),
            String::from_utf8_lossy(&edit_mixed_probe.stderr)
        );
    }

    // Verify mixed sdist -> wheel rebuild via _dynwinrt_build.py produces identical layout.
    let mixed_sdist_dir = tmp.path().join("mixed_sdist");
    let mixed_rebuilt_dir = tmp.path().join("mixed_rebuilt");
    fs::create_dir_all(&mixed_sdist_dir).unwrap();
    fs::create_dir_all(&mixed_rebuilt_dir).unwrap();
    let mixed_sdist_out = Command::new(&python)
        .current_dir(&mixed_out)
        .args([
            "-I",
            "-c",
            "import sys; sys.path.insert(0, '.'); import _dynwinrt_build; print(_dynwinrt_build.build_sdist(sys.argv[1]))",
        ])
        .arg(&mixed_sdist_dir)
        .output()
        .expect("build mixed sdist");
    assert!(
        mixed_sdist_out.status.success(),
        "mixed sdist build failed:\n{}",
        String::from_utf8_lossy(&mixed_sdist_out.stderr)
    );
    let mixed_sdist_tar = fs::read_dir(&mixed_sdist_dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.to_string_lossy().ends_with(".tar.gz"))
        .expect("mixed sdist tar.gz");
    let mixed_rebuild = Command::new(&python)
        .args([
            "-m",
            "pip",
            "wheel",
            "--no-deps",
            "--no-index",
            "--wheel-dir",
        ])
        .arg(&mixed_rebuilt_dir)
        .arg(&mixed_sdist_tar)
        .output()
        .expect("rebuild mixed wheel from sdist");
    assert!(
        mixed_rebuild.status.success(),
        "rebuild mixed wheel from sdist failed:\n{}",
        String::from_utf8_lossy(&mixed_rebuild.stderr)
    );
    let mixed_rebuilt_whl = fs::read_dir(&mixed_rebuilt_dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|e| e == "whl"))
        .expect("rebuilt mixed wheel");
    let check_mixed_rebuilt = Command::new(&python)
        .args(["-I", "-c", inspect_mixed_wheel])
        .arg(&mixed_rebuilt_whl)
        .output()
        .expect("inspect rebuilt mixed wheel");
    assert!(
        check_mixed_rebuilt.status.success(),
        "rebuilt mixed wheel check failed:\n{}",
        String::from_utf8_lossy(&check_mixed_rebuilt.stderr)
    );

    // 4. WinRT --no-pyi run into mixed directory MUST still preserve manifest-owned com/ stubs,
    //    and re-emitting wheel MUST still contain both WinRT (without .pyi) and mixed_pkg/com (with .pyi)!
    let winrt_no_pyi_mixed = Command::new(codegen_bin())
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
            "--emit-wheel",
            "--output",
            mixed_out.to_str().unwrap(),
        ])
        .output()
        .expect("winrt --no-pyi --emit-wheel into mixed dir");
    assert!(
        winrt_no_pyi_mixed.status.success(),
        "WinRT --no-pyi --emit-wheel into mixed dir failed:\n{}",
        String::from_utf8_lossy(&winrt_no_pyi_mixed.stderr)
    );
    assert!(mixed_out.join("com/py.typed").is_file());
    assert!(
        mixed_out
            .join("com/windows/win32/ui/shell/taskbar_list.pyi")
            .is_file()
    );
    assert!(
        !mixed_out
            .join("src/mixed_pkg/windows/foundation/uri.pyi")
            .exists()
    );

    // 4b. Incremental COM-after-WinRT --emit-wheel packages BOTH retained WinRT and new <pkg>/com/.
    let inc_out = tmp.path().join("inc_winrt_then_com");
    let step_winrt = Command::new(codegen_bin())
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
            "--output",
            inc_out.to_str().unwrap(),
        ])
        .output()
        .expect("incremental step 1 WinRT");
    assert!(step_winrt.status.success());
    let step_com = Command::new(codegen_bin())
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
            inc_out.to_str().unwrap(),
        ])
        .output()
        .expect("incremental step 2 COM --emit-wheel");
    assert!(
        step_com.status.success(),
        "COM-after-WinRT --emit-wheel failed:\n{}",
        String::from_utf8_lossy(&step_com.stderr)
    );
    let inc_wheel = fs::read_dir(inc_out.join("dist"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "whl"))
        .expect("incremental mixed wheel");
    let inc_check = Command::new(&python)
        .args([
            "-I",
            "-c",
            "import pathlib, sys, zipfile; \
             zf = zipfile.ZipFile(pathlib.Path(sys.argv[1])); \
             names = set(zf.namelist()); \
             assert 'inc_winrt_then_com/windows/foundation/uri.py' in names, names; \
             assert 'inc_winrt_then_com/com/windows/win32/system/com/i_malloc.py' in names, names; \
             assert not any(n.startswith('com/') for n in names), names; \
             assert 'inc_winrt_then_com/com/.dynwinrt-com-py-manifest.json' not in names, names; \
             print('inc-mixed-ok')",
        ])
        .arg(&inc_wheel)
        .output()
        .expect("verify incremental COM-after-WinRT wheel");
    assert!(
        inc_check.status.success(),
        "incremental mixed wheel check failed:\n{}",
        String::from_utf8_lossy(&inc_check.stderr)
    );

    // 5. Fail closed when a mixed WinRT package already contains a `com` module/subpackage
    //    under src/<import_name>/, and fail closed on hand-written pyproject.toml!
    let collision_out = tmp.path().join("colliding_mixed");
    let seed_winrt = Command::new(codegen_bin())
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
            "--output",
            collision_out.to_str().unwrap(),
        ])
        .output()
        .expect("seed WinRT for mixed com subpackage collision");
    assert!(seed_winrt.status.success());
    fs::create_dir_all(collision_out.join("src/colliding_mixed/com")).unwrap();
    fs::write(
        collision_out.join("src/colliding_mixed/com/__init__.py"),
        "# WinRT com subpackage\n",
    )
    .unwrap();
    let colliding = Command::new(codegen_bin())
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
            collision_out.to_str().unwrap(),
        ])
        .output()
        .expect("run colliding mixed WinRT+COM --emit-wheel");
    assert!(!colliding.status.success());
    assert!(
        String::from_utf8_lossy(&colliding.stderr)
            .contains("collides with the packaged 'colliding_mixed.com' subpackage"),
        "expected mixed subpackage collision error:\n{}",
        String::from_utf8_lossy(&colliding.stderr)
    );
    assert!(!collision_out.join("dist").exists());

    let handwritten_dir = tmp.path().join("handwritten_pyproject");
    fs::create_dir_all(&handwritten_dir).unwrap();
    let user_pyproject = "[project]\nname = \"user-handwritten\"\nversion = \"1.0.0\"\n";
    fs::write(handwritten_dir.join("pyproject.toml"), user_pyproject).unwrap();
    let hw_run = Command::new(codegen_bin())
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
            handwritten_dir.to_str().unwrap(),
        ])
        .output()
        .expect("run COM --emit-wheel over handwritten pyproject.toml");
    assert!(!hw_run.status.success());
    assert!(
        String::from_utf8_lossy(&hw_run.stderr)
            .contains("Refusing to overwrite existing non-generated manifest"),
        "{}",
        String::from_utf8_lossy(&hw_run.stderr)
    );
    assert_eq!(
        fs::read_to_string(handwritten_dir.join("pyproject.toml")).unwrap(),
        user_pyproject
    );

    // 6. Transactional CLI --emit-wheel refuses a junction inside com/ without writing dist/.
    let link_com_dir = tmp.path().join("linked_com_pkg");
    let link_outside = tmp.path().join("linked_com_outside");
    fs::create_dir_all(&link_outside).unwrap();
    fs::write(link_outside.join("secret.py"), "SECRET = 1\n").unwrap();
    let seed_link = Command::new(codegen_bin())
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
            link_com_dir.to_str().unwrap(),
        ])
        .output()
        .expect("seed COM dir for junction check");
    assert!(seed_link.status.success());
    let com_junction = link_com_dir.join("com").join("linked_sub");
    let junc = Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(&com_junction)
        .arg(&link_outside)
        .output()
        .expect("create junction inside com/");
    if junc.status.success() {
        let link_err = Command::new(codegen_bin())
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
                link_com_dir.to_str().unwrap(),
            ])
            .output()
            .expect("run COM --emit-wheel with junction inside com/");
        assert!(
            !link_err.status.success(),
            "transactional COM --emit-wheel must fail closed on junction inside com/"
        );
        assert!(
            String::from_utf8_lossy(&link_err.stderr).contains("linked"),
            "{}",
            String::from_utf8_lossy(&link_err.stderr)
        );
        assert!(!link_com_dir.join("dist").exists());
        let _ = fs::remove_dir(&com_junction);
    }

    // 7. Windows long-path (> 240 chars) COM-only --emit-wheel succeeds cleanly.
    let deep = tmp
        .path()
        .join("segment_one_long_directory_name_aaaa")
        .join("segment_two_long_directory_name_bbbb")
        .join("segment_three_long_directory_name_cccc")
        .join("segment_four_long_directory_name_dddd")
        .join("deep_com_pkg");
    let deep_run = Command::new(codegen_bin())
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
            deep.to_str().unwrap(),
        ])
        .output()
        .expect("run deep long-path COM --emit-wheel");
    assert!(
        deep_run.status.success(),
        "long-path COM --emit-wheel failed:\n{}",
        String::from_utf8_lossy(&deep_run.stderr)
    );
    let deep_dist = PathBuf::from(format!(r"\\?\{}", deep.join("dist").display()));
    assert!(
        fs::read_dir(&deep_dist).unwrap().any(|e| e
            .unwrap()
            .path()
            .extension()
            .is_some_and(|ext| ext == "whl")),
        "expected wheel in long-path dist/"
    );
}

#[test]
fn independently_named_com_wheels_and_editable_installs_coexist_across_uninstall() {
    let Some(win32_winmd) = resolve_win32_winmd() else {
        return;
    };
    let python = common::resolve_python();
    let tmp = support::TempDir::new("py-com-coinstall");

    let alpha_dir = tmp.path().join("sample-alpha");
    let beta_dir = tmp.path().join("sample-beta");

    for (dir, class_name) in [
        (&alpha_dir, "Windows.Win32.System.Com.IMalloc"),
        (&beta_dir, "Windows.Win32.System.Com.ISequentialStream"),
    ] {
        let out = Command::new(codegen_bin())
            .args([
                "generate",
                "--winmd",
                win32_winmd.to_str().unwrap(),
                "--class-name",
                class_name,
                "--lang",
                "py",
                "--emit-wheel",
                "--output",
                dir.to_str().unwrap(),
            ])
            .output()
            .expect("generate co-install wheel");
        assert!(
            out.status.success(),
            "failed generating {}: {}",
            dir.display(),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let alpha_wheel = fs::read_dir(alpha_dir.join("dist"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|ext| ext == "whl"))
        .expect("sample-alpha wheel");
    let beta_wheel = fs::read_dir(beta_dir.join("dist"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|ext| ext == "whl"))
        .expect("sample-beta wheel");

    let check_both_probe = format!(
        "{RUNTIMELESS_COM_STUB_PREAMBLE}\n{}",
        r#"
_install_stub_runtime()
try:
    import com  # type: ignore[import-not-found]
    raise AssertionError(f"unexpected top-level com module: {com}")
except ModuleNotFoundError:
    pass
from sample_alpha.com import IMalloc
from sample_beta.com import ISequentialStream
assert IMalloc.IID is not None
assert ISequentialStream.IID is not None
print("coinstall-both-ok")
"#
    );
    let check_beta_only_probe = format!(
        "{RUNTIMELESS_COM_STUB_PREAMBLE}\n{}",
        r#"
_install_stub_runtime()
try:
    import sample_alpha  # type: ignore[import-not-found]
    raise AssertionError(f"sample_alpha should be uninstalled: {sample_alpha}")
except ModuleNotFoundError:
    pass
from sample_beta import com as beta_com
from sample_beta.com import ISequentialStream
assert beta_com.ISequentialStream is ISequentialStream
assert ISequentialStream.IID is not None
print("coinstall-beta-survived-ok")
"#
    );

    // 1. Wheel co-install -> uninstall sample-alpha -> sample-beta remains intact & importable.
    let wheel_venv = tmp.path().join("wheel_coinstall_venv");
    assert!(
        Command::new(&python)
            .args(["-m", "venv"])
            .arg(&wheel_venv)
            .output()
            .unwrap()
            .status
            .success()
    );
    let wheel_venv_py = wheel_venv.join("Scripts/python.exe");
    let install_both = Command::new(&wheel_venv_py)
        .args(["-m", "pip", "install", "--no-deps", "--no-index"])
        .arg(&alpha_wheel)
        .arg(&beta_wheel)
        .output()
        .expect("pip install both COM wheels");
    assert!(
        install_both.status.success(),
        "co-installing alpha & beta wheels failed:\n{}",
        String::from_utf8_lossy(&install_both.stderr)
    );
    let both_out = Command::new(&wheel_venv_py)
        .env_remove("PYTHONPATH")
        .args(["-I", "-c", &check_both_probe])
        .output()
        .expect("import both co-installed wheels");
    assert!(
        both_out.status.success(),
        "both wheels import failed:\n{}\n{}",
        String::from_utf8_lossy(&both_out.stdout),
        String::from_utf8_lossy(&both_out.stderr)
    );

    let uninstall_alpha = Command::new(&wheel_venv_py)
        .args(["-m", "pip", "uninstall", "-y", "sample-alpha"])
        .output()
        .expect("pip uninstall sample-alpha");
    assert!(
        uninstall_alpha.status.success(),
        "pip uninstall sample-alpha failed:\n{}",
        String::from_utf8_lossy(&uninstall_alpha.stderr)
    );
    assert!(!wheel_venv.join("Lib/site-packages/sample_alpha").exists());
    assert!(
        wheel_venv
            .join("Lib/site-packages/sample_beta/__init__.py")
            .is_file()
    );
    assert!(
        wheel_venv
            .join("Lib/site-packages/sample_beta/com/__init__.py")
            .is_file()
    );
    assert!(
        wheel_venv
            .join(
                "Lib/site-packages/sample_beta/com/windows/win32/system/com/i_sequential_stream.py"
            )
            .is_file()
    );
    let beta_out = Command::new(&wheel_venv_py)
        .env_remove("PYTHONPATH")
        .args(["-I", "-c", &check_beta_only_probe])
        .output()
        .expect("import sample-beta after uninstalling sample-alpha");
    assert!(
        beta_out.status.success(),
        "sample-beta failed after uninstalling sample-alpha:\n{}\n{}",
        String::from_utf8_lossy(&beta_out.stdout),
        String::from_utf8_lossy(&beta_out.stderr)
    );

    // 2. Editable co-install (-e) -> uninstall sample-alpha -> sample-beta remains intact & importable.
    let edit_venv = tmp.path().join("edit_coinstall_venv");
    assert!(
        Command::new(&python)
            .args(["-m", "venv"])
            .arg(&edit_venv)
            .output()
            .unwrap()
            .status
            .success()
    );
    let edit_venv_py = edit_venv.join("Scripts/python.exe");
    for dir in [&alpha_dir, &beta_dir] {
        let inst = Command::new(&edit_venv_py)
            .args(["-m", "pip", "install", "--no-deps", "--no-index", "-e"])
            .arg(dir)
            .output()
            .expect("pip install -e");
        assert!(
            inst.status.success(),
            "pip install -e {} failed:\n{}",
            dir.display(),
            String::from_utf8_lossy(&inst.stderr)
        );
    }
    let edit_both = Command::new(&edit_venv_py)
        .env_remove("PYTHONPATH")
        .args(["-I", "-c", &check_both_probe])
        .output()
        .expect("import both editable COM installs");
    assert!(
        edit_both.status.success(),
        "editable co-install import failed:\n{}\n{}",
        String::from_utf8_lossy(&edit_both.stdout),
        String::from_utf8_lossy(&edit_both.stderr)
    );
    let edit_uninstall = Command::new(&edit_venv_py)
        .args(["-m", "pip", "uninstall", "-y", "sample-alpha"])
        .output()
        .expect("uninstall editable sample-alpha");
    assert!(edit_uninstall.status.success());
    let edit_beta = Command::new(&edit_venv_py)
        .env_remove("PYTHONPATH")
        .args(["-I", "-c", &check_beta_only_probe])
        .output()
        .expect("import editable sample-beta after uninstalling sample-alpha");
    assert!(
        edit_beta.status.success(),
        "editable sample-beta failed after uninstalling sample-alpha:\n{}\n{}",
        String::from_utf8_lossy(&edit_beta.stdout),
        String::from_utf8_lossy(&edit_beta.stderr)
    );
}

#[test]
fn com_censuses_preserve_distinct_inputs_and_validate_each_pinned_file() {
    let (Some(win32), Some(sdk)) = (resolve_win32_winmd(), support::resolve_windows_winmd()) else {
        return;
    };
    let spaced = format!("{};  ; {}", win32.display(), sdk.display());
    let output = Command::new(codegen_bin())
        .args(["com-census", "--winmd", &spaced, "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let census: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        census["metadata"],
        format!("{};{}", win32.display(), sdk.display())
    );
    assert_eq!(census["eligible_interfaces"], 7929);

    let tmp = support::TempDir::new("capability-mixed");
    let reports = tmp.path().join("reports");
    for (first, second, diagnostic) in [
        (&win32, &sdk, "requires the pinned Windows.Win32.winmd"),
        (&sdk, &win32, "SHA-256 mismatch"),
    ] {
        let output = Command::new(codegen_bin())
            .args(["com-capability-census", "--winmd"])
            .arg(first)
            .arg("--winmd")
            .arg(second)
            .arg("--output-dir")
            .arg(&reports)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success() && !reports.exists(), "{stderr}");
        assert!(stderr.contains(diagnostic), "{stderr}");
    }
}

#[test]
fn python_com_census_matches_truthful_baseline_and_samples_compile_cleanly() {
    let Some(win32_winmd) = resolve_win32_winmd() else {
        return;
    };
    let python = common::resolve_python();
    let tmp = support::TempDir::new("py-com-census");

    // 1. `com-census --lang py --json` reports exact deterministic Python coverage.
    let py_census = Command::new(codegen_bin())
        .args([
            "com-census",
            "--winmd",
            win32_winmd.to_str().unwrap(),
            "--lang",
            "py",
            "--json",
        ])
        .output()
        .expect("run com-census --lang py");
    assert!(
        py_census.status.success(),
        "com-census --lang py failed:\n{}",
        String::from_utf8_lossy(&py_census.stderr)
    );
    let py_json: serde_json::Value =
        serde_json::from_slice(&py_census.stdout).expect("parse py census JSON");
    assert_eq!(py_json["lang"], "py");
    assert_eq!(py_json["eligible_interfaces"], 7929);
    assert_eq!(py_json["complete_interfaces"], 5699);
    assert_eq!(py_json["incomplete_interfaces"], 2230);

    // 2. Default `com-census --json` keeps JS output backwards-compatible (no `lang` field).
    let js_census = Command::new(codegen_bin())
        .args([
            "com-census",
            "--winmd",
            win32_winmd.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run com-census (default js)");
    assert!(js_census.status.success());
    let js_json: serde_json::Value =
        serde_json::from_slice(&js_census.stdout).expect("parse js census JSON");
    assert!(
        js_json.get("lang").is_none(),
        "default JS com-census JSON must stay backwards-compatible: {js_json}"
    );
    assert_eq!(js_json["eligible_interfaces"], 7929);
    assert_eq!(js_json["complete_interfaces"], 5699);

    // 3. `com-capability-census --lang py` produces truthful safeEvidence and excludes copy-only facades.
    let cap_dir = tmp.path().join("cap_py");
    let pinned = tmp.path().join("Windows.Win32.winmd");
    fs::copy(&win32_winmd, &pinned).unwrap();
    let cap_run = Command::new(codegen_bin())
        .current_dir(tmp.path())
        .args([
            "com-capability-census",
            "--lang",
            "py",
            "--winmd",
            "Windows.Win32.winmd",
            "--winmd",
            pinned.to_str().unwrap(),
            "--output-dir",
            cap_dir.to_str().unwrap(),
        ])
        .output()
        .expect("run com-capability-census --lang py");
    assert!(
        cap_run.status.success(),
        "com-capability-census --lang py failed:\n{}",
        String::from_utf8_lossy(&cap_run.stderr)
    );
    let summary: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(cap_dir.join("classic-com-capability-summary.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(summary["eligible_interfaces"], 7929);
    assert_eq!(summary["safe_complete"], 5699);
    assert_eq!(summary["safe_incomplete"], 2230);
    assert!(
        summary["regeneration_command"]
            .as_str()
            .unwrap()
            .contains("--lang py"),
        "{}",
        summary["regeneration_command"]
    );
    assert_eq!(summary["safeEvidence"]["safeComplete"], 5699);
    assert_eq!(summary["safeEvidence"]["standardDerived"], 5305);
    assert_eq!(summary["safeEvidence"]["exactRegistryDependent"], 394);
    assert_eq!(summary["safeEvidence"]["safeConsumedExactEntries"], 502);

    let support_csv =
        fs::read_to_string(cap_dir.join("classic-com-interface-support.csv")).unwrap();
    for name in ["IWICBitmapFrameEncode", "IMediaSeeking", "IWMDMProgress3"] {
        assert!(
            support_csv
                .lines()
                .any(|row| row.contains(&format!(",{name},")) && row.contains(",true,")),
            "{name} must remain safe-complete"
        );
    }
    for copy_only_name in [
        "IAudioRenderClient",
        "IAudioCaptureClient",
        "IMFMediaBuffer",
    ] {
        let row = support_csv
            .lines()
            .find(|line| line.contains(&format!(",{copy_only_name},")))
            .unwrap_or_else(|| panic!("missing {copy_only_name} row in support CSV"));
        assert!(
            row.contains(",false,"),
            "bounded copy-only facade {copy_only_name} must not be counted as safe_complete: {row}"
        );
    }

    // 4. Sample diverse safe-complete interfaces across Win32 namespaces and verify every
    //    generated .py and .pyi parses and compiles cleanly with Python.
    let sample_targets = [
        "Windows.Win32.UI.Shell.ITaskbarList3",
        "Windows.Win32.UI.Shell.IShellLinkW",
        "Windows.Win32.UI.Shell.IFileOpenDialog",
        "Windows.Win32.UI.Shell.IFileOperation2",
        "Windows.Win32.UI.Shell.PropertiesSystem.IPropertyStore",
        "Windows.Win32.System.Com.IPersistFile",
        "Windows.Win32.System.Com.IStream",
        "Windows.Win32.System.Com.IDispatch",
        "Windows.Win32.System.Com.IDataObject",
        "Windows.Win32.System.Com.IMalloc",
        "Windows.Win32.System.Com.IClassFactory",
        "Windows.Win32.System.Com.IErrorInfo",
        "Windows.Win32.System.Com.IEnumString",
        "Windows.Win32.System.Ole.ICreateErrorInfo",
        "Windows.Win32.System.Ole.IEnumVARIANT",
        "Windows.Win32.Graphics.Imaging.IWICImagingFactory",
        "Windows.Win32.Graphics.Imaging.IWICBitmap",
        "Windows.Win32.Graphics.Direct2D.ID2D1Device1",
        "Windows.Win32.UI.Shell.IDataTransferManagerInterop",
        "Windows.Win32.System.WinRT.ISystemMediaTransportControlsInterop",
    ];
    let sample_out = tmp.path().join("sample_gen");
    let sample_gen = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            win32_winmd.to_str().unwrap(),
            "--class-name",
            &sample_targets.join(","),
            "--lang",
            "py",
            "--output",
            sample_out.to_str().unwrap(),
        ])
        .output()
        .expect("generate sampled Python COM interfaces");
    assert!(
        sample_gen.status.success(),
        "sampled generation failed:\n{}",
        String::from_utf8_lossy(&sample_gen.stderr)
    );

    let compile_probe = r#"
import ast, pathlib, sys
root = pathlib.Path(sys.argv[1])
py_count = 0
pyi_count = 0
for path in sorted(root.rglob("*")):
    if not path.is_file():
        continue
    if path.suffix in (".py", ".pyi"):
        src = path.read_text(encoding="utf-8")
        assert "com.unsafe" not in src, f"Safe generated Python COM file {path} must not import dynwinrt.com.unsafe"
        ast.parse(src, filename=str(path))
        compile(src, str(path), "exec", dont_inherit=True)
        if path.suffix == ".py":
            py_count += 1
        else:
            pyi_count += 1
assert py_count >= 20 and pyi_count == py_count, (py_count, pyi_count)
print(f"compiled {py_count} .py and {pyi_count} .pyi modules")
"#;
    let compiled = Command::new(&python)
        .args(["-I", "-c", compile_probe])
        .arg(sample_out.join("com"))
        .output()
        .expect("compile sampled .py and .pyi files");
    assert!(
        compiled.status.success(),
        "sampled .py/.pyi compilation failed:\n{}\n{}",
        String::from_utf8_lossy(&compiled.stdout),
        String::from_utf8_lossy(&compiled.stderr)
    );
}

#[test]
fn phase3_sinks_borrowed_copy_and_native_audio_completion_pass_mypy_and_pyright_strict() {
    let Some(win32_winmd) = resolve_win32_winmd() else {
        return;
    };
    let tmp = support::TempDir::new("py-com-phase3-typecheck");
    let out_dir = tmp.path().join("generated");
    let stubs_dir = tmp.path().join("stubs");
    stage_python_runtime_stubs(&stubs_dir);

    let targets = [
        "Windows.Win32.UI.Shell.FileOpenDialog",
        "Windows.Win32.UI.Shell.IFileDialogEvents",
        "Windows.Win32.System.Ole.IDropTarget",
        "Windows.Win32.Graphics.Imaging.IWICImagingFactory",
        "Windows.Win32.Graphics.Imaging.IWICBitmap",
        "Windows.Win32.Media.Audio.IAudioClient",
        "Windows.Win32.Media.Audio.IAudioClient2",
        "Windows.Win32.Media.Audio.IAudioClient3",
        "Windows.Win32.Media.Audio.IAudioRenderClient",
        "Windows.Win32.Media.Audio.IAudioCaptureClient",
        "Windows.Win32.Media.MediaFoundation.IMFMediaBuffer",
        "Windows.Win32.Media.Audio.ActivateAudioInterfaceAsync",
    ];
    let generated = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            win32_winmd.to_str().unwrap(),
            "--class-name",
            &targets.join(","),
            "--lang",
            "py",
            "--output",
            out_dir.to_str().unwrap(),
        ])
        .output()
        .expect("generate Phase 3 Python COM targets");
    assert!(
        generated.status.success(),
        "Phase 3 Python COM generation failed:\n{}",
        String::from_utf8_lossy(&generated.stderr)
    );

    // 1. Assert ZERO `dynwinrt.com.unsafe` imports across ALL generated safe `.py`/`.pyi` files.
    let com_root = out_dir.join("com");
    let mut generated_files = Vec::new();
    fn collect_files(dir: &Path, acc: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_dir() {
                collect_files(&path, acc);
            } else if matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("py" | "pyi")
            ) {
                acc.push(path);
            }
        }
    }
    collect_files(&com_root, &mut generated_files);
    assert!(!generated_files.is_empty());
    for file in &generated_files {
        let content = fs::read_to_string(file).unwrap();
        assert!(
            !content.contains("com.unsafe"),
            "Safe generated COM file {} must never import dynwinrt.com.unsafe",
            file.display()
        );
    }

    // 2. Verify ContextEffect on IAudioClient/2/3 and copy-only isolation on render/capture/mf.
    for client in [
        "i_audio_client.py",
        "i_audio_client2.py",
        "i_audio_client3.py",
    ] {
        let src =
            fs::read_to_string(com_root.join("windows/win32/media/audio").join(client)).unwrap();
        assert!(
            src.contains(".with_context_effect(")
                && src.contains("audio-initialize")
                && src.contains("audio-get-service"),
            "missing ContextEffect on {client}"
        );
    }
    for (rel, expected_fn) in [
        (
            "windows/win32/media/audio/i_audio_render_client.py",
            "def write_frames_copy(",
        ),
        (
            "windows/win32/media/audio/i_audio_capture_client.py",
            "def read_packet_copy(",
        ),
        (
            "windows/win32/media/media_foundation/imf_media_buffer.py",
            "def read_copy(",
        ),
    ] {
        let src = fs::read_to_string(com_root.join(rel)).unwrap();
        assert!(src.contains(expected_fn), "missing {expected_fn} in {rel}");
        assert!(
            !src.contains(".add_method_at("),
            "copy-only facade {rel} must not publish unsafe native vtable methods"
        );
    }
    let wic_bmp_py =
        fs::read_to_string(com_root.join("windows/win32/graphics/imaging/iwic_bitmap.py")).unwrap();
    assert!(wic_bmp_py.contains("def read_locked_bgra8_copy("));
    assert!(wic_bmp_py.contains("def lock("));

    // 3. Verify IMF2DBuffer / IMF2DBuffer2 still fail closed for SAFE Python COM
    //    (CLI emits only under com/unsafe/, never safe com/windows/ or com/__init__.py).
    let mf_session = com_metadata::ComMetadataSession::open(win32_winmd.to_str().unwrap())
        .expect("open Win32 metadata session");
    for blocked in ["IMF2DBuffer", "IMF2DBuffer2"] {
        let meta = com_metadata::parse_com_interface_with_com_session(
            &mf_session,
            "Windows.Win32.Media.MediaFoundation",
            blocked,
        )
        .unwrap()
        .expect("parse MF buffer interface");
        assert!(
            com::generate_py_com_interface_files_with_session(
                &meta,
                win32_winmd.to_str().unwrap(),
                &mf_session,
            )
            .is_err(),
            "{blocked} must still fail closed for safe Python COM"
        );
        let blocked_out = tmp.path().join(format!("blocked_{blocked}"));
        let res = Command::new(codegen_bin())
            .args([
                "generate",
                "--winmd",
                win32_winmd.to_str().unwrap(),
                "--namespace",
                "Windows.Win32.Media.MediaFoundation",
                "--class-name",
                blocked,
                "--lang",
                "py",
                "--output",
                blocked_out.to_str().unwrap(),
            ])
            .output()
            .expect("run unsafe fallback for MF buffer");
        assert!(
            res.status.success(),
            "{blocked} unsafe fallback failed:\n{}",
            String::from_utf8_lossy(&res.stderr)
        );
        assert!(
            !blocked_out.join("com/windows").exists(),
            "{blocked} must not emit into safe com/windows/"
        );
        let safe_init = fs::read_to_string(blocked_out.join("com/__init__.py")).unwrap();
        assert!(
            !safe_init.contains(blocked),
            "safe com/__init__.py must never export {blocked}"
        );
        assert!(blocked_out.join("com/unsafe/support.json").is_file());
    }

    // 4. Strict mypy + pyright positive & negative verification of all Phase 3 surfaces.
    let positive_file = tmp.path().join("phase3_positive.py");
    fs::write(
        &positive_file,
        r#"from __future__ import annotations

import asyncio
from typing import assert_type

from dynwinrt.com import DynComBitmapCopy, DynComCapturePacketCopy, DynComSinkHandle
from dynwinrt.com.abi import DynComValue
from com import (
    FDE_OVERWRITE_RESPONSE,
    FDE_SHAREVIOLATION_RESPONSE,
    FileOpenDialog,
    IAudioCaptureClient,
    IAudioClient,
    IAudioEndpointVolume,
    IAudioRenderClient,
    IDropTarget,
    IFileDialogEvents,
    IFileDialogEventsHandlers,
    IMFMediaBuffer,
    IWICBitmap,
    POINTL,
    activate_audio_interface_async,
    create_pointl,
)


class MyDialogEvents:
    def on_file_ok(self, pfd: DynComValue) -> int | None:
        return 0

    def on_folder_changing(self, pfd: DynComValue, folder: DynComValue) -> int | None:
        return None

    def on_folder_change(self, pfd: DynComValue) -> int | None:
        return None

    def on_selection_change(self, pfd: DynComValue) -> int | None:
        return None

    def on_share_violation(
        self, pfd: DynComValue, psi: DynComValue
    ) -> FDE_SHAREVIOLATION_RESPONSE:
        return FDE_SHAREVIOLATION_RESPONSE.FDESVR_DEFAULT

    def on_type_change(self, pfd: DynComValue) -> int | None:
        return None

    def on_overwrite(
        self, pfd: DynComValue, psi: DynComValue
    ) -> FDE_OVERWRITE_RESPONSE:
        return FDE_OVERWRITE_RESPONSE.FDEOR_DEFAULT


async def check_phase3(
    dialog: FileOpenDialog,
    bmp: IWICBitmap,
    render_client: IAudioRenderClient,
    capture_client: IAudioCaptureClient,
    mf_buf: IMFMediaBuffer,
) -> None:
    proto_ref: IFileDialogEventsHandlers = MyDialogEvents()
    with IFileDialogEvents.implement(proto_ref) as events:
        assert_type(events, IFileDialogEvents)
        assert_type(events.native_value, DynComValue)
        assert_type(events.sink_handle, DynComSinkHandle | None)
        cookie: int = dialog.advise(events)
        dialog.unadvise(cookie)

    ev_desc = IFileDialogEvents.implementation(
        {
            "on_file_ok": lambda pfd: 0,
            "on_folder_changing": lambda pfd, folder: None,
            "on_folder_change": lambda pfd: None,
            "on_selection_change": lambda pfd: None,
            "on_share_violation": lambda pfd, psi: 0,
            "on_type_change": lambda pfd: None,
            "on_overwrite": lambda pfd, psi: 0,
        }
    )
    with IDropTarget.implement(
        {
            "drag_enter": lambda data_obj, key_state, pt, effect: effect,
            "drag_over": lambda key_state, pt, effect: effect,
            "drag_leave": lambda: None,
            "drop": lambda data_obj, key_state, pt, effect: effect,
        },
        ev_desc,
    ) as target:
        assert_type(target, IDropTarget)
        assert_type(target.as_interface(IFileDialogEvents), IFileDialogEvents)
        pt: POINTL = create_pointl()
        _eff = target.drag_over(0, pt, 0)
        _ = _eff

    assert_type(bmp.read_locked_bgra8_copy(0, 0, 4, 2), DynComBitmapCopy)
    render_client.write_frames_copy(b"\x00" * 16)
    render_client.write_silence(4)
    assert_type(capture_client.read_packet_copy(), DynComCapturePacketCopy | None)
    assert_type(mf_buf.read_copy(), bytes)
    mf_buf.replace_copy(b"abcd")

    fut_client: asyncio.Future[IAudioClient] = activate_audio_interface_async(
        "dev", IAudioClient
    )
    client: IAudioClient = await fut_client
    fut_vol: asyncio.Future[IAudioEndpointVolume] = activate_audio_interface_async(
        "dev", IAudioEndpointVolume
    )
    vol: IAudioEndpointVolume = await fut_vol
    _ = (client, vol)
"#,
    )
    .unwrap();

    let negative_file = tmp.path().join("phase3_negative.py");
    fs::write(
        &negative_file,
        r#"from __future__ import annotations

from com import (
    IAudioClient,
    IAudioRenderClient,
    IFileDialogEvents,
    IMFMediaBuffer,
    IWICBitmap,
    activate_audio_interface_async,
)


def check_phase3_errors(
    bmp: IWICBitmap,
    render_client: IAudioRenderClient,
    mf_buf: IMFMediaBuffer,
) -> None:
    IFileDialogEvents.implement({})  # type: ignore[arg-type]
    bmp.read_locked_bgra8_copy(0, 0, 2.5, 2)  # type: ignore[arg-type]
    render_client.write_frames_copy("not-a-buffer")  # type: ignore[arg-type]
    render_client.write_silence(1.5)  # type: ignore[arg-type]
    mf_buf.replace_copy(123)  # type: ignore[arg-type]
    activate_audio_interface_async(123, IAudioClient)  # type: ignore[arg-type]
"#,
    )
    .unwrap();

    let negative_pyright = tmp.path().join("phase3_negative_pyright.py");
    fs::write(
        &negative_pyright,
        r#"from __future__ import annotations

from com import (
    IAudioClient,
    IAudioRenderClient,
    IFileDialogEvents,
    IMFMediaBuffer,
    IWICBitmap,
    activate_audio_interface_async,
)


def check_phase3_errors(
    bmp: IWICBitmap,
    render_client: IAudioRenderClient,
    mf_buf: IMFMediaBuffer,
) -> None:
    IFileDialogEvents.implement({})  # pyright: ignore[reportArgumentType]
    bmp.read_locked_bgra8_copy(0, 0, 2.5, 2)  # pyright: ignore[reportArgumentType]
    render_client.write_frames_copy("not-a-buffer")  # pyright: ignore[reportArgumentType]
    render_client.write_silence(1.5)  # pyright: ignore[reportArgumentType]
    mf_buf.replace_copy(123)  # pyright: ignore[reportArgumentType]
    activate_audio_interface_async(123, IAudioClient)  # pyright: ignore[reportArgumentType]
"#,
    )
    .unwrap();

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
                negative_file.to_str().unwrap(),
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
fn real_win32_python_com_emits_slot_caches_and_fast_paths_fail_closed() {
    let Some(winmd) = resolve_win32_winmd() else {
        return;
    };
    let tmp = support::TempDir::new("py-com-slot-cache-fast-paths");
    let out_dir = tmp.path().join("generated");

    let targets = [
        "Windows.Win32.System.Com.IStream",
        "Windows.Win32.UI.Shell.IShellLinkW",
        "Windows.Win32.UI.Shell.TaskbarList",
        "Windows.Win32.System.Com.IPersistFile",
        "Windows.Win32.System.Com.IMalloc",
        "Windows.Win32.Media.Audio.IAudioClient",
    ]
    .join(",");
    let output = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--class-name",
            &targets,
            "--lang",
            "py",
            "--output",
            out_dir.to_str().unwrap(),
        ])
        .output()
        .expect("invoke dynwinrt-codegen");
    assert!(
        output.status.success(),
        "Failed generating {targets}:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let com_dir = out_dir.join("com");
    let istream = fs::read_to_string(com_dir.join("windows/win32/system/com/i_stream.py")).unwrap();
    assert_eq!(
        istream.matches(".method(").count(),
        1,
        "IStream must only call .method(slot) inside _m_IStream:\n{istream}"
    );
    assert!(istream.contains("_s_IStream: list[DynComMethodHandle | None] = [None] * 14"));
    assert!(istream.contains("(_s_IStream[9] or _m_IStream(9)).invoke_void_hr(self._obj)"));
    assert!(
        istream.contains(
            "(_s_IStream[8] or _m_IStream(8)).invoke_u32_void(self._obj, grf_commit_flags)"
        )
    );
    assert!(
        istream
            .contains("(_s_IStream[6] or _m_IStream(6)).invoke_u64_void(self._obj, lib_new_size)")
    );
    assert!(istream.contains(
        "return (_s_IStream[5] or _m_IStream(5)).invoke_scalar2(self._obj, dlib_move, origin)"
    ));
    assert!(istream.contains(
        "(_s_IStream[10] or _m_IStream(10)).invoke_scalar3(self._obj, lib_offset, cb, lock_type)"
    ));
    assert!(!istream.contains("com.unsafe"));

    let shell_link =
        fs::read_to_string(com_dir.join("windows/win32/ui/shell/i_shell_link_w.py")).unwrap();
    assert_eq!(shell_link.matches(".method(").count(), 1);
    assert!(
        shell_link.contains("return (_s_IShellLinkW[12] or _m_IShellLinkW(12)).get_u16(self._obj)")
    );
    assert!(shell_link.contains(
        "(_s_IShellLinkW[13] or _m_IShellLinkW(13)).invoke_u16_void(self._obj, w_hotkey)"
    ));
    assert!(shell_link.contains(
        "return coerce_enum(SHOW_WINDOW_CMD, (_s_IShellLinkW[14] or _m_IShellLinkW(14)).get_i32(self._obj))"
    ));
    assert!(shell_link.contains(
        "(_s_IShellLinkW[15] or _m_IShellLinkW(15)).invoke_i32_void(self._obj, i_show_cmd)"
    ));

    let persist =
        fs::read_to_string(com_dir.join("windows/win32/system/com/i_persist_file.py")).unwrap();
    assert_eq!(persist.matches(".method(").count(), 1);
    assert!(persist.contains(
        "return (_s_IPersistFile[4] or _m_IPersistFile(4)).invoke_semantic_hr(self._obj)"
    ));

    let malloc = fs::read_to_string(com_dir.join("windows/win32/system/com/i_malloc.py")).unwrap();
    assert_eq!(malloc.matches(".method(").count(), 1);
    assert!(malloc.contains("(_s_IMalloc[8] or _m_IMalloc(8)).invoke_void(self._obj)"));
    assert!(malloc.contains(
        "(_s_IMalloc[6] or _m_IMalloc(6)).invoke(self._obj, [DynComValue.from_data_pointer(None)])"
    ));

    let taskbar3 =
        fs::read_to_string(com_dir.join("windows/win32/ui/shell/i_taskbar_list3.py")).unwrap();
    assert_eq!(taskbar3.matches(".method(").count(), 1);
    assert!(
        taskbar3.contains("(_s_ITaskbarList3[3] or _m_ITaskbarList3(3)).invoke_void_hr(self._obj)")
    );
    assert!(taskbar3.contains(
        "(_s_ITaskbarList3[4] or _m_ITaskbarList3(4)).invoke_handle_void(self._obj, hwnd)"
    ));
    assert!(taskbar3.contains(
        "(_s_ITaskbarList3[10] or _m_ITaskbarList3(10)).invoke_scalar2(self._obj, hwnd, tbp_flags)"
    ));
    assert!(taskbar3.contains(
        "(_s_ITaskbarList3[9] or _m_ITaskbarList3(9)).invoke_scalar3(self._obj, hwnd, ull_completed, ull_total)"
    ));
    assert!(taskbar3.contains(
        "create_com_implementation('ITaskbarList3', 'ea1afb91-9e28-4b86-90e9-9e9f8a5eefaf', _c_ITaskbarList3,"
    ));

    let audio_client =
        fs::read_to_string(com_dir.join("windows/win32/media/audio/i_audio_client.py")).unwrap();
    assert_eq!(audio_client.matches(".method(").count(), 1);
    assert!(
        audio_client
            .contains("return (_s_IAudioClient[4] or _m_IAudioClient(4)).get_u32(self._obj)")
    );
    assert!(
        audio_client
            .contains("return (_s_IAudioClient[5] or _m_IAudioClient(5)).get_i64(self._obj)")
    );
    assert!(
        audio_client
            .contains("(_s_IAudioClient[10] or _m_IAudioClient(10)).invoke_void_hr(self._obj)")
    );
    // Context-effect methods (slots 3 and 14) MUST remain on general .invoke().
    assert!(audio_client.contains("(_s_IAudioClient[3] or _m_IAudioClient(3)).invoke(self._obj,"));
    assert!(
        audio_client
            .contains("_out = (_s_IAudioClient[14] or _m_IAudioClient(14)).invoke(self._obj,")
    );
    assert!(!audio_client.contains("com.unsafe"));
}

#[test]
fn incremental_upgrade_succeeds_for_disjoint_roots_and_fails_closed_for_partial_overlapping_roots()
{
    let Some(winmd) = resolve_win32_winmd() else {
        return;
    };
    let tmp = support::TempDir::new("py-com-incremental-upgrade");

    // 1. Disjoint-root incremental upgrade: existing pre-P8 root (`IMalloc`) +
    //    newly generated unrelated P8 root (`IStream`) in the same output dir
    //    succeeds cleanly because `_com_runtime.py` & `_com_runtime.pyi` are
    //    byte-identical across pre-P8 and P8.
    let disjoint_out = tmp.path().join("disjoint");
    let gen_malloc = Command::new(codegen_bin())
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
            disjoint_out.to_str().unwrap(),
        ])
        .output()
        .expect("generate initial IMalloc");
    assert!(
        gen_malloc.status.success(),
        "initial IMalloc failed:\n{}",
        String::from_utf8_lossy(&gen_malloc.stderr)
    );
    let malloc_py_path = disjoint_out.join("com/windows/win32/system/com/i_malloc.py");
    let pre_p8_malloc = "# Generated by dynwinrt-codegen — do not edit\n# pre-p8 IMalloc marker\n";
    fs::write(&malloc_py_path, pre_p8_malloc).unwrap();
    let runtime_before = fs::read(disjoint_out.join("com/_com_runtime.py")).unwrap();
    let runtime_pyi_before = fs::read(disjoint_out.join("com/_com_runtime.pyi")).unwrap();

    let gen_stream = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--namespace",
            "Windows.Win32.System.Com",
            "--class-name",
            "IStream",
            "--lang",
            "py",
            "--output",
            disjoint_out.to_str().unwrap(),
        ])
        .output()
        .expect("incrementally generate disjoint IStream");
    assert!(
        gen_stream.status.success(),
        "disjoint incremental upgrade failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&gen_stream.stdout),
        String::from_utf8_lossy(&gen_stream.stderr)
    );
    assert_eq!(
        fs::read_to_string(&malloc_py_path).unwrap(),
        pre_p8_malloc,
        "retained disjoint root module must remain untouched"
    );
    assert_eq!(
        fs::read(disjoint_out.join("com/_com_runtime.py")).unwrap(),
        runtime_before
    );
    assert_eq!(
        fs::read(disjoint_out.join("com/_com_runtime.pyi")).unwrap(),
        runtime_pyi_before
    );
    let stream_py =
        fs::read_to_string(disjoint_out.join("com/windows/win32/system/com/i_stream.py")).unwrap();
    assert!(stream_py.contains("_s_IStream: list[DynComMethodHandle | None] = [None] * 14"));
    let disjoint_manifest: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(disjoint_out.join("com/.dynwinrt-com-py-manifest.json")).unwrap(),
    )
    .unwrap();
    assert!(disjoint_manifest["roots"]["Windows.Win32.System.Com.IMalloc"].is_array());
    assert!(disjoint_manifest["roots"]["Windows.Win32.System.Com.IStream"].is_array());

    // 2. Overlapping-root partial regeneration: `FileOpenDialog` and `IFileOpenDialog`
    //    both own `windows/win32/ui/shell/i_file_open_dialog.py`. Regenerating ONLY
    //    `IFileOpenDialog` when the shared module holds pre-P8 bytes must fail closed
    //    and roll back cleanly; regenerating both owning roots together succeeds.
    let overlap_out = tmp.path().join("overlap");
    let gen_both = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--class-name",
            "Windows.Win32.UI.Shell.FileOpenDialog,Windows.Win32.UI.Shell.IFileOpenDialog",
            "--lang",
            "py",
            "--output",
            overlap_out.to_str().unwrap(),
        ])
        .output()
        .expect("generate FileOpenDialog + IFileOpenDialog");
    assert!(
        gen_both.status.success(),
        "initial FileOpenDialog + IFileOpenDialog failed:\n{}",
        String::from_utf8_lossy(&gen_both.stderr)
    );
    let shared_iface_path = overlap_out.join("com/windows/win32/ui/shell/i_file_open_dialog.py");
    let manifest_path = overlap_out.join("com/.dynwinrt-com-py-manifest.json");
    let pre_p8_shared =
        "# Generated by dynwinrt-codegen — do not edit\n# pre-p8 IFileOpenDialog bytes\n";
    fs::write(&shared_iface_path, pre_p8_shared).unwrap();
    let manifest_before = fs::read(&manifest_path).unwrap();

    // 2a. Partial regeneration of only `IFileOpenDialog` fails closed with clean rollback.
    let partial = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--namespace",
            "Windows.Win32.UI.Shell",
            "--class-name",
            "IFileOpenDialog",
            "--lang",
            "py",
            "--output",
            overlap_out.to_str().unwrap(),
        ])
        .output()
        .expect("partial overlapping regeneration");
    assert!(
        !partial.status.success(),
        "partial regeneration of overlapping root with differing shared bytes must fail closed"
    );
    let partial_err = String::from_utf8_lossy(&partial.stderr);
    assert!(
        partial_err.contains("Cannot overwrite shared Python COM path")
            && partial_err.contains("i_file_open_dialog.py")
            && partial_err.contains("Windows.Win32.UI.Shell.FileOpenDialog"),
        "expected shared-path ownership diagnostic naming FileOpenDialog:\n{partial_err}"
    );
    assert_eq!(
        fs::read_to_string(&shared_iface_path).unwrap(),
        pre_p8_shared,
        "failed partial regeneration must roll back and preserve prior bytes"
    );
    assert_eq!(
        fs::read(&manifest_path).unwrap(),
        manifest_before,
        "failed partial regeneration must leave manifest untouched"
    );

    // 2b. Joint regeneration of all overlapping owning roots succeeds cleanly.
    let joint = Command::new(codegen_bin())
        .args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--class-name",
            "Windows.Win32.UI.Shell.FileOpenDialog,Windows.Win32.UI.Shell.IFileOpenDialog",
            "--lang",
            "py",
            "--output",
            overlap_out.to_str().unwrap(),
        ])
        .output()
        .expect("joint overlapping regeneration");
    assert!(
        joint.status.success(),
        "joint overlapping regeneration failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&joint.stdout),
        String::from_utf8_lossy(&joint.stderr)
    );
    let upgraded_shared = fs::read_to_string(&shared_iface_path).unwrap();
    assert!(
        upgraded_shared.contains("_s_IFileOpenDialog: list[DynComMethodHandle | None] = [None] *"),
        "joint regeneration must upgrade shared interface module to P8 slot caching:\n{upgraded_shared}"
    );
}
