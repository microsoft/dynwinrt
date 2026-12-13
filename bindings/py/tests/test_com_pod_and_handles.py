# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""W8-3 tests: live nested/array POD sub-views, PEP 3118 export locking through
sub-views, sub-view release isolation, and 35 NewType branded Win32 handle exports."""

from __future__ import annotations

import importlib.util
import json
import os
import shutil
import struct
import subprocess
import sys
import threading
from pathlib import Path

import pytest

import dynwinrt
import dynwinrt.com as com
import dynwinrt.com.abi as com_abi
import dynwinrt.com.unsafe as com_unsafe
from dynwinrt.com import (
    DPI_AWARENESS_CONTEXT,
    HANDLE,
    HACCEL,
    HBITMAP,
    HBRUSH,
    HCURSOR,
    HDC,
    HDESK,
    HDWP,
    HENHMETAFILE,
    HFILE,
    HFONT,
    HGDIOBJ,
    HGLOBAL,
    HHOOK,
    HICON,
    HIMAGELIST,
    HINSTANCE,
    HKEY,
    HKL,
    HLOCAL,
    HMENU,
    HMETAFILE,
    HMODULE,
    HMONITOR,
    HPALETTE,
    HPEN,
    HRAWINPUT,
    HRGN,
    HRSRC,
    HTHEME,
    HWND,
    HWINSTA,
    SC_HANDLE,
    SERVICE_STATUS_HANDLE,
    DynComNativeStruct,
    DynComNativeStructArray,
)

_POINT_LAYOUT = {
    "size": 8,
    "alignment": 4,
    "fields": [
        {"name": "x", "offset": 0, "count": 1, "type": {"kind": "i32"}},
        {"name": "y", "offset": 4, "count": 1, "type": {"kind": "i32"}},
    ],
}

_RECT_PAIR_LAYOUT = {
    "size": 24,
    "alignment": 4,
    "fields": [
        {"name": "cbSize", "offset": 0, "count": 1, "type": {"kind": "u32"}},
        {"name": "flags", "offset": 4, "count": 1, "type": {"kind": "u32"}},
        {
            "name": "origin",
            "offset": 8,
            "count": 1,
            "type": {
                "kind": "struct",
                "name": "Windows.Win32.Foundation.POINT",
                "layout": _POINT_LAYOUT,
            },
        },
        {
            "name": "extent",
            "offset": 16,
            "count": 1,
            "type": {
                "kind": "struct",
                "name": "Windows.Win32.Foundation.POINT",
                "layout": _POINT_LAYOUT,
            },
        },
    ],
}

_RECT_PAIR_DESCRIPTOR = json.dumps(
    {
        "name": "Test.RectPair",
        "initializers": [{"kind": "sizeOfLayout", "field": "cbSize"}],
        "x86": _RECT_PAIR_LAYOUT,
        "x64": _RECT_PAIR_LAYOUT,
        "arm64": _RECT_PAIR_LAYOUT,
    }
)

_ALL_35_HANDLES = (
    "HANDLE",
    "HWND",
    "HACCEL",
    "HBITMAP",
    "HBRUSH",
    "HCURSOR",
    "HDC",
    "HDESK",
    "HDWP",
    "HENHMETAFILE",
    "HFILE",
    "HFONT",
    "HGDIOBJ",
    "HGLOBAL",
    "HHOOK",
    "HICON",
    "HIMAGELIST",
    "HINSTANCE",
    "HKEY",
    "HKL",
    "HLOCAL",
    "HMENU",
    "HMETAFILE",
    "HMODULE",
    "HMONITOR",
    "HPALETTE",
    "HPEN",
    "HRAWINPUT",
    "HRGN",
    "HRSRC",
    "HTHEME",
    "HWINSTA",
    "SC_HANDLE",
    "SERVICE_STATUS_HANDLE",
    "DPI_AWARENESS_CONTEXT",
)


def test_all_35_newtype_handles_exported_only_on_dynwinrt_com() -> None:
    assert len(_ALL_35_HANDLES) == 35
    com_all = set(com.__all__)
    abi_all = set(com_abi.__all__)
    unsafe_all = set(com_unsafe.__all__)
    root_all = set(dynwinrt.__all__)
    native_mod = getattr(dynwinrt, "dynwinrt", None)
    if native_mod is not None and hasattr(native_mod, "__all__"):
        root_all |= set(native_mod.__all__)

    for name in _ALL_35_HANDLES:
        assert name in com_all, f"{name} missing from dynwinrt.com.__all__"
        assert name not in abi_all
        assert name not in unsafe_all
        assert name not in root_all
        fn = getattr(com, name)
        assert fn(1234) == 1234

    # Smoke-check imported NewType callables are zero-cost identities.
    assert HWND(42) == 42
    assert HICON(99) == 99
    assert HBITMAP(7) == 7
    assert all(
        callable(fn)
        for fn in (
            HANDLE,
            HACCEL,
            HBRUSH,
            HCURSOR,
            HDC,
            HDESK,
            HDWP,
            HENHMETAFILE,
            HFILE,
            HFONT,
            HGDIOBJ,
            HGLOBAL,
            HHOOK,
            HIMAGELIST,
            HINSTANCE,
            HKEY,
            HKL,
            HLOCAL,
            HMENU,
            HMETAFILE,
            HMODULE,
            HMONITOR,
            HPALETTE,
            HPEN,
            HRAWINPUT,
            HRGN,
            HRSRC,
            HTHEME,
            HWINSTA,
            SC_HANDLE,
            SERVICE_STATUS_HANDLE,
            DPI_AWARENESS_CONTEXT,
        )
    )


def test_nested_struct_live_subview_mutates_parent_in_place_and_detaches_safely() -> None:
    with DynComNativeStruct(_RECT_PAIR_DESCRIPTOR) as outer:
        assert outer["cbSize"] == 24
        origin = outer["origin"]
        assert isinstance(origin, DynComNativeStruct)
        origin["x"] = -42
        origin["y"] = 1337

        # Parent native bytes reflect the sub-view mutation immediately!
        assert outer.to_bytes() == struct.pack("<IIiiii", 24, 0, -42, 1337, 0, 0)

        # Second sub-view via get_nested_struct_view sees the exact same live bytes!
        origin2 = outer.get_nested_struct_view("origin")
        assert origin2["x"] == -42
        origin2["x"] = 77
        assert origin["x"] == 77
        assert outer.to_bytes()[8:12] == struct.pack("<i", 77)

        # Releasing a sub-view detaches only that handle; parent & sibling view stay alive!
        origin.release()
        assert origin.is_released
        assert not outer.is_released
        assert not origin2.is_released
        with pytest.raises(RuntimeError):
            _ = origin["x"]
        assert origin2["x"] == 77

        # Cloning a sub-view creates a detached standalone copy.
        detached = origin2.clone()
        detached["x"] = 999
        assert origin2["x"] == 77
        assert detached["x"] == 999
        detached.release()

        # Self-assignment via live sub-view does not deadlock.
        outer["extent"] = origin2
        assert outer["extent"]["x"] == 77
        assert outer["extent"]["y"] == 1337

    # Releasing parent immediately invalidates remaining live sub-views!
    assert outer.is_released
    assert origin2.is_released
    with pytest.raises(RuntimeError):
        _ = origin2["x"]


def test_array_element_and_nested_live_subviews_respect_pep3118_memoryview_lock() -> None:
    with DynComNativeStructArray(_RECT_PAIR_DESCRIPTOR, 2) as arr:
        elem0 = arr[0]
        elem1 = arr[1]
        assert elem0["cbSize"] == 24
        assert elem1["cbSize"] == 24

        # Mutate nested field through live array element sub-view!
        elem1["origin"]["x"] = 555
        elem1["origin"]["y"] = -666
        assert arr.to_bytes()[24 + 8 : 24 + 16] == struct.pack("<ii", 555, -666)

        # Releasing element view does NOT release the parent array!
        elem0.release()
        assert elem0.is_released
        assert not arr.is_released
        assert arr[1]["origin"]["x"] == 555

        # Self/cross-element assignment via live sub-views does not deadlock.
        arr[0] = elem1
        assert arr[0]["origin"]["x"] == 555
        arr[0] = arr[0]
        assert arr[0]["origin"]["x"] == 555

        # Open PEP 3118 memoryview -> blocks writes through ALL live sub-views!
        nested = elem1.get_nested_struct_view("origin")
        mv = memoryview(arr)
        try:
            with pytest.raises(BufferError):
                elem1["flags"] = 1
            with pytest.raises(BufferError):
                nested["x"] = 1
        finally:
            mv.release()

        # Once memoryview is closed, live sub-view mutation succeeds again!
        nested["x"] = 888
        assert arr[1]["origin"]["x"] == 888

    assert arr.is_released
    assert elem1.is_released
    assert nested.is_released
    with pytest.raises(RuntimeError):
        _ = nested["x"]


def test_free_threaded_concurrent_subview_mutations() -> None:
    with DynComNativeStructArray(_RECT_PAIR_DESCRIPTOR, 4) as arr:
        errors: list[BaseException] = []

        def worker(idx: int) -> None:
            try:
                elem = arr[idx]
                origin = elem.get_nested_struct_view("origin")
                for n in range(1, 50):
                    origin["x"] = idx * 1000 + n
                    origin["y"] = -(idx * 1000 + n)
                    assert origin["x"] == idx * 1000 + n
            except BaseException as exc:  # noqa: BLE001
                errors.append(exc)

        threads = [threading.Thread(target=worker, args=(i,)) for i in range(4)]
        for t in threads:
            t.start()
        for t in threads:
            t.join(timeout=15)
        assert not errors, errors
        for idx in range(4):
            assert arr[idx]["origin"]["x"] == idx * 1000 + 49
            assert arr[idx]["origin"]["y"] == -(idx * 1000 + 49)


_HANDLE_POSITIVE_SOURCE = """from __future__ import annotations
from typing import assert_type
from dynwinrt.com import (
    DynComOwnedHandle,
    HBITMAP,
    HBRUSH,
    HGDIOBJ,
    HICON,
    HINSTANCE,
    HMODULE,
    HWND,
)

def take_hwnd(h: HWND) -> HWND:
    return h

def take_gdi(h: HGDIOBJ | HBITMAP | HBRUSH) -> None:
    _ = h

def take_mod(h: HMODULE | HINSTANCE) -> None:
    _ = h

def check(
    hwnd: HWND,
    hicon: HICON,
    owned_bmp: DynComOwnedHandle[HBITMAP],
    owned_default: DynComOwnedHandle,
    hmod: HMODULE,
    hinst: HINSTANCE,
) -> None:
    assert_type(take_hwnd(hwnd), HWND)
    assert_type(take_hwnd(HWND(0)), HWND)
    assert_type(owned_bmp.value, HBITMAP)
    assert_type(owned_default.value, int)
    take_gdi(owned_bmp.value)
    take_mod(hmod)
    take_mod(hinst)
    _ = hicon
"""


def _resolve_pyright_command() -> list[str] | None:
    env_pyright = os.environ.get("DYNWINRT_PYRIGHT", "").strip()
    if env_pyright:
        return [env_pyright]
    for candidate_name in ("pyright.exe", "pyright"):
        sibling = Path(sys.executable).with_name(candidate_name)
        if sibling.is_file():
            return [str(sibling)]
    which_pyright = shutil.which("pyright")
    if which_pyright:
        return [which_pyright]
    if importlib.util.find_spec("pyright") is not None:
        return [sys.executable, "-m", "pyright"]
    return None


def test_newtype_handles_and_generic_owned_handle_typecheck_with_mypy(
    tmp_path: Path,
) -> None:
    if importlib.util.find_spec("mypy") is None:
        if os.environ.get("DYNWINRT_REQUIRE_MYPY") == "1":
            pytest.fail("DYNWINRT_REQUIRE_MYPY=1 is set, but mypy is not installed")
        pytest.skip("mypy is not installed in this Python environment")

    pos = tmp_path / "handles_positive.py"
    pos.write_text(_HANDLE_POSITIVE_SOURCE, encoding="utf-8")

    neg_mypy = tmp_path / "handles_negative_mypy.py"
    neg_mypy.write_text(
        """from __future__ import annotations
from dynwinrt.com import DynComOwnedHandle, HBITMAP, HICON, HWND

def take_hwnd(h: HWND) -> None:
    _ = h

def check(hicon: HICON, hbmp: HBITMAP, owned_bmp: DynComOwnedHandle[HBITMAP]) -> None:
    take_hwnd(hicon)  # type: ignore[arg-type]
    take_hwnd(hbmp)  # type: ignore[arg-type]
    take_hwnd(owned_bmp.value)  # type: ignore[arg-type]
    take_hwnd(123)  # type: ignore[arg-type]
""",
        encoding="utf-8",
    )

    mypy_res = subprocess.run(
        [
            sys.executable,
            "-m",
            "mypy",
            "--strict",
            "--warn-unused-ignores",
            "--no-incremental",
            "--cache-dir",
            str(tmp_path / "mypy_cache"),
            str(pos),
            str(neg_mypy),
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    assert mypy_res.returncode == 0, f"mypy failed:\n{mypy_res.stdout}\n{mypy_res.stderr}"


def test_newtype_handles_and_generic_owned_handle_typecheck_with_pyright(
    tmp_path: Path,
) -> None:
    pyright_cmd = _resolve_pyright_command()
    if pyright_cmd is None:
        if os.environ.get("DYNWINRT_REQUIRE_PYRIGHT") == "1":
            pytest.fail("DYNWINRT_REQUIRE_PYRIGHT=1 is set, but pyright is not installed")
        pytest.skip("pyright is not installed in this Python environment")

    pos = tmp_path / "handles_positive.py"
    pos.write_text(_HANDLE_POSITIVE_SOURCE, encoding="utf-8")

    neg_pyright = tmp_path / "handles_negative_pyright.py"
    neg_pyright.write_text(
        """from __future__ import annotations
from dynwinrt.com import DynComOwnedHandle, HBITMAP, HICON, HWND

def take_hwnd(h: HWND) -> None:
    _ = h

def check(hicon: HICON, hbmp: HBITMAP, owned_bmp: DynComOwnedHandle[HBITMAP]) -> None:
    take_hwnd(hicon)  # pyright: ignore[reportArgumentType]
    take_hwnd(hbmp)  # pyright: ignore[reportArgumentType]
    take_hwnd(owned_bmp.value)  # pyright: ignore[reportArgumentType]
    take_hwnd(123)  # pyright: ignore[reportArgumentType]
""",
        encoding="utf-8",
    )

    cfg = tmp_path / "pyrightconfig.json"
    cfg.write_text(
        json.dumps(
            {
                "extraPaths": [str(Path(dynwinrt.__file__).resolve().parent.parent)],
                "typeCheckingMode": "strict",
                "reportUnnecessaryTypeIgnoreComment": True,
            }
        ),
        encoding="utf-8",
    )
    pyright_res = subprocess.run(
        [*pyright_cmd, "-p", str(cfg), str(pos), str(neg_pyright)],
        capture_output=True,
        text=True,
        check=False,
    )
    assert pyright_res.returncode == 0, (
        f"pyright failed:\n{pyright_res.stdout}\n{pyright_res.stderr}"
    )


_SCALAR_UNION_DESCRIPTOR = json.dumps(
    {
        "name": "Test.ScalarUnion",
        "x86": {
            "size": 8,
            "alignment": 8,
            "fields": [
                {"name": "as_u64", "count": 1, "type": {"kind": "u64"}},
                {"name": "as_i32", "count": 1, "type": {"kind": "i32"}},
                {"name": "as_bytes", "count": 8, "type": {"kind": "u8"}},
            ],
        },
        "x64": {
            "size": 8,
            "alignment": 8,
            "fields": [
                {"name": "as_u64", "count": 1, "type": {"kind": "u64"}},
                {"name": "as_i32", "count": 1, "type": {"kind": "i32"}},
                {"name": "as_bytes", "count": 8, "type": {"kind": "u8"}},
            ],
        },
        "arm64": {
            "size": 8,
            "alignment": 8,
            "fields": [
                {"name": "as_u64", "count": 1, "type": {"kind": "u64"}},
                {"name": "as_i32", "count": 1, "type": {"kind": "i32"}},
                {"name": "as_bytes", "count": 8, "type": {"kind": "u8"}},
            ],
        },
    }
)

_ALT_UNION_DESCRIPTOR = json.dumps(
    {
        "name": "Test.AltUnion",
        "x86": {
            "size": 8,
            "alignment": 8,
            "fields": [
                {"name": "as_f64", "count": 1, "type": {"kind": "f64"}},
                {"name": "as_i32", "count": 1, "type": {"kind": "i32"}},
            ],
        },
        "x64": {
            "size": 8,
            "alignment": 8,
            "fields": [
                {"name": "as_f64", "count": 1, "type": {"kind": "f64"}},
                {"name": "as_i32", "count": 1, "type": {"kind": "i32"}},
            ],
        },
        "arm64": {
            "size": 8,
            "alignment": 8,
            "fields": [
                {"name": "as_f64", "count": 1, "type": {"kind": "f64"}},
                {"name": "as_i32", "count": 1, "type": {"kind": "i32"}},
            ],
        },
    }
)

_RECT_DESCRIPTOR = json.dumps(
    {
        "name": "Windows.Win32.Foundation.RECT",
        "x86": {
            "size": 16,
            "alignment": 4,
            "fields": [
                {"name": "left", "offset": 0, "count": 1, "type": {"kind": "i32"}},
                {"name": "top", "offset": 4, "count": 1, "type": {"kind": "i32"}},
                {"name": "right", "offset": 8, "count": 1, "type": {"kind": "i32"}},
                {"name": "bottom", "offset": 12, "count": 1, "type": {"kind": "i32"}},
            ],
        },
        "x64": {
            "size": 16,
            "alignment": 4,
            "fields": [
                {"name": "left", "offset": 0, "count": 1, "type": {"kind": "i32"}},
                {"name": "top", "offset": 4, "count": 1, "type": {"kind": "i32"}},
                {"name": "right", "offset": 8, "count": 1, "type": {"kind": "i32"}},
                {"name": "bottom", "offset": 12, "count": 1, "type": {"kind": "i32"}},
            ],
        },
        "arm64": {
            "size": 16,
            "alignment": 4,
            "fields": [
                {"name": "left", "offset": 0, "count": 1, "type": {"kind": "i32"}},
                {"name": "top", "offset": 4, "count": 1, "type": {"kind": "i32"}},
                {"name": "right", "offset": 8, "count": 1, "type": {"kind": "i32"}},
                {"name": "bottom", "offset": 12, "count": 1, "type": {"kind": "i32"}},
            ],
        },
    }
)


def test_union_atomic_require_active_and_concurrent_variant_switching() -> None:
    with com.DynComNativeUnion(_SCALAR_UNION_DESCRIPTOR, "as_u64") as u:
        u.set_field("as_u64", 0x1122334455667788)
        assert u.get_field("as_u64", require_active=True) == 0x1122334455667788
        # Explicit raw reinterpretation remains opt-in (default require_active=False)
        assert u.get_field("as_bytes") == [0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11]
        # Atomic active-field guard rejects inactive variant reads
        with pytest.raises(ValueError, match="active_field"):
            u.get_field("as_i32", require_active=True)

        # Free-threaded race stress: concurrent writers switch between two sentinel
        # variants while readers use require_active=True; no reader may ever observe
        # the other variant's bytes decoded as the requested variant.
        errors: list[BaseException] = []
        stop = threading.Event()
        u64_sentinel = 0x55AA55AA55AA55AA
        i32_sentinel = -123456789
        u.set_field("as_u64", u64_sentinel)

        def writer() -> None:
            try:
                for _ in range(400):
                    u.set_field("as_u64", u64_sentinel)
                    u.set_field("as_i32", i32_sentinel)
            except BaseException as exc:  # noqa: BLE001
                errors.append(exc)
            finally:
                stop.set()

        def reader(field: str, expected: int) -> None:
            try:
                while not stop.is_set():
                    try:
                        val = u.get_field(field, require_active=True)
                    except ValueError:
                        continue
                    if val != expected:
                        raise AssertionError(
                            f"Torn/TOCTOU union read for {field}: got {val!r}, expected {expected!r}"
                        )
            except BaseException as exc:  # noqa: BLE001
                errors.append(exc)

        t_w = threading.Thread(target=writer)
        t_r1 = threading.Thread(target=reader, args=("as_u64", u64_sentinel))
        t_r2 = threading.Thread(target=reader, args=("as_i32", i32_sentinel))
        for t in (t_r1, t_r2, t_w):
            t.start()
        for t in (t_w, t_r1, t_r2):
            t.join(timeout=15)
        assert not errors, errors


def test_size_of_layout_immutable_via_native_struct_and_assert_layout_checks() -> None:
    with (
        DynComNativeStruct(_RECT_PAIR_DESCRIPTOR) as sized,
        DynComNativeStruct(_RECT_DESCRIPTOR) as rect,
        DynComNativeStructArray(_RECT_PAIR_DESCRIPTOR, 2) as sized_arr,
        DynComNativeStructArray(_RECT_DESCRIPTOR, 2) as rect_arr,
        com.DynComNativeUnion(_SCALAR_UNION_DESCRIPTOR, "as_u64") as u1,
        com.DynComNativeUnion(_ALT_UNION_DESCRIPTOR, "as_f64") as u2,
    ):
        # sizeOfLayout enforcement in DynComNativeStruct.set_field / __setitem__
        assert sized["cbSize"] == 24
        with pytest.raises(ValueError, match="sizeOfLayout"):
            sized.set_field("cbSize", 8)
        with pytest.raises(ValueError, match="sizeOfLayout"):
            sized["cbSize"] = 8
        with pytest.raises(ValueError, match="sizeOfLayout"):
            sized.set_field(0, 8)
        with pytest.raises(ValueError, match="sizeOfLayout"):
            sized.set_field(-4, 8)
        assert sized["cbSize"] == 24
        # Sub-view inside array also enforces sizeOfLayout
        elem0 = sized_arr[0]
        with pytest.raises(ValueError, match="sizeOfLayout"):
            elem0.set_field("cbSize", 8)
        assert elem0["cbSize"] == 24

        # Nominal layout verification on struct, array, and union (exact layout match)
        sized.assert_layout(_RECT_PAIR_DESCRIPTOR)
        elem0.assert_layout(_RECT_PAIR_DESCRIPTOR)
        rect.assert_layout(_RECT_DESCRIPTOR)
        sized_arr.assert_layout(_RECT_PAIR_DESCRIPTOR)
        rect_arr.assert_layout(_RECT_DESCRIPTOR)
        u1.assert_layout(_SCALAR_UNION_DESCRIPTOR)
        u2.assert_layout(_ALT_UNION_DESCRIPTOR)

        with pytest.raises(TypeError, match="layout mismatch"):
            rect.assert_layout(_RECT_PAIR_DESCRIPTOR)
        with pytest.raises(TypeError, match="layout mismatch"):
            sized.assert_layout(_RECT_DESCRIPTOR)
        with pytest.raises(TypeError, match="layout mismatch"):
            rect_arr.assert_layout(_RECT_PAIR_DESCRIPTOR)
        with pytest.raises(TypeError, match="layout mismatch"):
            u1.assert_layout(_ALT_UNION_DESCRIPTOR)


def test_generated_python_pod_from_native_cbstruct_and_pep688_buffer(
    tmp_path: Path,
) -> None:
    repo_root = Path(__file__).resolve().parents[3]
    winmd_env = os.environ.get("DYNWINRT_WIN32_WINMD", "").strip()
    if winmd_env:
        winmd = Path(winmd_env)
        if not winmd.is_file():
            pytest.fail(f"DYNWINRT_WIN32_WINMD points to a missing file: {winmd}")
    else:
        winmd = (
            Path.home()
            / ".nuget"
            / "packages"
            / "Microsoft.Windows.SDK.Win32Metadata.71.0.14-preview"
            / "Windows.Win32.winmd"
        )
    codegen_env_raw = os.environ.get("DYNWINRT_CODEGEN")
    if codegen_env_raw is not None:
        codegen_env = codegen_env_raw.strip()
        if not codegen_env:
            pytest.fail("DYNWINRT_CODEGEN must name a prebuilt dynwinrt-codegen executable")
        codegen_exe = Path(codegen_env)
        if not codegen_exe.is_file():
            pytest.fail(f"DYNWINRT_CODEGEN points to a missing binary: {codegen_exe}")
    else:
        release_exe = repo_root / "target" / "release" / "dynwinrt-codegen.exe"
        debug_exe = repo_root / "target" / "debug" / "dynwinrt-codegen.exe"
        codegen_exe = release_exe if release_exe.is_file() else debug_exe
    if not winmd.is_file() or not codegen_exe.is_file():
        pytest.skip("Win32 winmd or dynwinrt-codegen binary is unavailable")

    out_dir = tmp_path / "gen"
    gen = subprocess.run(
        [
            str(codegen_exe),
            "generate",
            "--lang",
            "py",
            "--winmd",
            str(winmd),
            "--class-name",
            "Windows.Win32.UI.Shell.ITaskbarList3,Windows.Win32.System.Com.IBindCtx",
            "--output",
            str(out_dir),
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    assert gen.returncode == 0, f"codegen failed:\n{gen.stdout}\n{gen.stderr}"

    script = tmp_path / "check_pod.py"
    script.write_text(
        """from __future__ import annotations
import struct
import sys
from com import BIND_OPTS, BIND_OPTSArray, RECT, RECTArray, create_rect_array

# 1. BIND_OPTS cbStruct is read-only both on wrapper and through native_struct.set_field
with BIND_OPTS() as opts:
    assert opts.cb_struct == opts.byte_size == 16
    try:
        opts.native_struct.set_field("cbStruct", 8)
        raise AssertionError("expected ValueError for native_struct.set_field('cbStruct', 8)")
    except ValueError:
        pass
    assert opts.cb_struct == 16

    # 2. Nominal layout mismatch rejected by RECT.from_native(...)
    try:
        RECT.from_native(opts.native_struct)
        raise AssertionError("expected TypeError for RECT.from_native(BIND_OPTS().native_struct)")
    except TypeError:
        pass

with BIND_OPTSArray(2) as opts_arr, create_rect_array(2) as rects:
    # 3. Cross-kind and cross-layout rejections
    for bad in (rects.native_array, 123, None):
        try:
            RECT.from_native(bad)  # type: ignore[arg-type]
            raise AssertionError(f"expected TypeError for RECT.from_native({bad!r})")
        except TypeError:
            pass
    try:
        RECTArray.from_native(opts_arr.native_array)
        raise AssertionError("expected TypeError for RECTArray.from_native(BIND_OPTSArray)")
    except TypeError:
        pass

    # 4. Positive live sub-view identity preserved through RECT.from_native(...)
    live = RECT.from_native(rects.native_array.get(1))
    live.left = 111
    live.bottom = -222
    assert rects[1].left == 111
    assert rects[1].bottom == -222
    assert rects.to_bytes()[16:32] == struct.pack("<iiii", 111, 0, 0, -222)

    # 5. Unconditional C-level buffer protocol on .native_array (Python 3.11+)
    native_mv = memoryview(rects.native_array)
    try:
        assert rects.active_buffer_exports == 1
        assert native_mv.readonly
        assert native_mv.shape == (2,)
        assert native_mv.tobytes() == rects.to_bytes()
    finally:
        native_mv.release()
    assert rects.active_buffer_exports == 0

    # 6. PEP 688 memoryview(create_rect_array(...)) on Python 3.12+
    if sys.version_info >= (3, 12):
        mv = memoryview(rects)
        try:
            assert rects.active_buffer_exports == 1
            assert mv.readonly
            assert mv.shape == (2,)
            assert mv.tobytes() == rects.to_bytes()
            try:
                rects[0].left = 5
                raise AssertionError("expected BufferError while memoryview is open")
            except BufferError:
                pass
        finally:
            mv.release()
        assert rects.active_buffer_exports == 0
        rects[0].left = 5
        assert bytes(rects)[:4] == struct.pack("<i", 5)

print("generated-py-pod-checks-ok")
""",
        encoding="utf-8",
    )
    env = os.environ.copy()
    existing_pypath = env.get("PYTHONPATH", "")
    env["PYTHONPATH"] = f"{out_dir}{os.pathsep}{existing_pypath}" if existing_pypath else str(out_dir)
    res = subprocess.run(
        [sys.executable, str(script)],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode == 0, f"check_pod failed:\n{res.stdout}\n{res.stderr}"
    assert "generated-py-pod-checks-ok" in res.stdout
