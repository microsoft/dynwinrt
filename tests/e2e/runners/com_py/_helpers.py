# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Shared helpers for stock-Windows Python Classic COM E2E runners."""

from __future__ import annotations

import argparse
from collections.abc import Iterator
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
import os
from pathlib import Path
import shutil
import sys
import tempfile
import time
import uuid

_WS_POPUP = 0x80000000

_LRESULT = getattr(wintypes, "LRESULT", ctypes.c_ssize_t)
_WNDPROC = ctypes.WINFUNCTYPE(
    _LRESULT,
    wintypes.HWND,
    wintypes.UINT,
    wintypes.WPARAM,
    wintypes.LPARAM,
)


class _WNDCLASSEXW(ctypes.Structure):
    _fields_ = [
        ("cbSize", wintypes.UINT),
        ("style", wintypes.UINT),
        ("lpfnWndProc", _WNDPROC),
        ("cbClsExtra", ctypes.c_int),
        ("cbWndExtra", ctypes.c_int),
        ("hInstance", wintypes.HINSTANCE),
        ("hIcon", wintypes.HICON),
        ("hCursor", wintypes.HANDLE),
        ("hbrBackground", wintypes.HBRUSH),
        ("lpszMenuName", wintypes.LPCWSTR),
        ("lpszClassName", wintypes.LPCWSTR),
        ("hIconSm", wintypes.HICON),
    ]


def setup_generated_imports(*, with_winrt: bool = False) -> argparse.Namespace:
    parser = argparse.ArgumentParser()
    parser.add_argument("--generated", required=True, help="Generated COM output root")
    if with_winrt:
        parser.add_argument(
            "--winrt-generated",
            required=True,
            help="Generated WinRT project root (contains src/)",
        )
    args = parser.parse_args()
    com_root = str(Path(args.generated).resolve())
    if com_root not in sys.path:
        sys.path.insert(0, com_root)
    if with_winrt:
        winrt_src = str((Path(args.winrt_generated).resolve() / "src"))
        if winrt_src not in sys.path:
            sys.path.insert(0, winrt_src)
    return args


def make_capsule(raw_ptr: int, name: bytes) -> object:
    """Wrap a non-null native COM interface pointer in a named PyCapsule."""
    if not raw_ptr:
        raise ValueError("Cannot create PyCapsule from NULL pointer")
    new_cap = ctypes.pythonapi.PyCapsule_New
    new_cap.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_void_p]
    new_cap.restype = ctypes.py_object
    return new_cap(ctypes.c_void_p(raw_ptr), name, None)


@contextmanager
def temp_directory() -> Iterator[Path]:
    """Temporary directory with brief Windows WinError 32 retry on teardown."""
    path = Path(tempfile.mkdtemp(prefix="dynwinrt_com_py_"))
    try:
        yield path
    finally:
        for attempt in range(10):
            try:
                shutil.rmtree(path)
                break
            except PermissionError:
                if attempt == 9:
                    shutil.rmtree(path, ignore_errors=True)
                else:
                    time.sleep(0.1)


@contextmanager
def test_hwnd() -> Iterator[int]:
    """Create and destroy a process-owned hidden top-level HWND using stock user32."""
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    user32 = ctypes.WinDLL("user32", use_last_error=True)

    kernel32.GetModuleHandleW.argtypes = [wintypes.LPCWSTR]
    kernel32.GetModuleHandleW.restype = wintypes.HMODULE

    user32.DefWindowProcW.argtypes = [
        wintypes.HWND,
        wintypes.UINT,
        wintypes.WPARAM,
        wintypes.LPARAM,
    ]
    user32.DefWindowProcW.restype = _LRESULT

    user32.RegisterClassExW.argtypes = [ctypes.POINTER(_WNDCLASSEXW)]
    user32.RegisterClassExW.restype = wintypes.ATOM

    user32.UnregisterClassW.argtypes = [wintypes.LPCWSTR, wintypes.HINSTANCE]
    user32.UnregisterClassW.restype = wintypes.BOOL

    user32.CreateWindowExW.argtypes = [
        wintypes.DWORD,
        wintypes.LPCWSTR,
        wintypes.LPCWSTR,
        wintypes.DWORD,
        ctypes.c_int,
        ctypes.c_int,
        ctypes.c_int,
        ctypes.c_int,
        wintypes.HWND,
        wintypes.HMENU,
        wintypes.HINSTANCE,
        wintypes.LPVOID,
    ]
    user32.CreateWindowExW.restype = wintypes.HWND

    user32.DestroyWindow.argtypes = [wintypes.HWND]
    user32.DestroyWindow.restype = wintypes.BOOL

    hinstance = kernel32.GetModuleHandleW(None)
    class_name = f"DynWinRtComPyE2E_{os.getpid()}_{uuid.uuid4().hex}"

    # Keep the callback alive for the entire window lifetime.
    wndproc = _WNDPROC(lambda hwnd, msg, wp, lp: user32.DefWindowProcW(hwnd, msg, wp, lp))

    wc = _WNDCLASSEXW()
    wc.cbSize = ctypes.sizeof(_WNDCLASSEXW)
    wc.lpfnWndProc = wndproc
    wc.hInstance = hinstance
    wc.lpszClassName = class_name

    atom = user32.RegisterClassExW(ctypes.byref(wc))
    if not atom:
        raise ctypes.WinError(ctypes.get_last_error())

    hwnd = 0
    try:
        hwnd = int(
            user32.CreateWindowExW(
                0,
                class_name,
                "dynwinrt com-py e2e",
                _WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                hinstance,
                None,
            )
            or 0
        )
        if not hwnd:
            raise ctypes.WinError(ctypes.get_last_error())
        yield hwnd
    finally:
        if hwnd:
            user32.DestroyWindow(hwnd)
        user32.UnregisterClassW(class_name, hinstance)
