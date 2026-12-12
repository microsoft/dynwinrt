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
