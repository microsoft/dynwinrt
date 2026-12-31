# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Comprehensive runtime, asyncio IOCP, concurrency, and strict-typing tests
for the Python Flat Win32 3-layer runtime (dynwinrt.win32 / .abi / .unsafe)."""

from __future__ import annotations

import array
import asyncio
import concurrent.futures
import ctypes
import gc
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import threading
import time
import uuid
import warnings
import weakref

import pytest

import dynwinrt
import dynwinrt.com as com
import dynwinrt.com.abi as com_abi
import dynwinrt.com.unsafe as com_unsafe
import dynwinrt.win32 as win32
from dynwinrt.win32 import (
    DynWin32,
    DynWin32CallError,
    DynWin32CleanupFailure,
    DynWin32NativeStruct,
    DynWin32OverlappedOperation,
    DynWin32Resource,
    DynWin32SubsystemContext,
    DynWin32Value,
    Win32Subsystem,
    init_gdi_plus,
    init_media_foundation,
    init_winsock,
    require_subsystem,
)
import dynwinrt.win32.abi as win32_abi
import dynwinrt.win32.unsafe as win32_unsafe
from dynwinrt.win32.unsafe import DynWin32Unsafe


def test_unsafe_callback_enum_windows():
    for facade in (dynwinrt, win32, win32_abi):
        assert not hasattr(facade, "DynWin32Callback")
        assert not hasattr(facade, "create_callback")
    enumerate_windows = DynWin32Unsafe.bind_unsafe({
        "dll": "user32.dll",
        "entry_point": "EnumWindows",
        "parameters": [{"type": "pointer", "direction": "in"}] * 2,
        "return_type": "bool32",
    })

    def invoke(cb):
        return enumerate_windows.invoke_bool32([
            DynWin32Unsafe.raw_pointer(cb.address), DynWin32Unsafe.raw_pointer(42)
        ])

    calls = []

    def stop(hwnd, data):
        calls.append((hwnd, data))
        cb.release()
        return 0

    params = ["handle", "pointer"]
    with win32_unsafe.create_callback(params, "bool32", stop) as cb:
        assert isinstance(cb, win32_unsafe.DynWin32Callback)
        assert not invoke(cb)
        assert len(calls) == 1 and calls[0][0] and calls[0][1] == 42
        assert cb.is_closed and cb.address == 0 and cb.take_error() is None

    def fail(*args):
        raise ValueError("enumeration failed")

    with win32_unsafe.create_callback(params, "bool32", fail) as failed:
        assert not invoke(failed)
        assert "enumeration failed" in failed.take_error()
        assert failed.take_error() is None
    assert failed.is_closed
    with win32_unsafe.create_callback(params, "bool32", lambda *_: asyncio.sleep(0)) as invalid:
        assert not invoke(invalid)
        assert "awaitable" in invalid.take_error()
    with pytest.raises(OverflowError):
        win32_unsafe.create_callback([], "u8", lambda: 0, fallback=-1)


def test_nested_win32_callback_after_ctypes_detach():
    result = subprocess.run(
        [sys.executable, "-c", """
import ctypes as c
from dynwinrt.win32.unsafe import create_callback
F = c.WINFUNCTYPE(c.c_int32)
with create_callback([], 'i32', lambda: 42) as inner:
    g = F(inner.address)
    with create_callback([], 'i32', lambda: g()) as outer:
        print(F(outer.address)(), outer.take_error(), sep=', ')
"""],
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert result.returncode == 0, result.stderr
    assert result.stdout.strip() == "42, None"


def test_nested_win32_callback_finalizes_after_reentrant_release():
    result = subprocess.run(
        [sys.executable, "-c", """
import ctypes as c
import gc
from dynwinrt.win32.unsafe import create_callback

F = c.WINFUNCTYPE(c.c_int32)
class Handler:
    def __call__(self):
        inner.release()
        if fail:
            raise ValueError("after release")
        return 42
    def __del__(self):
        inner.release()
        print("finalized", flush=True)

for fail in (False, True):
    with create_callback([], "i32", Handler(), fallback=-7) as inner:
        g = F(inner.address)
        with create_callback([], "i32", lambda: g()) as outer:
            value = F(outer.address)()
            error = inner.take_error()
            assert ("after release" in error) if fail else error is None
            gc.collect()
            print(value, outer.take_error(), inner.is_closed, flush=True)
"""],
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert result.returncode == 0, result.stderr
    assert result.stdout.splitlines() == ["finalized", "42 None True", "finalized", "-7 None True"]


def test_callback_foreign_thread_fallback():
    with win32_unsafe.create_callback([], "i32", lambda: 3, fallback=-9) as cb:
        invoke = ctypes.WINFUNCTYPE(ctypes.c_int32)(cb.address)
        assert invoke() == 3
        with concurrent.futures.ThreadPoolExecutor(1) as executor:
            assert executor.submit(invoke).result(timeout=5) == -9
        assert cb.take_error() is None


# ======================================================================
# Shared stock-Windows descriptors & function bindings
# ======================================================================

RECT_DESCRIPTOR = json.dumps(
    {
        "name": "Windows.Win32.Foundation.RECT",
        "kind": "struct",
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

POINT_DESCRIPTOR = json.dumps(
    {
        "name": "Windows.Win32.Foundation.POINT",
        "kind": "struct",
        "x86": {
            "size": 8,
            "alignment": 4,
            "fields": [
                {"name": "x", "offset": 0, "count": 1, "type": {"kind": "i32"}},
                {"name": "y", "offset": 4, "count": 1, "type": {"kind": "i32"}},
            ],
        },
        "x64": {
            "size": 8,
            "alignment": 4,
            "fields": [
                {"name": "x", "offset": 0, "count": 1, "type": {"kind": "i32"}},
                {"name": "y", "offset": 4, "count": 1, "type": {"kind": "i32"}},
            ],
        },
        "arm64": {
            "size": 8,
            "alignment": 4,
            "fields": [
                {"name": "x", "offset": 0, "count": 1, "type": {"kind": "i32"}},
                {"name": "y", "offset": 4, "count": 1, "type": {"kind": "i32"}},
            ],
        },
    }
)

UTF16_STRUCT_DESCRIPTOR = json.dumps(
    {
        "name": "Test.Utf16Label",
        "kind": "struct",
        "x86": {
            "size": 20,
            "alignment": 4,
            "fields": [
                {"name": "id", "offset": 0, "count": 1, "type": {"kind": "u32"}},
                {"name": "label", "offset": 4, "count": 8, "type": {"kind": "u16"}},
            ],
        },
        "x64": {
            "size": 20,
            "alignment": 4,
            "fields": [
                {"name": "id", "offset": 0, "count": 1, "type": {"kind": "u32"}},
                {"name": "label", "offset": 4, "count": 8, "type": {"kind": "u16"}},
            ],
        },
        "arm64": {
            "size": 20,
            "alignment": 4,
            "fields": [
                {"name": "id", "offset": 0, "count": 1, "type": {"kind": "u32"}},
                {"name": "label", "offset": 4, "count": 8, "type": {"kind": "u16"}},
            ],
        },
    }
)

SECURITY_ATTRIBUTES_DESCRIPTOR = json.dumps(
    {
        "name": "Windows.Win32.Security.SECURITY_ATTRIBUTES",
        "kind": "struct",
        "x86": {
            "size": 12,
            "alignment": 4,
            "fields": [
                {"name": "nLength", "offset": 0, "count": 1, "type": {"kind": "u32"}},
                {
                    "name": "lpSecurityDescriptor",
                    "offset": 4,
                    "count": 1,
                    "type": {"kind": "pointer"},
                },
                {
                    "name": "bInheritHandle",
                    "offset": 8,
                    "count": 1,
                    "type": {"kind": "i32"},
                },
            ],
        },
        "x64": {
            "size": 24,
            "alignment": 8,
            "fields": [
                {"name": "nLength", "offset": 0, "count": 1, "type": {"kind": "u32"}},
                {
                    "name": "lpSecurityDescriptor",
                    "offset": 8,
                    "count": 1,
                    "type": {"kind": "pointer"},
                },
                {
                    "name": "bInheritHandle",
                    "offset": 16,
                    "count": 1,
                    "type": {"kind": "i32"},
                },
            ],
        },
        "arm64": {
            "size": 24,
            "alignment": 8,
            "fields": [
                {"name": "nLength", "offset": 0, "count": 1, "type": {"kind": "u32"}},
                {
                    "name": "lpSecurityDescriptor",
                    "offset": 8,
                    "count": 1,
                    "type": {"kind": "pointer"},
                },
                {
                    "name": "bInheritHandle",
                    "offset": 16,
                    "count": 1,
                    "type": {"kind": "i32"},
                },
            ],
        },
    }
)

HKEY_LOCAL_MACHINE = -2147483646  # Sign-extended 0xFFFFFFFF80000002 on x64
KEY_READ = 0x20019
HANDLE_FLAG_PROTECT_FROM_CLOSE = 0x00000002

PIPE_ACCESS_DUPLEX = 0x00000003
FILE_FLAG_OVERLAPPED = 0x40000000
PIPE_TYPE_BYTE = 0x00000000
PIPE_READMODE_BYTE = 0x00000000
PIPE_WAIT = 0x00000000
GENERIC_READ = 0x80000000
GENERIC_WRITE = 0x40000000
OPEN_EXISTING = 3
ERROR_PIPE_CONNECTED = 535
ERROR_IO_PENDING = 997


def _bind_create_event(*, owned: bool = True) -> win32_abi.DynWin32Function:
    spec = {
        "dll": "kernel32.dll",
        "entry_point": "CreateEventW",
        "parameters": [
            {"type": "pointer", "direction": "in", "nullable": True},
            {"type": "bool32", "direction": "in"},
            {"type": "bool32", "direction": "in"},
            {"type": "pointer", "direction": "in", "nullable": True},
        ],
        "return_type": "handle",
        "return_cleanup": "closeHandle" if owned else "none",
        "success_rule": "returnNonNull",
        "capture_last_error": True,
    }
    return win32_abi.bind(spec) if owned else DynWin32Unsafe.bind_unsafe(spec)


def _bind_set_event() -> win32_abi.DynWin32Function:
    return win32_abi.bind(
        {
            "dll": "kernel32.dll",
            "entry_point": "SetEvent",
            "parameters": [
                {
                    "type": "handle",
                    "direction": "in",
                    "resource_cleanup": "closeHandle",
                }
            ],
            "return_type": "bool32",
            "success_rule": "returnNonZero",
            "capture_last_error": True,
        }
    )


def _bind_wait_for_single_object() -> win32_abi.DynWin32Function:
    return win32_abi.bind(
        {
            "dll": "kernel32.dll",
            "entry_point": "WaitForSingleObject",
            "parameters": [
                {
                    "type": "handle",
                    "direction": "in",
                    "resource_cleanup": "closeHandle",
                },
                {"type": "u32", "direction": "in"},
            ],
            "return_type": "u32",
            "success_rule": "always",
        }
    )


def _bind_set_handle_information() -> win32_abi.DynWin32Function:
    return win32_abi.bind(
        {
            "dll": "kernel32.dll",
            "entry_point": "SetHandleInformation",
            "parameters": [
                {
                    "type": "handle",
                    "direction": "in",
                    "resource_cleanup": "closeHandle",
                },
                {"type": "u32", "direction": "in"},
                {"type": "u32", "direction": "in"},
            ],
            "return_type": "bool32",
            "success_rule": "returnNonZero",
            "capture_last_error": True,
        }
    )


def _create_connected_overlapped_pipe_pair() -> tuple[DynWin32Resource, DynWin32Resource]:
    """Creates a connected duplex OVERLAPPED named-pipe (server, client) pair."""
    pipe_name = rf"\\.\pipe\dynwinrt-py-w9-8a-{os.getpid()}-{uuid.uuid4().hex}"

    create_named_pipe = win32_abi.bind(
        {
            "dll": "kernel32.dll",
            "entry_point": "CreateNamedPipeW",
            "parameters": [
                {"type": "pointer", "direction": "in"},
                {"type": "u32", "direction": "in"},
                {"type": "u32", "direction": "in"},
                {"type": "u32", "direction": "in"},
                {"type": "u32", "direction": "in"},
                {"type": "u32", "direction": "in"},
                {"type": "u32", "direction": "in"},
                {"type": "pointer", "direction": "in", "nullable": True},
            ],
            "return_type": "handle",
            "return_cleanup": "closeHandle",
            "success_rule": "returnValidHandle",
            "capture_last_error": True,
        }
    )
    create_file = win32_abi.bind(
        {
            "dll": "kernel32.dll",
            "entry_point": "CreateFileW",
            "parameters": [
                {"type": "pointer", "direction": "in"},
                {"type": "u32", "direction": "in"},
                {"type": "u32", "direction": "in"},
                {"type": "pointer", "direction": "in", "nullable": True},
                {"type": "u32", "direction": "in"},
                {"type": "u32", "direction": "in"},
                {"type": "handle", "direction": "in", "nullable": True},
            ],
            "return_type": "handle",
            "return_cleanup": "closeHandle",
            "success_rule": "returnValidHandle",
            "capture_last_error": True,
        }
    )
    connect_named_pipe = win32_abi.bind(
        {
            "dll": "kernel32.dll",
            "entry_point": "ConnectNamedPipe",
            "parameters": [
                {
                    "type": "handle",
                    "direction": "in",
                    "resource_cleanup": "closeHandle",
                },
                {"type": "pointer", "direction": "in", "nullable": True},
            ],
            "return_type": "bool32",
            "success_rule": "returnNonZero",
            "capture_last_error": True,
        }
    )

    server_res = create_named_pipe.invoke(
        [
            DynWin32.wide_string(pipe_name),
            DynWin32.u32(PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED),
            DynWin32.u32(PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT),
            DynWin32.u32(1),
            DynWin32.u32(4096),
            DynWin32.u32(4096),
            DynWin32.u32(0),
            DynWin32.null_pointer(),
        ]
    )
    assert server_res.succeeded, f"CreateNamedPipeW failed: {server_res.last_error}"
    server = DynWin32.to_resource(server_res.return_value)
    assert server is not None

    try:
        client_res = create_file.invoke(
            [
                DynWin32.wide_string(pipe_name),
                DynWin32.u32(GENERIC_READ | GENERIC_WRITE),
                DynWin32.u32(0),
                DynWin32.null_pointer(),
                DynWin32.u32(OPEN_EXISTING),
                DynWin32.u32(FILE_FLAG_OVERLAPPED),
                DynWin32.handle(None, nullable=True),
            ]
        )
        assert client_res.succeeded, f"CreateFileW on pipe failed: {client_res.last_error}"
        client = DynWin32.to_resource(client_res.return_value)
        assert client is not None

        # Client already connected; ConnectNamedPipe with NULL OVERLAPPED completes
        # immediately (returning FALSE with ERROR_PIPE_CONNECTED or TRUE).
        conn = connect_named_pipe.invoke(
            [DynWin32.handle(server), DynWin32.null_pointer()]
        )
        assert conn.succeeded or conn.last_error == ERROR_PIPE_CONNECTED, (
            f"ConnectNamedPipe failed: {conn.last_error}"
        )
        return server, client
    except BaseException:
        server.close()
        raise


# ======================================================================
# 1. Option A 3-layer export partition & zero root/COM leakage
# ======================================================================


def test_bitmap_selection_leases_cleanup_and_readback():
    create_dc = win32_abi.bind({
        "dll": "gdi32.dll", "entry_point": "CreateCompatibleDC",
        "parameters": [{"type": "handle", "direction": "in", "nullable": True}],
        "return_type": "handle", "return_cleanup": "deleteDC", "success_rule": "returnNonNull",
    })
    create_bitmap = win32_abi.bind({
        "dll": "gdi32.dll", "entry_point": "CreateCompatibleBitmap",
        "parameters": [
            {"type": "handle", "direction": "in", "resource_cleanup": "deleteDC"},
            {"type": "i32", "direction": "in"},
            {"type": "i32", "direction": "in"},
        ],
        "return_type": "handle", "return_cleanup": "deleteObject", "success_rule": "returnNonNull",
    })
    result = create_dc.invoke([DynWin32.handle(None, nullable=True)])
    with DynWin32.to_resource(result.return_value) as dc:
        result = create_bitmap.invoke([DynWin32.handle(dc), DynWin32.i32(3), DynWin32.i32(2)])
        with DynWin32.to_resource(result.return_value) as bitmap:
            with pytest.raises(RuntimeError, match="unwind"):
                with win32.select_bitmap(dc=dc, bitmap=bitmap) as guard:
                    assert isinstance(guard, win32.DynWin32SelectedBitmap)
                    assert not guard.restored
                    for resource in (dc, bitmap):
                        with pytest.raises(OSError, match="in use"):
                            resource.close()
                    with pytest.raises(ValueError, match="in use"):
                        DynWin32.select_bitmap(dc, bitmap)
                    with pytest.raises(ValueError, match="in use"):
                        win32.read_bitmap_bgra(dc.value, bitmap)
                    raise RuntimeError("unwind")
            assert guard.restored
            guard.close()
            guard.restore()
            with pytest.raises(RuntimeError):
                guard.__enter__()
            guard = DynWin32.select_bitmap(dc, bitmap)
            del guard
            gc.collect()
            image = DynWin32.read_bitmap_bgra(dc, bitmap)
            assert isinstance(image, win32.DynWin32BitmapBgra)
            assert (image.width, image.height, image.stride) == (3, 2, 12)
            assert type(image.pixels) is bytes and len(image.pixels) == 24
            assert win32.read_bitmap_bgra(dc.value, bitmap).pixels == image.pixels
            for bad in (None, True, 0, 1.5, 1 << 70, b"bad", bitmap):
                with pytest.raises((TypeError, ValueError, OverflowError)):
                    win32.read_bitmap_bgra(bad, bitmap)
            with pytest.raises(TypeError):
                win32.select_bitmap(dc.value, bitmap)
            with pytest.raises(TypeError):
                win32.read_bitmap_bgra(dc, bitmap.value)
        with pytest.raises(ValueError):
            win32.select_bitmap(dc, bitmap)
        with pytest.raises(ValueError):
            win32.read_bitmap_bgra(dc, bitmap)


def test_dpapi_buffer_snapshots_and_options():
    data = bytearray(b"x\0\xff")
    entropy = bytearray(b"salt")
    blob = win32.protect_data(memoryview(data)[1:], entropy=entropy, description="key")
    assert isinstance(blob, bytes)
    assert win32.unprotect_data(blob, entropy=memoryview(entropy)) == (b"\0\xff", "key")
    assert data == b"x\0\xff" and entropy == b"salt"
    with pytest.raises(OSError) as exc:
        win32.unprotect_data(blob, entropy=b"wrong")
    assert exc.value.winerror
    with pytest.raises(ValueError, match="NUL"):
        win32.protect_data(data, description="bad\0text")
    with pytest.raises(TypeError):
        win32.protect_data(data, scope=4)
    with pytest.raises(TypeError):
        win32.protect_data(data, entropy="salt")
    with pytest.raises(TypeError):
        win32.protect_data(data, entropy)


def test_three_layer_export_partition_and_zero_leakage():
    window_exports = {
        "DpapiScope",
        "protect_data",
        "unprotect_data",
        "DynWin32MessageWindow",
        "DynWin32WindowMessage",
        "loword",
        "hiword",
        "signed_loword",
        "signed_hiword",
        "load_icon_from_file",
        "read_clipboard_text",
        "write_clipboard_text",
        "clear_clipboard",
        "DynWin32SelectedBitmap",
        "DynWin32BitmapBgra",
        "select_bitmap",
        "read_bitmap_bgra",
    }
    forbidden_on_root = window_exports | {
        "DynWin32",
        "DynWin32Unsafe",
        "DynWin32Resource",
        "DynWin32NativeStruct",
        "DynWin32SubsystemContext",
        "DynWin32OverlappedOperation",
        "DynWin32CallError",
        "DynWin32CleanupFailure",
        "DynWin32Value",
        "DynWin32Function",
        "DynWin32CallResult",
        "Win32Subsystem",
    }
    for name in forbidden_on_root:
        assert name not in dynwinrt.__all__
        assert not hasattr(dynwinrt, name)
        assert not hasattr(com, name)
        assert not hasattr(com_abi, name)
        assert not hasattr(com_unsafe, name)
    assert "win32" not in dynwinrt.__all__
    assert "_win32" not in dynwinrt.__all__

    # Layer 1: dynwinrt.win32 (strictly safe user surface)
    expected_handles = {
        "HANDLE",
        "HWND",
        "HACCEL",
        "HBITMAP",
        "HBRUSH",
        "HCERTSTORE",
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
        "SOCKET",
    }
    expected_safe = expected_handles | {
        "Win32Subsystem",
        "DynWin32",
        "DynWin32Resource",
        "DynWin32NativeStruct",
        "DynWin32SubsystemContext",
        "DynWin32OverlappedOperation",
        "DynWin32CallError",
        "DynWin32CleanupFailure",
        "DynWin32Value",
        "init_winsock",
        "init_gdi_plus",
        "init_media_foundation",
        "require_subsystem",
    }
    assert set(win32.__all__) == expected_safe | window_exports
    assert win32.HANDLE is com.HANDLE
    assert win32.HWND is com.HWND
    assert win32.HKEY is com.HKEY
    for forbidden in (
        "DynWin32Unsafe",
        "DynWin32Function",
        "DynWin32CallResult",
        "bind",
        "bind_unsafe",
        "raw_pointer",
        "pointer_address",
        "mark_legacy",
        "initialize_mapi_utilities",
    ):
        assert forbidden not in win32.__all__
        assert not hasattr(win32, forbidden)
        assert not hasattr(DynWin32, forbidden)

    # Layer 2: dynwinrt.win32.abi (safe codegen ABI plumbing; zero unsafe escape hatches)
    assert expected_safe.issubset(set(win32_abi.__all__))
    for expected_abi in (
        "DynWin32Function",
        "DynWin32CallResult",
        "bind",
        "assert_native_struct_layout",
        "native_struct",
        "native_struct_value",
        "to_native_struct",
        "validate_aggregate_descriptor",
        "host_architecture",
    ):
        assert expected_abi in win32_abi.__all__
        assert hasattr(win32_abi, expected_abi)
    for forbidden in (
        "DynWin32Unsafe",
        "bind_unsafe",
        "raw_pointer",
        "pointer_address",
        "mark_legacy",
        "initialize_mapi_utilities",
    ):
        assert forbidden not in win32_abi.__all__
        assert not hasattr(win32_abi, forbidden)

    # Layer 3: dynwinrt.win32.unsafe (manual unsafe escape hatch)
    assert "DynWin32Unsafe" in win32_unsafe.__all__
    for unsafe_method in (
        "bind_unsafe",
        "raw_pointer",
        "pointer_address",
        "mark_legacy",
        "initialize_mapi_utilities",
    ):
        assert hasattr(DynWin32Unsafe, unsafe_method)

    assert win32_abi.host_architecture() in ("x64", "arm64", "x86")


# ======================================================================
# 2. Live stock-Windows API calls, structs, resources, & buffer protocol
# ======================================================================


def test_get_current_process_id_invoke_and_fast_path():
    fn = win32_abi.bind(
        {
            "dll": "kernel32.dll",
            "entryPoint": "GetCurrentProcessId",
            "parameters": [],
            "returnType": "u32",
            "successRule": "always",
        }
    )
    assert fn.dll == "kernel32.dll"
    assert fn.entry_point == "GetCurrentProcessId"

    result = fn.invoke()
    assert result.succeeded is True
    assert result.last_error is None
    assert result.outputs == ()
    assert result.return_value is not None
    assert DynWin32.to_int(result.return_value) == os.getpid()
    # Properties are idempotent (not consume-once)
    assert DynWin32.to_int(result.return_value) == os.getpid()

    # Zero-allocation direct scalar fast path
    assert fn.invoke_u32() == os.getpid()
    with pytest.raises(ValueError, match="i32"):
        fn.invoke_i32()
    with pytest.raises(ValueError, match="bool32"):
        fn.invoke_bool32()
    with pytest.raises(ValueError, match="void"):
        fn.invoke_void()


def test_direct_wide_int_keeps_signedness_and_borrowed_handle_bits():
    def kernel(name, typ, **options):
        return win32_abi.bind({
            "dll": "kernel32.dll", "entry_point": name, "parameters": [],
            "return_type": typ, **options,
        })

    ticks = kernel("GetTickCount64", "u64").invoke_wide_int()
    assert type(ticks) is int and ticks > 0
    for name, expected in [("GetCurrentProcess", -1), ("GetCurrentThread", -2)]:
        handle = kernel(name, "handle").invoke_wide_int([])
        assert type(handle) is int and handle == ctypes.c_size_t(expected).value
    for name, typ, arg, expected in [
        ("_abs64", "i64", -(2**63 - 1), 2**63 - 1),
        ("_byteswap_uint64", "u64", 2**64 - 1, 2**64 - 1),
    ]:
        plan = win32_abi.bind({
            "dll": "ucrtbase.dll", "entry_point": name, "calling_convention": "cdecl",
            "parameters": [{"type": typ, "direction": "in"}], "return_type": typ,
        })
        assert plan.invoke_wide_int([getattr(DynWin32, typ)(arg)]) == expected
        with pytest.raises(TypeError, match="DynWin32Value"):
            plan.invoke_wide_int([arg])
    with pytest.raises(ValueError, match="capture_last_error"):
        kernel("GetTickCount64", "u64", capture_last_error=True).invoke_wide_int()
    with pytest.raises(ValueError, match="return type"):
        kernel("GetCurrentProcessId", "u32").invoke_wide_int()
    menu = win32_abi.bind({
        "dll": "user32.dll", "entry_point": "CreatePopupMenu", "parameters": [],
        "return_type": "handle", "return_cleanup": "destroyMenu", "success_rule": "nonNull",
    })
    with pytest.raises(ValueError, match="guarantees direct scalar return delivery"):
        menu.invoke_wide_int()


def test_get_system_directory_w_with_pinned_bytearray_and_memoryview():
    fn = win32_abi.bind(
        {
            "dll": "kernel32.dll",
            "entry_point": "GetSystemDirectoryW",
            "parameters": [
                {"type": "pointer", "direction": "in"},
                {"type": "u32", "direction": "in"},
            ],
            "return_type": "u32",
            "success_rule": "returnNonZero",
            "capture_last_error": True,
        }
    )

    buf = DynWin32.allocate_buffer(520)
    assert isinstance(buf, bytearray)
    assert DynWin32.buffer_length(buf) == 520

    res = fn.invoke([DynWin32.writable_data_pointer(buf), DynWin32.u32(260)])
    assert res.succeeded is True
    assert res.return_value is not None
    chars = DynWin32.to_int(res.return_value)
    assert chars > 0
    sys_dir = DynWin32.copy_buffer(buf, chars * 2).decode("utf-16-le")
    assert Path(sys_dir).is_dir()
    assert "system32" in sys_dir.lower()

    # Writable memoryview subslice (2-byte aligned offset) also works
    backing = bytearray(600)
    with memoryview(backing)[8:528] as subview:
        res2 = fn.invoke(
            [
                DynWin32.aligned_writable_data_pointer(subview, 2),
                DynWin32.u32(260),
            ]
        )
        assert res2.succeeded is True
        assert res2.return_value is not None
        chars2 = DynWin32.to_int(res2.return_value)
        assert bytes(subview[: chars2 * 2]).decode("utf-16-le") == sys_dir
    # Verify bytes outside slice remained untouched
    assert backing[:8] == bytes(8)
    assert backing[528:] == bytes(72)


def test_pt_in_rect_pointer_and_by_value_structs():
    pt_in_rect = win32_abi.bind(
        {
            "dll": "user32.dll",
            "entry_point": "PtInRect",
            "parameters": [
                {
                    "type": "pointer",
                    "direction": "in",
                    "pointee_descriptor": RECT_DESCRIPTOR,
                },
                {
                    "type": "pointer",
                    "direction": "in",
                    "aggregate_descriptor": POINT_DESCRIPTOR,
                },
            ],
            "return_type": "bool32",
            "success_rule": "always",
        }
    )

    rect = DynWin32NativeStruct(RECT_DESCRIPTOR)
    assert rect.name == "Windows.Win32.Foundation.RECT"
    assert rect.byte_size == 16
    assert len(rect) == 16
    assert rect.alignment == 4
    assert rect.field_names == ("left", "top", "right", "bottom")
    assert rect.contains_pointers is False
    assert rect.field_index("right") == 2

    # Mix O(1) indexed and cached named accessors
    rect.set_field(0, 10)
    rect.set_field("top", 20)
    rect[2] = 100
    rect["bottom"] = 200
    assert (rect[0], rect.get_field("top"), rect["right"], rect.get_field(3)) == (
        10,
        20,
        100,
        200,
    )

    inside = DynWin32NativeStruct(POINT_DESCRIPTOR)
    inside.set_field("x", 50)
    inside.set_field("y", 100)

    outside = inside.clone()
    outside.set_field("x", 5)

    assert (
        pt_in_rect.invoke_bool32(
            [
                win32_abi.native_struct(rect, RECT_DESCRIPTOR),
                win32_abi.native_struct_value(inside, POINT_DESCRIPTOR),
            ]
        )
        is True
    )
    assert (
        pt_in_rect.invoke_bool32(
            [
                win32_abi.native_struct(rect, RECT_DESCRIPTOR),
                win32_abi.native_struct_value(outside, POINT_DESCRIPTOR),
            ]
        )
        is False
    )


def test_native_struct_utf16_fields_buffer_export_and_pointer_fields():
    s = DynWin32NativeStruct(UTF16_STRUCT_DESCRIPTOR)
    s.set_field("id", 77)
    s.write_utf16_field("label", "Win32!")
    assert s.get_field("id") == 77
    assert s.read_utf16_field("label") == "Win32!"
    assert s.read_utf16_field(1) == "Win32!"

    # Overwriting with shorter string zero-pads trailing units
    s.write_utf16_field(1, "Hi")
    assert s.read_utf16_field("label") == "Hi"

    # Capacity overflow (8 u16 slots -> max 7 chars + NUL) & embedded NUL rejected
    with pytest.raises(ValueError, match="NUL"):
        s.write_utf16_field("label", "12345678")
    with pytest.raises(ValueError, match="embedded NUL"):
        s.write_utf16_field("label", "a\x00b")

    # Read-only PEP 3118 buffer export + active_buffer_exports mutation guard
    assert s.active_buffer_exports == 0
    mv = memoryview(s)
    try:
        assert mv.readonly is True
        assert s.active_buffer_exports == 1
        assert bytes(mv) == s.to_bytes()
        with pytest.raises(BufferError):
            s.set_field("id", 88)
        with pytest.raises(BufferError):
            s.write_utf16_field("label", "no")
        # Multiple concurrent read-only views succeed without deadlocking
        with memoryview(s) as mv2:
            assert s.active_buffer_exports == 2
            assert bytes(mv2) == bytes(mv)
        assert s.active_buffer_exports == 1
    finally:
        mv.release()
    assert s.active_buffer_exports == 0
    s.set_field("id", 99)
    assert s.get_field("id") == 99

    # Pointer-bearing struct rejects raw bytes/clone/memoryview, accepts set_pointer_field
    sa = DynWin32NativeStruct(SECURITY_ATTRIBUTES_DESCRIPTOR)
    assert sa.contains_pointers is True
    sa.set_field("nLength", sa.byte_size)
    sa.set_bool32_field("bInheritHandle", True)
    assert sa.get_field("bInheritHandle") == 1
    sa.set_pointer_field("lpSecurityDescriptor", DynWin32.data_pointer(b"\x01\x02\x03\x04"))
    sa.set_pointer_field("lpSecurityDescriptor", None)
    with pytest.raises(ValueError, match="pointer-bearing"):
        sa.to_bytes()
    with pytest.raises(ValueError, match="pointer-bearing"):
        sa.clone()
    with pytest.raises(BufferError, match="pointer-bearing"):
        memoryview(sa)


def test_registry_open_query_with_cleanup_and_consuming_close():
    reg_open = win32_abi.bind(
        {
            "dll": "advapi32.dll",
            "entry_point": "RegOpenKeyExW",
            "parameters": [
                {"type": "handle", "direction": "in"},
                {"type": "pointer", "direction": "in", "nullable": True},
                {"type": "u32", "direction": "in"},
                {"type": "u32", "direction": "in"},
                {
                    "type": "handle",
                    "direction": "out",
                    "cleanup": "regCloseKey",
                },
            ],
            "return_type": "u32",
            "success_rule": "returnZero",
        }
    )
    reg_query = win32_abi.bind(
        {
            "dll": "advapi32.dll",
            "entry_point": "RegQueryValueExW",
            "parameters": [
                {
                    "type": "handle",
                    "direction": "in",
                    "resource_cleanup": "regCloseKey",
                },
                {"type": "pointer", "direction": "in", "nullable": True},
                {"type": "pointer", "direction": "in", "nullable": True},
                {"type": "u32", "direction": "out"},
                {"type": "pointer", "direction": "in", "nullable": True},
                {"type": "u32", "direction": "inout"},
            ],
            "return_type": "u32",
            "success_rule": "returnZero",
        }
    )
    reg_close = win32_abi.bind(
        {
            "dll": "advapi32.dll",
            "entry_point": "RegCloseKey",
            "parameters": [
                {
                    "type": "handle",
                    "direction": "in",
                    "consumes_resource": True,
                    "resource_cleanup": "regCloseKey",
                }
            ],
            "return_type": "u32",
            "success_rule": "returnZero",
        }
    )

    open_res = reg_open.invoke(
        [
            DynWin32.handle(HKEY_LOCAL_MACHINE),
            DynWin32.wide_string(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"),
            DynWin32.u32(0),
            DynWin32.u32(KEY_READ),
        ]
    )
    assert open_res.succeeded is True
    assert len(open_res.outputs) == 1
    key = DynWin32.to_resource(open_res.outputs[0])
    assert key is not None
    assert key.cleanup == "regCloseKey"
    assert key.closed is False
    assert bool(key) is True

    with key:
        buf = bytearray(512)
        query_res = reg_query.invoke(
            [
                DynWin32.handle(key),
                DynWin32.wide_string("SystemRoot"),
                DynWin32.null_pointer(),
                DynWin32.writable_data_pointer(buf),
                DynWin32.u32(len(buf)),
            ]
        )
        assert query_res.succeeded is True
        value_type = DynWin32.to_int(query_res.outputs[0])
        byte_count = DynWin32.to_int(query_res.outputs[1])
        assert value_type == 1  # REG_SZ
        assert byte_count >= 2
        text = bytes(buf[: byte_count - 2]).decode("utf-16-le")
        assert Path(text).is_dir()

    assert key.closed is True
    assert key.value == 0
    assert bool(key) is False
    # Idempotent close after `with`
    key.close()

    # Consuming API test (`RegCloseKey`)
    open_res2 = reg_open.invoke(
        [
            DynWin32.handle(HKEY_LOCAL_MACHINE),
            DynWin32.wide_string(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"),
            DynWin32.u32(0),
            DynWin32.u32(KEY_READ),
        ]
    )
    key2 = DynWin32.to_resource(open_res2.outputs[0])
    assert key2 is not None
    close_res = reg_close.invoke([DynWin32.resource(key2, "regCloseKey")])
    assert close_res.succeeded is True
    assert key2.closed is True


def test_event_with_context_manager_and_gil_release_during_wait():
    create_event = _bind_create_event(owned=True)
    set_event = _bind_set_event()
    wait_single = _bind_wait_for_single_object()
    get_current_process = win32_abi.bind(
        {
            "dll": "kernel32.dll",
            "entry_point": "GetCurrentProcess",
            "parameters": [],
            "return_type": "handle",
            "success_rule": "always",
        }
    )
    duplicate_handle = win32_abi.bind(
        {
            "dll": "kernel32.dll",
            "entry_point": "DuplicateHandle",
            "parameters": [
                {"type": "handle", "direction": "in"},
                {
                    "type": "handle",
                    "direction": "in",
                    "resource_cleanup": "closeHandle",
                },
                {"type": "handle", "direction": "in"},
                {"type": "handle", "direction": "out", "cleanup": "closeHandle"},
                {"type": "u32", "direction": "in"},
                {"type": "bool32", "direction": "in"},
                {"type": "u32", "direction": "in"},
            ],
            "return_type": "bool32",
            "success_rule": "returnNonZero",
            "capture_last_error": True,
        }
    )

    ev_res = create_event.invoke(
        [
            DynWin32.null_pointer(),
            DynWin32.bool32(True),
            DynWin32.bool32(False),
            DynWin32.null_pointer(),
        ]
    )
    assert ev_res.succeeded is True
    event = DynWin32.to_resource(ev_res.return_value)
    assert event is not None

    proc = get_current_process.invoke().return_value
    assert proc is not None
    proc_handle = DynWin32.to_int(proc)
    dup_res = duplicate_handle.invoke(
        [
            DynWin32.handle(proc_handle),
            DynWin32.handle(event),
            DynWin32.handle(proc_handle),
            DynWin32.u32(0),
            DynWin32.bool32(False),
            DynWin32.u32(0x00000002),  # DUPLICATE_SAME_ACCESS
        ]
    )
    assert dup_res.succeeded is True
    signal_event = DynWin32.to_resource(dup_res.outputs[0])
    assert signal_event is not None

    with event, signal_event:
        assert event.cleanup == "closeHandle"
        progress = 0
        started = threading.Event()
        results: list[int] = []

        def blocker() -> None:
            started.set()
            results.append(
                wait_single.invoke_u32([DynWin32.handle(event), DynWin32.u32(5000)])
            )

        t = threading.Thread(target=blocker)
        t.start()
        assert started.wait(timeout=2.0)

        # While `blocker` is inside Win32 WaitForSingleObject, Python bytecode
        # on this thread must run freely (proving GIL was released!).
        for _ in range(50):
            progress += 1
            time.sleep(0.001)
        assert set_event.invoke([DynWin32.handle(signal_event)]).succeeded is True
        t.join(timeout=5.0)
        assert not t.is_alive()
        assert results == [0]  # WAIT_OBJECT_0
        assert progress == 50

    assert event.closed is True
    assert signal_event.closed is True


def test_create_pipe_sync_io_and_live_writable_buffer_pinning():
    create_pipe = win32_abi.bind(
        {
            "dll": "kernel32.dll",
            "entry_point": "CreatePipe",
            "parameters": [
                {"type": "handle", "direction": "out", "cleanup": "closeHandle"},
                {"type": "handle", "direction": "out", "cleanup": "closeHandle"},
                {"type": "pointer", "direction": "in", "nullable": True},
                {"type": "u32", "direction": "in"},
            ],
            "return_type": "bool32",
            "success_rule": "returnNonZero",
            "capture_last_error": True,
        }
    )
    read_file = win32_abi.bind(
        {
            "dll": "kernel32.dll",
            "entry_point": "ReadFile",
            "parameters": [
                {
                    "type": "handle",
                    "direction": "in",
                    "resource_cleanup": "closeHandle",
                },
                {"type": "pointer", "direction": "in"},
                {"type": "u32", "direction": "in"},
                {"type": "u32", "direction": "out"},
                {"type": "pointer", "direction": "in", "nullable": True},
            ],
            "return_type": "bool32",
            "success_rule": "returnNonZero",
            "capture_last_error": True,
        }
    )
    write_file = win32_abi.bind(
        {
            "dll": "kernel32.dll",
            "entry_point": "WriteFile",
            "parameters": [
                {
                    "type": "handle",
                    "direction": "in",
                    "resource_cleanup": "closeHandle",
                },
                {"type": "pointer", "direction": "in"},
                {"type": "u32", "direction": "in"},
                {"type": "u32", "direction": "out"},
                {"type": "pointer", "direction": "in", "nullable": True},
            ],
            "return_type": "bool32",
            "success_rule": "returnNonZero",
            "capture_last_error": True,
        }
    )

    pipe_res = create_pipe.invoke([DynWin32.null_pointer(), DynWin32.u32(0)])
    assert pipe_res.succeeded is True
    rd = DynWin32.to_resource(pipe_res.outputs[0])
    wr = DynWin32.to_resource(pipe_res.outputs[1])
    assert rd is not None and wr is not None

    with rd, wr:
        rx = bytearray(32)
        entered = threading.Event()
        read_outcomes: list[tuple[bool, int]] = []

        def reader() -> None:
            entered.set()
            r = read_file.invoke(
                [
                    DynWin32.handle(rd),
                    DynWin32.writable_data_pointer(rx),
                    DynWin32.u32(len(rx)),
                    DynWin32.null_pointer(),
                ]
            )
            read_outcomes.append((r.succeeded, DynWin32.to_int(r.outputs[0])))

        t = threading.Thread(target=reader)
        t.start()
        assert entered.wait(timeout=2.0)

        # Wait briefly until ReadFile has pinned `rx` via PyBuffer during py.detach().
        pinned = False
        deadline = time.monotonic() + 2.0
        while time.monotonic() < deadline:
            try:
                rx.append(0)
                # Not yet pinned; restore length and yield.
                rx.pop()
                time.sleep(0.005)
            except BufferError:
                pinned = True
                break
        assert pinned, "Expected PyBuffer export lock to prevent resizing bytearray during ReadFile"

        payload = b"hello pinned buffer"
        w = write_file.invoke(
            [
                DynWin32.handle(wr),
                DynWin32.data_pointer(payload),
                DynWin32.u32(len(payload)),
                DynWin32.null_pointer(),
            ]
        )
        assert w.succeeded is True
        assert DynWin32.to_int(w.outputs[0]) == len(payload)

        t.join(timeout=5.0)
        assert not t.is_alive()
        assert read_outcomes == [(True, len(payload))]
        assert bytes(rx[: len(payload)]) == payload

        # After ReadFile returns, PyBuffer lock is released so resizing succeeds again!
        rx.append(0xFF)
        assert len(rx) == 33


# ======================================================================
# 3. asyncio IOCP Overlapped Named-Pipe Read/Write, Cancellation, & wait()
# ======================================================================


def test_asyncio_iocp_overlapped_named_pipe_roundtrip():
    async def run() -> None:
        before = dynwinrt.get_runtime_diagnostics().win32.pending_io
        server, client = _create_connected_overlapped_pipe_pair()
        try:
            payload = b"dynwinrt python asyncio IOCP payload 12345"
            rx_buf = bytearray(128)

            read_op = DynWin32.begin_read_file(server, rx_buf)
            assert isinstance(read_op, DynWin32OverlappedOperation)
            assert read_op.kind == "read"
            assert read_op.started is False
            assert server.busy is True

            write_op = DynWin32.begin_write_file(client, payload)
            assert write_op.kind == "write"

            read_fut = read_op.to_future()
            assert read_op.started is True
            assert dynwinrt.get_runtime_diagnostics().win32.pending_io == before + 1
            # Starting a second time fails closed
            with pytest.raises(RuntimeError, match="already started"):
                read_op.wait()

            written = await write_op
            transferred = await read_fut

            assert written == len(payload)
            assert transferred == len(payload)
            assert bytes(rx_buf[:transferred]) == payload

            # Leases are released BEFORE Future resolution, so immediate close succeeds!
            assert server.busy is False
            assert client.busy is False
            assert dynwinrt.get_runtime_diagnostics().win32.pending_io == before
        finally:
            client.close()
            server.close()

    asyncio.run(run())


@pytest.mark.parametrize("timeout", [False, True])
def test_asyncio_iocp_cancelled_await_retires_read_before_close(timeout):
    async def run() -> None:
        server, client = _create_connected_overlapped_pipe_pair()
        with client, server:
            buffer = bytearray(b"\xa5" * 64)
            operation = DynWin32.begin_read_file(server, buffer)
            task = asyncio.ensure_future(operation)
            await asyncio.sleep(0)  # Start the read before requesting cancellation.
            assert operation.started and not task.done()
            if timeout:
                with pytest.raises(TimeoutError):
                    await asyncio.wait_for(task, 0.05)
            else:
                # Make data available without letting the loop deliver the read.
                # Even a queued native success must not copy back after cancel.
                assert DynWin32.begin_write_file(client, b"late").wait() == 4
                task.cancel("first")
                asyncio.get_running_loop().call_soon(task.cancel, "again")
                with pytest.raises(asyncio.CancelledError, match="first"):
                    await task
        assert server.closed and buffer == b"\xa5" * 64

    asyncio.run(run())


def test_asyncio_iocp_cancel_does_not_wait_for_another_read():
    async def run() -> None:
        server, client = _create_connected_overlapped_pipe_pair()
        with client, server:
            other = DynWin32.begin_read_file(server, bytearray(1)).to_future()
            task = asyncio.ensure_future(DynWin32.begin_read_file(server, bytearray(1)))
            await asyncio.sleep(0)
            task.cancel()
            try:
                done, _ = await asyncio.wait({task}, timeout=5)
                assert task in done and task.cancelled()
                assert server.busy and not other.done()
            finally:
                await DynWin32.begin_write_file(client, b"x")
                assert await other == 1

    asyncio.run(run())


def test_asyncio_iocp_overlapped_cancellation_and_cleanup():
    async def run() -> None:
        server, client = _create_connected_overlapped_pipe_pair()
        try:
            rx_buf = bytearray(64)
            read_op = DynWin32.begin_read_file(server, rx_buf)
            fut = read_op.to_future()

            # Let I/O sit pending on the IOCP, then cancel the Future (-> CancelIoEx).
            await asyncio.sleep(0.02)
            assert not fut.done()
            assert fut.cancel() is True
            with pytest.raises(asyncio.CancelledError):
                await fut

            # Wait briefly for IOCP completion packet to retire the native lease.
            deadline = time.monotonic() + 3.0
            while server.busy and time.monotonic() < deadline:
                await asyncio.sleep(0.01)
            assert server.busy is False
        finally:
            client.close()
            server.close()

    asyncio.run(run())


def test_overlapped_sync_wait_and_unstarted_cancel():
    server, client = _create_connected_overlapped_pipe_pair()
    try:
        # Unstarted cancel releases lease immediately
        unused = DynWin32.begin_read_file(server, bytearray(16))
        assert server.busy is True
        unused.cancel()
        assert server.busy is False
        with pytest.raises(OSError) as exc_info:
            unused.wait()
        assert exc_info.value.winerror == 995

        # Synchronous .wait() fallback releases GIL while another thread writes
        rx = bytearray(64)
        payload = b"sync wait fallback"
        read_op = DynWin32.begin_read_file(server, rx)
        write_op = DynWin32.begin_write_file(client, payload)

        def writer() -> None:
            time.sleep(0.02)
            assert write_op.wait() == len(payload)

        t = threading.Thread(target=writer)
        t.start()
        n = read_op.wait()
        t.join(timeout=5.0)
        assert n == len(payload)
        assert bytes(rx[:n]) == payload
    finally:
        client.close()
        server.close()


# ======================================================================
# 4. Subsystem lifecycle (Winsock, GDI+, Media Foundation)
# ======================================================================


def test_subsystem_lifecycle_winsock_gdiplus_and_media_foundation():
    # Winsock + invoke_with_subsystem(ws2_32!htonl)
    htonl = win32_abi.bind(
        {
            "dll": "ws2_32.dll",
            "entry_point": "htonl",
            "parameters": [{"type": "u32", "direction": "in"}],
            "return_type": "u32",
            "success_rule": "always",
        }
    )

    with init_winsock() as ws1:
        assert isinstance(ws1, DynWin32SubsystemContext)
        assert ws1.subsystem == "winsock"
        assert ws1.closed is False
        require_subsystem(ws1, Win32Subsystem.WINSOCK)
        DynWin32.require_subsystem(ws1, "winsock")

        # Nested ref-counted context
        ws2 = DynWin32.initialize_winsock()
        res = htonl.invoke_with_subsystem(
            ws1, Win32Subsystem.WINSOCK, [DynWin32.u32(0x12345678)]
        )
        assert res.succeeded is True
        assert res.return_value is not None
        assert DynWin32.to_int(res.return_value) == 0x78563412

        # Wrong subsystem kind fails closed
        with pytest.raises(ValueError, match="gdiplus"):
            require_subsystem(ws1, Win32Subsystem.GDI_PLUS)
        with pytest.raises(ValueError, match="gdiplus"):
            htonl.invoke_with_subsystem(
                ws1, Win32Subsystem.GDI_PLUS, [DynWin32.u32(1)]
            )

        ws2.close()
        assert ws2.closed is True
        with pytest.raises(ValueError, match="closed"):
            require_subsystem(ws2, Win32Subsystem.WINSOCK)
        # First context remains active!
        require_subsystem(ws1, Win32Subsystem.WINSOCK)

    assert ws1.closed is True
    with pytest.raises(ValueError, match="closed"):
        htonl.invoke_with_subsystem(ws1, Win32Subsystem.WINSOCK, [DynWin32.u32(1)])

    # GDI+ lifecycle via context manager
    with init_gdi_plus() as gdi:
        assert gdi.subsystem == "gdiplus"
        assert gdi.closed is False
        require_subsystem(gdi, Win32Subsystem.GDI_PLUS)
    assert gdi.closed is True

    # Media Foundation lifecycle (may be absent on minimal Server Core images)
    try:
        with init_media_foundation() as mf:
            assert mf.subsystem == "mediaFoundation"
            assert mf.closed is False
            require_subsystem(mf, Win32Subsystem.MEDIA_FOUNDATION)
        assert mf.closed is True
    except OSError as exc:
        if exc.winerror not in (-2147024770, -2147024769):  # MOD_NOT_FOUND / PROC_NOT_FOUND
            raise


# ======================================================================
# 5. DynWin32CallError(OSError) + .cleanup_failures + .retry_cleanup()
# ======================================================================


def test_call_error_cleanup_failures_and_retry_cleanup():
    create_raw_event = _bind_create_event(owned=False)
    set_handle_info = _bind_set_handle_information()

    raw_res = create_raw_event.invoke(
        [
            DynWin32.null_pointer(),
            DynWin32.bool32(True),
            DynWin32.bool32(False),
            DynWin32.null_pointer(),
        ]
    )
    assert raw_res.succeeded is True
    assert raw_res.return_value is not None
    raw_handle = DynWin32.to_int(raw_res.return_value)
    assert raw_handle != 0

    # Protect handle from CloseHandle so Discard cleanup fails deterministically.
    assert (
        set_handle_info.invoke(
            [
                DynWin32.handle(raw_handle),
                DynWin32.u32(HANDLE_FLAG_PROTECT_FROM_CLOSE),
                DynWin32.u32(HANDLE_FLAG_PROTECT_FROM_CLOSE),
            ]
        ).succeeded
        is True
    )

    discard_contract = json.dumps(
        {
            "version": 3,
            "results": [
                {
                    "target": {"kind": "return"},
                    "onSuccess": {
                        "kind": "defined",
                        "ownership": {"kind": "owned", "cleanup": "close-handle"},
                        "delivery": "discard",
                    },
                    "onFailure": {"kind": "undefined"},
                }
            ],
        }
    )
    memmove_discard = DynWin32Unsafe.bind_unsafe(
        {
            "dll": "ntdll.dll",
            "entry_point": "memmove",
            "calling_convention": "cdecl",
            "parameters": [
                {"type": "handle", "direction": "in"},
                {"type": "pointer", "direction": "in", "nullable": True},
                {"type": "u64", "direction": "in"},
            ],
            "return_type": "handle",
            "return_cleanup": "closeHandle",
            "success_rule": "returnNonNull",
            "call_contract_descriptor": discard_contract,
        }
    )

    caught: DynWin32CallError | None = None
    try:
        memmove_discard.invoke(
            [
                DynWin32.handle(raw_handle),
                DynWin32.null_pointer(),
                DynWin32.u64(0),
            ]
        )
    except DynWin32CallError as err:
        caught = err

    assert caught is not None
    assert isinstance(caught, OSError)
    assert caught.winerror is not None
    assert len(caught.cleanup_failures) == 1
    info = dynwinrt.inspect_error(caught)
    assert info.code == caught.dynwinrt_code == "ERR_WIN32_CLEANUP_FAILED"
    assert info.retryable is caught.dynwinrt_retryable is True
    assert info.surface == "win32" and info.hresult == caught.winerror
    assert info.remediation
    failure = caught.cleanup_failures[0]
    assert isinstance(failure, DynWin32CleanupFailure)
    assert failure.target_kind == "return"
    assert failure.parameter_index is None
    assert failure.field_index is None
    assert failure.resource.value == raw_handle
    assert failure.resource.closed is False

    # Retry while still protected fails and retains owner
    with pytest.raises(OSError):
        caught.retry_cleanup()
    assert failure.resource.closed is False

    # Clear protection and retry -> closes deterministically without re-invoking memmove!
    assert (
        set_handle_info.invoke(
            [
                DynWin32.handle(raw_handle),
                DynWin32.u32(HANDLE_FLAG_PROTECT_FROM_CLOSE),
                DynWin32.u32(0),
            ]
        ).succeeded
        is True
    )
    caught.retry_cleanup()
    assert failure.resource.closed is True
    # Idempotent subsequent retry
    caught.retry_cleanup()


def test_win32_diagnostics_count_shared_allocation_once():
    local_alloc = win32_abi.bind({
        "dll": "kernel32.dll",
        "entry_point": "LocalAlloc",
        "parameters": [
            {"type": "u32", "direction": "in"},
            {"type": "u64" if ctypes.sizeof(ctypes.c_size_t) == 8 else "u32", "direction": "in"},
        ],
        "return_type": "handle",
        "return_cleanup": "localFree",
        "success_rule": "returnNonNull",
        "capture_last_error": True,
    })
    gc.collect()
    before = dynwinrt.get_runtime_diagnostics().win32
    result = local_alloc.invoke([DynWin32.u32(0), DynWin32.usize(16)])
    owner = DynWin32.to_resource(result.return_value)
    assert owner is not None
    live = dynwinrt.get_runtime_diagnostics().win32
    assert live.allocations == before.allocations + 1
    assert live.resources == before.resources + 1
    del owner
    gc.collect()
    assert dynwinrt.get_runtime_diagnostics().win32.allocations == live.allocations
    del result
    gc.collect()
    assert dynwinrt.get_runtime_diagnostics().win32 == before


def test_resource_fallible_close_retains_owner_until_retry_succeeds():
    before = dynwinrt.get_runtime_diagnostics().win32.resources
    create_event = _bind_create_event(owned=True)
    set_handle_info = _bind_set_handle_information()

    ev = DynWin32.to_resource(
        create_event.invoke(
            [
                DynWin32.null_pointer(),
                DynWin32.bool32(True),
                DynWin32.bool32(False),
                DynWin32.null_pointer(),
            ]
        ).return_value
    )
    assert ev is not None
    handle_bits = ev.value

    assert (
        set_handle_info.invoke(
            [
                DynWin32.handle(ev),
                DynWin32.u32(HANDLE_FLAG_PROTECT_FROM_CLOSE),
                DynWin32.u32(HANDLE_FLAG_PROTECT_FROM_CLOSE),
            ]
        ).succeeded
        is True
    )
    with pytest.raises(OSError):
        ev.close()
    assert ev.closed is False
    assert ev.value == handle_bits
    assert dynwinrt.get_runtime_diagnostics().win32.resources == before + 1

    assert (
        set_handle_info.invoke(
            [
                DynWin32.handle(ev),
                DynWin32.u32(HANDLE_FLAG_PROTECT_FROM_CLOSE),
                DynWin32.u32(0),
            ]
        ).succeeded
        is True
    )
    ev.close()
    assert ev.closed is True
    assert dynwinrt.get_runtime_diagnostics().win32.resources == before


# ======================================================================
# 6. Fail-closed negative validation & multi-threaded concurrency
# ======================================================================


def test_fail_closed_negative_validations():
    # Unknown function/parameter spec keys & duplicate aliases
    with pytest.raises(ValueError, match="Unknown Win32 function specification field"):
        win32_abi.bind(
            {"dll": "kernel32.dll", "entry_point": "GetCurrentProcessId", "extra": 1}
        )
    with pytest.raises(ValueError, match="Duplicate"):
        win32_abi.bind(
            {
                "dll": "kernel32.dll",
                "entryPoint": "GetCurrentProcessId",
                "entry_point": "GetCurrentProcessId",
            }
        )
    with pytest.raises(ValueError, match="Unknown Win32 parameter specification field"):
        win32_abi.bind(
            {
                "dll": "kernel32.dll",
                "entry_point": "GetCurrentProcessId",
                "parameters": [{"type": "u32", "direction": "in", "badKey": True}],
            }
        )

    # Non-bare DLL path rejected
    with pytest.raises(ValueError):
        win32_abi.bind(
            {"dll": r"C:\Windows\System32\kernel32.dll", "entry_point": "GetCurrentProcessId"}
        )

    # Unknown aggregate descriptor key rejected
    bad_desc = json.loads(POINT_DESCRIPTOR)
    bad_desc["unexpected"] = True
    with pytest.raises(ValueError):
        DynWin32NativeStruct(bad_desc)

    # Forged resource construction blocked
    with pytest.raises(TypeError):
        DynWin32Resource()  # type: ignore[call-arg]

    # Arbitrary numeric address rejected on safe DynWin32.data_pointer / writable_data_pointer
    with pytest.raises(TypeError, match="dynwinrt.win32.unsafe"):
        DynWin32.data_pointer(0x1234)  # type: ignore[arg-type]
    with pytest.raises(TypeError, match="dynwinrt.win32.unsafe"):
        DynWin32.writable_data_pointer(0x1234)  # type: ignore[arg-type]

    # Read-only bytes and read-only memoryview rejected for writable output
    with pytest.raises((TypeError, BufferError)):
        DynWin32.writable_data_pointer(b"immutable")  # type: ignore[arg-type]
    with pytest.raises((TypeError, BufferError)):
        DynWin32.writable_data_pointer(memoryview(b"immutable"))
    with pytest.raises((TypeError, BufferError)):
        DynWin32.aligned_writable_data_pointer(b"immutable", 4)  # type: ignore[arg-type]

    # Non-contiguous, multi-dimensional, and non-1-byte memoryviews rejected
    raw = bytearray(16)
    with memoryview(raw)[::2] as strided:
        with pytest.raises(BufferError, match="contiguous"):
            DynWin32.data_pointer(strided)
        with pytest.raises(BufferError, match="contiguous"):
            DynWin32.writable_data_pointer(strided)
    with memoryview(raw).cast("B", (4, 4)) as view_2d:
        with pytest.raises(BufferError, match="1-dimensional"):
            DynWin32.data_pointer(view_2d)
        with pytest.raises(BufferError, match="1-dimensional"):
            DynWin32.writable_data_pointer(view_2d)
    with memoryview(raw).cast("I") as view_u32:
        with pytest.raises(BufferError, match="1-byte itemsize"):
            DynWin32.data_pointer(view_u32)
        with pytest.raises(BufferError, match="1-byte itemsize"):
            DynWin32.writable_data_pointer(view_u32)

    # Invalid alignments rejected (owned 8-byte-aligned staging handles any valid 1/2/4/8 alignment)
    for bad_align in (0, 3, 16):
        with pytest.raises(ValueError, match="alignment"):
            DynWin32.aligned_writable_data_pointer(raw, bad_align)
        with pytest.raises(ValueError, match="alignment"):
            DynWin32.aligned_data_pointer(raw, bad_align)

    # Non-nullable None checks
    with pytest.raises(ValueError, match="nullable"):
        DynWin32.handle(None)
    with pytest.raises(ValueError, match="nullable"):
        DynWin32.data_pointer(None)
    with pytest.raises(ValueError, match="nullable"):
        DynWin32.writable_data_pointer(None)
    with pytest.raises(ValueError, match="nullable"):
        DynWin32.wide_string(None)
    with pytest.raises(ValueError, match="nullable"):
        DynWin32.ansi_string(None)
    with pytest.raises(ValueError, match="nullable"):
        win32_abi.native_struct(None, RECT_DESCRIPTOR)

    # Strict bool/int checks & string validation
    with pytest.raises(TypeError):
        DynWin32.i32(True)
    with pytest.raises(TypeError):
        DynWin32.bool32(1)  # type: ignore[arg-type]
    with pytest.raises(ValueError, match="embedded NUL"):
        DynWin32.wide_string("a\x00b")
    with pytest.raises(ValueError, match="ASCII"):
        DynWin32.ansi_string("café")

    # Closed resource & wrong cleanup kind fail closed
    create_event = _bind_create_event(owned=True)
    ev = DynWin32.to_resource(
        create_event.invoke(
            [
                DynWin32.null_pointer(),
                DynWin32.bool32(True),
                DynWin32.bool32(False),
                DynWin32.null_pointer(),
            ]
        ).return_value
    )
    assert ev is not None
    with pytest.raises(ValueError, match="cleanup"):
        DynWin32.resource(ev, "regCloseKey")
    # Read-only bytes rejected for begin_read_file
    with pytest.raises((TypeError, BufferError)):
        DynWin32.begin_read_file(ev, b"readonly")  # type: ignore[arg-type]
    with pytest.raises((TypeError, BufferError)):
        DynWin32.begin_read_directory_changes(ev, b"readonly", False, 1)  # type: ignore[arg-type]
    with pytest.raises(TypeError, match="watch_subtree"):
        DynWin32.begin_read_directory_changes(ev, bytearray(16), 1, 1)  # type: ignore[arg-type]
    with pytest.raises(TypeError, match="notify_filter"):
        DynWin32.begin_read_directory_changes(ev, bytearray(16), False, True)
    for invalid_filter in (-1, 2**32):
        with pytest.raises(OverflowError, match="notify_filter"):
            DynWin32.begin_read_directory_changes(ev, bytearray(16), False, invalid_filter)
    assert not ev.busy
    connect = DynWin32.begin_connect_named_pipe(ev)
    assert connect.kind == "connectNamedPipe" and ev.busy
    connect.cancel()
    assert not ev.busy
    changes = DynWin32.begin_read_directory_changes(ev, bytearray(16), True, 0xFFFFFFFF)
    assert changes.kind == "readDirectoryChanges" and ev.busy
    changes.cancel()
    assert not ev.busy
    # Managed resource passed to a handle parameter without matching resource_cleanup fails closed
    untyped_set_event = win32_abi.bind(
        {
            "dll": "kernel32.dll",
            "entry_point": "SetEvent",
            "parameters": [{"type": "handle", "direction": "in"}],
            "return_type": "bool32",
            "success_rule": "returnNonZero",
        }
    )
    with pytest.raises(DynWin32CallError, match="cleanup kind does not match") as err:
        untyped_set_event.invoke([DynWin32.handle(ev)])
    info = dynwinrt.inspect_error(err.value)
    assert info.surface == "win32" and not info.retryable
    assert not err.value.cleanup_failures and info.code == "ERR_INVALID_ARGUMENT"
    ev.close()
    with pytest.raises(ValueError, match="closed"):
        DynWin32.handle(ev)
    with pytest.raises(ValueError, match="closed"):
        DynWin32.resource(ev, "closeHandle")
    with pytest.raises(RuntimeError, match="closed"):
        with ev:
            pass

    # Unsafe pointer_address & raw_pointer sanity
    p_null = DynWin32Unsafe.raw_pointer(None)
    assert DynWin32Unsafe.pointer_address(p_null) == 0
    p_addr = DynWin32Unsafe.raw_pointer(0x1000)
    assert DynWin32Unsafe.pointer_address(p_addr) == 0x1000
    buf = bytearray(8)
    p_buf = DynWin32.writable_data_pointer(buf)
    assert DynWin32Unsafe.pointer_address(p_buf) != 0


def test_multithreaded_concurrent_win32_invocations():
    get_pid = win32_abi.bind(
        {
            "dll": "kernel32.dll",
            "entry_point": "GetCurrentProcessId",
            "parameters": [],
            "return_type": "u32",
            "success_rule": "always",
        }
    )
    pt_in_rect = win32_abi.bind(
        {
            "dll": "user32.dll",
            "entry_point": "PtInRect",
            "parameters": [
                {
                    "type": "pointer",
                    "direction": "in",
                    "pointee_descriptor": RECT_DESCRIPTOR,
                },
                {
                    "type": "pointer",
                    "direction": "in",
                    "aggregate_descriptor": POINT_DESCRIPTOR,
                },
            ],
            "return_type": "bool32",
            "success_rule": "always",
        }
    )

    expected_pid = os.getpid()

    def worker(worker_id: int) -> None:
        rect = DynWin32NativeStruct(RECT_DESCRIPTOR)
        rect.set_field("left", 0)
        rect.set_field("top", 0)
        rect.set_field("right", 100)
        rect.set_field("bottom", 100)
        pt = DynWin32NativeStruct(POINT_DESCRIPTOR)
        for i in range(40):
            assert get_pid.invoke_u32() == expected_pid
            x = (worker_id * 7 + i) % 150
            pt.set_field("x", x)
            pt.set_field("y", 50)
            inside = pt_in_rect.invoke_bool32(
                [
                    win32_abi.native_struct(rect, RECT_DESCRIPTOR),
                    win32_abi.native_struct_value(pt, POINT_DESCRIPTOR),
                ]
            )
            assert inside == (0 <= x < 100)

    with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
        futures = [pool.submit(worker, i) for i in range(8)]
        for fut in futures:
            fut.result()


def test_writable_buffer_shrink_before_dispatch_fails_closed():
    get_sys_dir = win32_abi.bind(
        {
            "dll": "kernel32.dll",
            "entry_point": "GetSystemDirectoryW",
            "parameters": [
                {"type": "pointer", "direction": "in"},
                {"type": "u32", "direction": "in"},
            ],
            "return_type": "u32",
            "success_rule": "returnNonZero",
            "capture_last_error": True,
        }
    )

    # Case A: shrinking bytearray after constructing writable_data_pointer fails before Win32 dispatch
    buf = DynWin32.allocate_buffer(520)
    ptr = DynWin32.writable_data_pointer(buf)
    assert ptr.byte_length == 520
    assert DynWin32.u32(1).byte_length is None
    buf.clear()
    with pytest.raises(ValueError, match="shrank from 520 bytes to 0 bytes"):
        get_sys_dir.invoke([ptr, DynWin32.u32(260)])

    # Case B: shrinking bytearray between buffer_length() and writable_data_pointer(expected_length=...)
    buf2 = DynWin32.allocate_buffer(520)
    measured = DynWin32.buffer_length(buf2)
    assert measured == 520
    del buf2[4:]
    with pytest.raises(ValueError, match="smaller than expected_length"):
        DynWin32.writable_data_pointer(buf2, expected_length=measured)
    with pytest.raises(ValueError, match="smaller than expected_length"):
        DynWin32.aligned_writable_data_pointer(buf2, 2, expected_length=measured)

    # Case C: read-only data_pointer enforces expected_length
    with pytest.raises(ValueError, match="smaller than expected_length"):
        DynWin32.data_pointer(b"tiny", expected_length=16)


def test_nested_memoryview_peeling_and_writable_staging_copyback():
    get_sys_dir = win32_abi.bind(
        {
            "dll": "kernel32.dll",
            "entry_point": "GetSystemDirectoryW",
            "parameters": [
                {"type": "pointer", "direction": "in"},
                {"type": "u32", "direction": "in"},
            ],
            "return_type": "u32",
            "success_rule": "returnNonZero",
            "capture_last_error": True,
        }
    )

    # Reference output
    ref_buf = bytearray(520)
    ref_res = get_sys_dir.invoke(
        [DynWin32.writable_data_pointer(ref_buf), DynWin32.u32(260)]
    )
    assert ref_res.succeeded is True
    assert ref_res.return_value is not None
    expected_chars = DynWin32.to_int(ref_res.return_value)
    expected_dir = bytes(ref_buf[: expected_chars * 2]).decode("utf-16-le")

    # 3-level nested memoryview over an odd-offset slice of bytearray
    backing = bytearray(b"\xaa" * 600)
    with memoryview(backing) as mv1:
        with memoryview(mv1[7:555]) as mv2:
            with memoryview(mv2[2:522]) as mv3:
                ptr = DynWin32.aligned_writable_data_pointer(mv3, 4)
                assert ptr.byte_length == 520
                res = get_sys_dir.invoke([ptr, DynWin32.u32(260)])
                assert res.succeeded is True
                assert res.return_value is not None
                chars = DynWin32.to_int(res.return_value)
                assert chars == expected_chars
                assert bytes(mv3[: chars * 2]).decode("utf-16-le") == expected_dir

    # Surrounding guard bytes untouched; exact slice [9:9+chars*2] received copy-back
    assert backing[:9] == b"\xaa" * 9
    assert backing[529:] == b"\xaa" * 71
    assert bytes(backing[9 : 9 + expected_chars * 2]).decode("utf-16-le") == expected_dir

    # Nested memoryview over bytes for read-only helpers + overlapped pipe I/O
    raw_ro = b"0123456789abcdef"
    with memoryview(raw_ro) as ro1:
        with memoryview(ro1[2:12]) as ro2:
            ro_ptr = DynWin32.data_pointer(ro2)
            assert ro_ptr.byte_length == 10
            assert DynWin32.buffer_length(ro2) == 10
            assert DynWin32.copy_buffer(ro2, 4) == b"2345"

            server, client = _create_connected_overlapped_pipe_pair()
            try:
                rx_backing = bytearray(b"\x55" * 40)
                with memoryview(rx_backing) as rx1:
                    with memoryview(rx1[4:24]) as rx2:
                        read_op = DynWin32.begin_read_file(server, rx2)
                        write_op = DynWin32.begin_write_file(client, ro2)
                        assert write_op.wait() == 10
                        assert read_op.wait() == 10
                assert rx_backing[:4] == b"\x55" * 4
                assert bytes(rx_backing[4:14]) == b"23456789ab"
                assert rx_backing[24:] == b"\x55" * 16
            finally:
                client.close()
                server.close()


def test_overlapping_writable_buffers_rejected_before_dispatch():
    get_system_times = win32_abi.bind(
        {
            "dll": "kernel32.dll",
            "entry_point": "GetSystemTimes",
            "parameters": [
                {"type": "pointer", "direction": "in", "nullable": True},
                {"type": "pointer", "direction": "in", "nullable": True},
                {"type": "pointer", "direction": "in", "nullable": True},
            ],
            "return_type": "bool32",
            "success_rule": "returnNonZero",
            "capture_last_error": True,
        }
    )

    # Disjoint slices of the same bytearray succeed and populate all 3 FILETIMEs
    buf = bytearray(24)
    with memoryview(buf) as mv:
        s0, s1, s2 = mv[0:8], mv[8:16], mv[16:24]
        res = get_system_times.invoke(
            [
                DynWin32.writable_data_pointer(s0),
                DynWin32.writable_data_pointer(s1),
                DynWin32.writable_data_pointer(s2),
            ]
        )
        assert res.succeeded is True
        idle = int.from_bytes(buf[0:8], "little")
        kernel = int.from_bytes(buf[8:16], "little")
        user = int.from_bytes(buf[16:24], "little")
        assert idle > 0 and kernel > 0 and user > 0

        # Overlapping slices fail closed with ValueError BEFORE touching native code
        sentinel = bytes([0xCC] * 24)
        buf[:] = sentinel
        overlap0, overlap1, disjoint2 = mv[0:8], mv[4:12], mv[16:24]
        with pytest.raises(
            ValueError,
            match="overlapping writable buffers are not allowed in a single Win32 call",
        ):
            get_system_times.invoke(
                [
                    DynWin32.writable_data_pointer(overlap0),
                    DynWin32.writable_data_pointer(overlap1),
                    DynWin32.writable_data_pointer(disjoint2),
                ]
            )
        assert bytes(buf) == sentinel

        # Identical bytearray passed twice as writable output also fails closed
        with pytest.raises(
            ValueError,
            match="overlapping writable buffers are not allowed in a single Win32 call",
        ):
            get_system_times.invoke(
                [
                    DynWin32.writable_data_pointer(s0),
                    DynWin32.writable_data_pointer(s0),
                    DynWin32.null_pointer(),
                ]
            )
        assert bytes(buf) == sentinel

        # Writable buffer overlapping an unsafe raw_pointer on the same bytes fails closed
        with pytest.raises(
            ValueError,
            match="overlapping writable buffers are not allowed in a single Win32 call",
        ):
            get_system_times.invoke(
                [
                    DynWin32.writable_data_pointer(s0),
                    DynWin32Unsafe.raw_pointer(mv[4:12]),
                    DynWin32.null_pointer(),
                ]
            )
        assert bytes(buf) == sentinel


def test_third_party_pep3118_exporter_and_subclasses_rejected_on_safe_paths():
    class SubBytes(bytes):
        pass

    class SubByteArray(bytearray):
        pass

    exporters: list[object] = [
        array.array("B", [1, 2, 3, 4, 5, 6, 7, 8]),
        ctypes.create_string_buffer(16),
        SubBytes(b"0123456789abcdef"),
        SubByteArray(16),
    ]
    if sys.version_info >= (3, 12):

        class CustomExporter:
            def __init__(self) -> None:
                self._buf = bytearray(16)

            def __buffer__(self, flags: int) -> memoryview:
                return memoryview(self._buf)

        class SpoofingByteArray(bytearray):
            def __init__(self) -> None:
                super().__init__(16)
                self._other = bytearray(b"X" * 32)

            def __buffer__(self, flags: int) -> memoryview:
                return memoryview(self._other)

        exporters.append(CustomExporter())
        exporters.append(SpoofingByteArray())

    create_event = _bind_create_event(owned=True)
    ev = DynWin32.to_resource(
        create_event.invoke(
            [
                DynWin32.null_pointer(),
                DynWin32.bool32(True),
                DynWin32.bool32(False),
                DynWin32.null_pointer(),
            ]
        ).return_value
    )
    assert ev is not None

    with ev:
        for exporter in exporters:
            with pytest.raises(TypeError):
                DynWin32.data_pointer(exporter)  # type: ignore[arg-type]
            with pytest.raises(TypeError):
                DynWin32.writable_data_pointer(exporter)  # type: ignore[arg-type]
            with pytest.raises(TypeError):
                DynWin32.aligned_data_pointer(exporter, 4)  # type: ignore[arg-type]
            with pytest.raises(TypeError):
                DynWin32.aligned_writable_data_pointer(exporter, 4)  # type: ignore[arg-type]
            with pytest.raises(TypeError):
                DynWin32.buffer_length(exporter)  # type: ignore[arg-type]
            with pytest.raises(TypeError):
                DynWin32.copy_buffer(exporter)  # type: ignore[arg-type]
            with pytest.raises(TypeError):
                DynWin32.begin_read_file(ev, exporter)  # type: ignore[arg-type]
            with pytest.raises(TypeError):
                DynWin32.begin_write_file(ev, exporter)  # type: ignore[arg-type]
            with pytest.raises(TypeError):
                DynWin32NativeStruct(POINT_DESCRIPTOR, exporter)  # type: ignore[arg-type]
            # Even wrapped in nested memoryviews, non-exact/third-party roots are rejected
            with memoryview(exporter) as mv1:  # type: ignore[arg-type]
                with memoryview(mv1) as mv2:
                    with pytest.raises(TypeError):
                        DynWin32.data_pointer(mv2)
                    with pytest.raises(TypeError):
                        DynWin32.writable_data_pointer(mv2)


def test_gc_breaks_carrier_cycles_for_value_and_overlapped_op():
    # 1. DynWin32.writable_data_pointer exposes its exact bytearray via tp_traverse
    ba_safe = bytearray(32)
    safe_val = DynWin32.writable_data_pointer(ba_safe)
    assert any(ref is ba_safe for ref in gc.get_referents(safe_val))
    del safe_val, ba_safe

    # 2. bytearray subclass holding its own DynWin32Unsafe.raw_pointer carrier collects cleanly
    class CyclicByteArray(bytearray):
        carrier: object

    ba_unsafe = CyclicByteArray(32)
    ba_unsafe.carrier = DynWin32Unsafe.raw_pointer(ba_unsafe)
    assert any(ref is ba_unsafe for ref in gc.get_referents(ba_unsafe.carrier))
    ref_unsafe = weakref.ref(ba_unsafe)
    del ba_unsafe
    gc.collect()
    assert ref_unsafe() is None

    # 3. DynWin32OverlappedOperation exposes its target buffer via tp_traverse and
    #    releases its async lease cleanly when GC'd
    server, client = _create_connected_overlapped_pipe_pair()
    try:
        ba_io = bytearray(32)
        op = DynWin32.begin_read_file(server, ba_io)
        assert server.busy is True
        assert any(ref is ba_io for ref in gc.get_referents(op))
        del op, ba_io
        gc.collect()
        assert server.busy is False
    finally:
        client.close()
        server.close()


def test_unclosed_event_loop_dropped_after_overlapped_completion_is_gc_collected():
    server, client = _create_connected_overlapped_pipe_pair()
    try:
        loop = asyncio.new_event_loop()
        rx = bytearray(64)
        read_op = DynWin32.begin_read_file(server, rx)
        fut = read_op.to_future(loop=loop)
        assert server.busy is True

        # Trigger real IOCP completion so the relay thread posts the delivery
        # callback onto `loop._ready` via `call_soon_threadsafe`.
        assert DynWin32.begin_write_file(client, b"queued-on-unclosed-loop").wait() == 23
        deadline = time.monotonic() + 3.0
        while not getattr(loop, "_ready", None) and time.monotonic() < deadline:
            time.sleep(0.005)
        assert len(getattr(loop, "_ready")) >= 1

        # Drop the unclosed loop and future without running or closing the loop.
        # `call_soon_threadsafe` appends to `loop._ready` before `_write_to_self()`
        # returns on the relay thread, so give the relay frame a bounded window
        # to finish unwinding before asserting GC collection.
        loop_ref = weakref.ref(loop)
        fut_ref = weakref.ref(fut)
        del fut, read_op, rx, loop
        with warnings.catch_warnings():
            warnings.simplefilter("ignore", ResourceWarning)
            gc_deadline = time.monotonic() + 3.0
            while (loop_ref() is not None or server.busy) and time.monotonic() < gc_deadline:
                gc.collect()
                if loop_ref() is not None or server.busy:
                    time.sleep(0.01)

        assert loop_ref() is None, "Unclosed asyncio event loop was retained by IOCP callback"
        assert fut_ref() is None
        assert server.busy is False, "File async lease remained busy after loop GC"
    finally:
        client.close()
        server.close()


# ======================================================================
# 7. Strict mypy & optional pyright typing checks
# ======================================================================


def _resolve_pyright_command() -> list[str] | None:
    configured = os.environ.get("DYNWINRT_PYRIGHT")
    if configured:
        path = Path(configured)
        if path.is_file():
            return [str(path)]
        found = shutil.which(configured)
        assert found is not None, f"Configured DYNWINRT_PYRIGHT not found: {configured}"
        return [found]
    for name in ("pyright.exe", "pyright.cmd"):
        venv_candidate = Path(sys.executable).parent / name
        if venv_candidate.is_file():
            return [str(venv_candidate)]
    for candidate in ("pyright.cmd", "pyright"):
        found = shutil.which(candidate)
        if found is not None:
            return [found]
    if importlib.util.find_spec("pyright") is not None:
        return [sys.executable, "-m", "pyright"]
    return None


def _write_typing_fixtures(tmp_path: Path) -> tuple[Path, Path, Path]:
    positive = tmp_path / "win32_typing_positive.py"
    positive.write_text(
        """
import asyncio
from pathlib import Path
from dynwinrt.com.abi import DynComValue
import dynwinrt.win32 as win32
import dynwinrt.win32.abi as win32_abi
import dynwinrt.win32.unsafe as win32_unsafe

with win32_unsafe.create_callback(["handle", "pointer"], "bool32", lambda: 0) as callback:
    address: int = callback.address
    error: str | None = callback.take_error()

def check_bitmap(dc: win32.DynWin32Resource[win32.HDC], bitmap: win32.DynWin32Resource[win32.HBITMAP]) -> bytes:
    with win32.select_bitmap(dc, bitmap) as guard:
        _restored: bool = guard.restored
    _guard: win32.DynWin32SelectedBitmap = win32.DynWin32.select_bitmap(dc, bitmap)
    _guard.restore()
    _guard.close()
    image: win32.DynWin32BitmapBgra = win32.read_bitmap_bgra(dc, bitmap)
    _length: int = image.height * image.stride
    return win32.DynWin32.read_bitmap_bgra(dc.value, bitmap).pixels

async def check_async(res_handle: win32.DynWin32Resource, menu: win32.DynWin32Resource[win32.HMENU]) -> int:
    with win32.DynWin32MessageWindow() as window:
        with win32.load_icon_from_file(Path("tray.ico"), width=16, height=16) as icon:
            _icon_handle: win32.HICON = icon.value
        _hwnd: win32.HWND = window.hwnd
        _text: str | None = win32.read_clipboard_text(window.hwnd)
        win32.write_clipboard_text("text", owner_hwnd=None)
        blob: bytes = win32.protect_data(bytearray(), scope=win32.DpapiScope.CURRENT_USER)
        _result: tuple[bytes, str | None] = win32.unprotect_data(blob, entropy=memoryview(b""))
        win32.clear_clipboard()
        window.register_hot_key(hotkey_id=1, modifiers=0x4007, vk=0x87)
        window.unregister_hot_key(hotkey_id=1)
        window.subscribe(0x8001)
        window.post_message(0x8001, 42, -7)
        _event: win32.DynWin32WindowMessage = await window.next_message()
        _sender: win32.HWND = _event.hwnd
        x, y = win32.signed_loword(_event.wparam), win32.signed_hiword(_event.wparam)
        _command: int = await window.track_popup_menu_async(menu, x, y, flags=2)
        _sync: int = window.track_popup_menu(menu, win32.loword(x), win32.hiword(y))
    sub: win32.Win32Subsystem = win32.Win32Subsystem.WINSOCK
    with win32.init_winsock() as ctx:
        win32.require_subsystem(ctx, sub)
        fn: win32_abi.DynWin32Function = win32_abi.bind(
            {"dll": "kernel32.dll", "entry_point": "GetCurrentProcessId"}
        )
        pid: int = fn.invoke_u32()
        _ticks: int = win32_abi.bind({"dll": "kernel32.dll", "entry_point": "GetTickCount64", "return_type": "u64"}).invoke_wide_int([])
        res: win32_abi.DynWin32CallResult = fn.invoke([])
        val: win32.DynWin32Value | None = res.return_value
        _managed: DynComValue | None = win32.DynWin32.to_com_object(res.outputs[0])
        _borrow = win32.DynWin32.com_object(_managed, "00000000-0000-0000-c000-000000000046", False, True)
        if val is not None:
            _n: int = win32.DynWin32.to_int(val)
        _ = pid

    s = win32.DynWin32NativeStruct("{}")
    win32_abi.assert_native_struct_layout(s, "{}")
    _size: int = s.byte_size
    _names: tuple[str, ...] = s.field_names
    _raw: bytes = s.to_bytes()
    _sub: win32.DynWin32NativeStruct = s.get_nested_view(0)
    _ansi: str = s.read_ansi_field(0)
    s.write_ansi_field(0, "ascii")
    s.set_handle_field("h", res_handle, "closeHandle", True)
    s.set_counted_buffer_field("p", "n", b"abc", True)
    _out_bytes: bytes | None = s.take_result_bytes("p", "n", "localFree")
    _ptr: win32.DynWin32Value = win32_abi.native_struct(s, "{}")
    _byval: win32.DynWin32Value = win32_abi.native_struct_value(s, "{}")
    _addr: int = win32_unsafe.DynWin32Unsafe.pointer_address(_ptr)
    _unsafe_fn: win32_abi.DynWin32Function = win32_unsafe.DynWin32Unsafe.bind_unsafe({})
    _ = (_sub, _ansi, _out_bytes)

    buf = bytearray(16)
    ro: win32.DynWin32Value = win32.DynWin32.data_pointer(b"abc", expected_length=3)
    rw: win32.DynWin32Value = win32.DynWin32.writable_data_pointer(buf, expected_length=16)
    _ro_len: int | None = ro.byte_length
    _rw_len: int | None = rw.byte_length

    loop = asyncio.get_running_loop()
    op: win32.DynWin32OverlappedOperation = win32.DynWin32.begin_read_file(
        res_handle, buf
    )
    fut: asyncio.Future[int] = op.to_future(loop=loop)
    n_fut: int = await fut
    n_op: int = await win32.DynWin32.begin_write_file(res_handle, b"ok")
    n_connect: int = await win32.DynWin32.begin_connect_named_pipe(res_handle)
    n_changes: int = win32.DynWin32.begin_read_directory_changes(
        res_handle, buf, False, 1
    ).wait()

    try:
        raise win32.DynWin32CallError("boom", winerror=6)
    except OSError as exc:
        if isinstance(exc, win32.DynWin32CallError):
            failures: tuple[win32.DynWin32CleanupFailure, ...] = exc.cleanup_failures
            exc.retry_cleanup()
            _ = failures
    return n_fut + n_op + n_connect + n_changes
""",
        encoding="utf-8",
    )

    mypy_negative = tmp_path / "win32_typing_mypy_negative.py"
    mypy_negative.write_text(
        """
import dynwinrt.win32 as win32
import dynwinrt.win32.abi as win32_abi

win32.DynWin32Unsafe  # type: ignore[attr-defined]
win32.DynWin32MessageWindow().subscribe("bad")  # type: ignore[arg-type]
win32.DynWin32MessageWindow().register_hot_key(1, "bad", 65)  # type: ignore[arg-type]
win32.DynWin32MessageWindow().unregister_hot_key("bad")  # type: ignore[arg-type]
win32.loword("bad")  # type: ignore[arg-type]
win32.load_icon_from_file(b"bad")  # type: ignore[arg-type]
win32.write_clipboard_text(b"bad")  # type: ignore[arg-type]
win32.protect_data(b"", scope=4)  # type: ignore[arg-type]
win32.unprotect_data(b"", entropy="bad")  # type: ignore[arg-type]
win32.read_clipboard_text(win32.load_icon_from_file("bad.ico"))  # type: ignore[arg-type]
win32.clear_clipboard(win32.HMENU(1))  # type: ignore[arg-type]
def invalid_bitmap(dc: win32.DynWin32Resource[win32.HDC], bitmap: win32.DynWin32Resource[win32.HBITMAP]) -> None:
    win32.select_bitmap(dc.value, bitmap)  # type: ignore[arg-type]
    win32.DynWin32.select_bitmap(bitmap, dc)  # type: ignore[arg-type]
    win32.read_bitmap_bgra(dc, bitmap.value)  # type: ignore[arg-type]
    win32.DynWin32.read_bitmap_bgra(bitmap.value, bitmap)  # type: ignore[arg-type]
win32.DynWin32MessageWindow().track_popup_menu(win32.load_icon_from_file("bad.ico"), 0, 0)  # type: ignore[arg-type]
async def invalid_popup() -> None:
    await win32.DynWin32MessageWindow().track_popup_menu_async(1, 0, 0)  # type: ignore[arg-type]
win32.DynWin32Function  # type: ignore[attr-defined]
win32_abi.DynWin32Unsafe  # type: ignore[attr-defined]
def invalid_wide(fn: win32_abi.DynWin32Function) -> None:
    fn.invoke_wide_int([1])  # type: ignore[list-item]
win32.create_callback  # type: ignore[attr-defined]
import dynwinrt.win32.unsafe as unsafe_callbacks
unsafe_callbacks.create_callback([], "struct", lambda: 0)  # type: ignore[arg-type]
win32.DynWin32.bind_unsafe  # type: ignore[attr-defined]
win32.DynWin32.writable_data_pointer(b"ro")  # type: ignore[arg-type]
def invalid_io(handle: win32.DynWin32Resource) -> None:
    win32.DynWin32.begin_connect_named_pipe(1)  # type: ignore[arg-type]
    win32.DynWin32.begin_read_directory_changes(handle, b"ro", False, 1)  # type: ignore[arg-type]
win32.DynWin32.bool32(1)  # type: ignore[arg-type]
win32.DynWin32.to_com_object(1)  # type: ignore[arg-type]
win32.DynWin32.com_object(None, "iid", True, "true")  # type: ignore[arg-type]
win32.DynWin32.i32("bad")  # type: ignore[arg-type]
win32.DynWin32NativeStruct("{}").set_counted_buffer_field("p", "n", bytearray(b"mut"))  # type: ignore[arg-type]
""",
        encoding="utf-8",
    )

    pyright_negative = tmp_path / "win32_typing_pyright_negative.py"
    pyright_negative.write_text(
        """
import dynwinrt.win32 as win32
import dynwinrt.win32.abi as win32_abi

win32.DynWin32Unsafe  # pyright: ignore[reportAttributeAccessIssue, reportUnknownMemberType]
win32.DynWin32MessageWindow().subscribe("bad")  # pyright: ignore[reportArgumentType]
win32.DynWin32MessageWindow().register_hot_key(1, "bad", 65)  # pyright: ignore[reportArgumentType]
win32.DynWin32MessageWindow().unregister_hot_key("bad")  # pyright: ignore[reportArgumentType]
win32.loword("bad")  # pyright: ignore[reportArgumentType]
win32.load_icon_from_file(b"bad")  # pyright: ignore[reportArgumentType]
win32.write_clipboard_text(b"bad")  # pyright: ignore[reportArgumentType]
win32.protect_data(b"", scope=4)  # pyright: ignore[reportArgumentType]
win32.unprotect_data(b"", entropy="bad")  # pyright: ignore[reportArgumentType]
win32.read_clipboard_text(win32.load_icon_from_file("bad.ico"))  # pyright: ignore[reportArgumentType]
win32.clear_clipboard(win32.HMENU(1))  # pyright: ignore[reportArgumentType]
def invalid_bitmap(dc: win32.DynWin32Resource[win32.HDC], bitmap: win32.DynWin32Resource[win32.HBITMAP]) -> None:
    win32.select_bitmap(dc.value, bitmap)  # pyright: ignore[reportArgumentType]
    win32.DynWin32.select_bitmap(bitmap, dc)  # pyright: ignore[reportArgumentType]
    win32.read_bitmap_bgra(dc, bitmap.value)  # pyright: ignore[reportArgumentType]
    win32.DynWin32.read_bitmap_bgra(bitmap.value, bitmap)  # pyright: ignore[reportArgumentType]
win32.DynWin32MessageWindow().track_popup_menu(win32.load_icon_from_file("bad.ico"), 0, 0)  # pyright: ignore[reportArgumentType]
async def invalid_popup() -> None:
    await win32.DynWin32MessageWindow().track_popup_menu_async(1, 0, 0)  # pyright: ignore[reportArgumentType]
win32.DynWin32Function  # pyright: ignore[reportAttributeAccessIssue, reportUnknownMemberType]
win32_abi.DynWin32Unsafe  # pyright: ignore[reportAttributeAccessIssue, reportUnknownMemberType]
def invalid_wide(fn: win32_abi.DynWin32Function) -> None:
    fn.invoke_wide_int([1])  # pyright: ignore[reportArgumentType]
win32.create_callback  # pyright: ignore[reportAttributeAccessIssue, reportUnknownMemberType]
import dynwinrt.win32.unsafe as unsafe_callbacks
unsafe_callbacks.create_callback([], "struct", lambda: 0)  # pyright: ignore[reportArgumentType]
win32.DynWin32.bind_unsafe  # pyright: ignore[reportAttributeAccessIssue, reportUnknownMemberType]
win32.DynWin32.writable_data_pointer(b"ro")  # pyright: ignore[reportArgumentType]
def invalid_io(handle: win32.DynWin32Resource) -> None:
    win32.DynWin32.begin_connect_named_pipe(1)  # pyright: ignore[reportArgumentType]
    win32.DynWin32.begin_read_directory_changes(handle, b"ro", False, 1)  # pyright: ignore[reportArgumentType]
win32.DynWin32.bool32(1)  # pyright: ignore[reportArgumentType]
win32.DynWin32.to_com_object(1)  # pyright: ignore[reportArgumentType]
win32.DynWin32.com_object(None, "iid", True, "true")  # pyright: ignore[reportArgumentType]
win32.DynWin32.i32("bad")  # pyright: ignore[reportArgumentType]
win32.DynWin32NativeStruct("{}").set_counted_buffer_field("p", "n", bytearray(b"mut"))  # pyright: ignore[reportArgumentType]
""",
        encoding="utf-8",
    )
    return positive, mypy_negative, pyright_negative


def test_win32_stubs_mypy_strict(tmp_path: Path):
    positive, mypy_negative, _ = _write_typing_fixtures(tmp_path)
    result = subprocess.run(
        [
            sys.executable,
            "-m",
            "mypy",
            "--strict",
            "--warn-unused-ignores",
            "--no-incremental",
            "--cache-dir",
            str(tmp_path / "mypy_cache"),
            str(positive),
            str(mypy_negative),
        ],
        capture_output=True,
        text=True,
        timeout=60,
    )
    assert result.returncode == 0, f"mypy --strict failed:\n{result.stdout}\n{result.stderr}"


def test_win32_stubs_pyright_strict(tmp_path: Path):
    pyright_cmd = _resolve_pyright_command()
    if pyright_cmd is None:
        if os.environ.get("DYNWINRT_REQUIRE_PYRIGHT") == "1":
            pytest.fail(
                "DYNWINRT_REQUIRE_PYRIGHT=1 is set, but pyright is not installed"
            )
        pytest.skip("pyright is not installed")

    positive, _, pyright_negative = _write_typing_fixtures(tmp_path)
    cfg = tmp_path / "pyrightconfig.json"
    cfg.write_text(
        json.dumps(
            {
                "typeCheckingMode": "strict",
                "reportUnnecessaryTypeIgnoreComment": "error",
            }
        ),
        encoding="utf-8",
    )
    result = subprocess.run(
        [
            *pyright_cmd,
            "-p",
            str(cfg),
            "--pythonpath",
            sys.executable,
            str(positive),
            str(pyright_negative),
        ],
        capture_output=True,
        text=True,
        timeout=60,
    )
    assert result.returncode == 0, f"pyright strict failed:\n{result.stdout}\n{result.stderr}"


# ======================================================================
# 10. W9-9 POD sub-views, ANSI fields, layout assertions, & builder primitives
# ======================================================================


def test_nested_struct_live_subview_locking_and_native_dispatch():
    nested_arch = {
        "size": 24,
        "alignment": 4,
        "fields": [
            {
                "name": "bounds",
                "offset": 0,
                "count": 1,
                "type": {
                    "kind": "struct",
                    "name": "Windows.Win32.Foundation.RECT",
                    "layout": json.loads(RECT_DESCRIPTOR)["x64"],
                },
            },
            {
                "name": "origin",
                "offset": 16,
                "count": 1,
                "type": {
                    "kind": "struct",
                    "name": "Windows.Win32.Foundation.POINT",
                    "layout": json.loads(POINT_DESCRIPTOR)["x64"],
                },
            },
        ],
    }
    outer_desc = json.dumps(
        {
            "name": "Test.BoxWithOrigin",
            "kind": "struct",
            "outputFields": [],
            "x86": nested_arch,
            "x64": nested_arch,
            "arm64": nested_arch,
        }
    )

    outer = DynWin32NativeStruct(outer_desc)
    bounds = outer.get_nested_view("bounds")
    origin = outer.get_nested_view("origin")
    win32_abi.assert_native_struct_layout(bounds, RECT_DESCRIPTOR)
    win32_abi.assert_native_struct_layout(origin, POINT_DESCRIPTOR)
    with pytest.raises(TypeError, match="layout mismatch"):
        win32_abi.assert_native_struct_layout(bounds, POINT_DESCRIPTOR)
    with pytest.raises(TypeError, match="Expected a DynWin32NativeStruct"):
        win32_abi.assert_native_struct_layout("not-a-struct", RECT_DESCRIPTOR)

    # Live sub-view mutations are reflected immediately in parent and sibling views.
    bounds.set_field("left", 10)
    bounds.set_field("top", 20)
    bounds.set_field("right", 100)
    bounds.set_field("bottom", 200)
    origin.set_field("x", 50)
    origin.set_field("y", 60)
    assert outer.get_field("bounds").get_field("right") == 100
    assert outer.get_field("origin").get_field("y") == 60

    # Self-copy must not deadlock.
    outer.set_field("bounds", bounds)
    assert outer.get_nested_view("bounds").get_field("bottom") == 200

    # Shared AggregateAccessState locking across parent and nested sub-views.
    with memoryview(bounds) as mv:
        assert outer.active_buffer_exports == 1
        assert bounds.active_buffer_exports == 1
        assert len(mv) == 16
        with pytest.raises(BufferError):
            outer.set_field("origin", origin.clone())
        with pytest.raises(BufferError):
            origin.set_field("x", 1)
    assert outer.active_buffer_exports == 0

    # Live sub-views pass exact offset pointers and by-value copies to real Win32 APIs.
    pt_in_rect = win32_abi.bind(
        {
            "dll": "user32.dll",
            "entry_point": "PtInRect",
            "parameters": [
                {"type": "pointer", "direction": "in", "nullable": False},
                {
                    "type": "pointer",
                    "direction": "in",
                    "nullable": False,
                    "aggregate_descriptor": POINT_DESCRIPTOR,
                },
            ],
            "return_type": "bool32",
            "success_rule": "always",
        }
    )
    # Note: passing two sub-views of the SAME backing storage in one call fails closed.
    with pytest.raises(ValueError, match="same native aggregate"):
        pt_in_rect.invoke_bool32(
            [
                win32_abi.native_struct(bounds, RECT_DESCRIPTOR),
                win32_abi.native_struct_value(origin, POINT_DESCRIPTOR),
            ]
        )
    # Cloning origin detaches its storage so PtInRect executes cleanly against bounds sub-view.
    detached_origin = origin.clone()
    assert (
        pt_in_rect.invoke_bool32(
            [
                win32_abi.native_struct(bounds, RECT_DESCRIPTOR),
                win32_abi.native_struct_value(detached_origin, POINT_DESCRIPTOR),
            ]
        )
        is True
    )
    detached_origin.set_field("x", 5)
    assert (
        pt_in_rect.invoke_bool32(
            [
                win32_abi.native_struct(bounds, RECT_DESCRIPTOR),
                win32_abi.native_struct_value(detached_origin, POINT_DESCRIPTOR),
            ]
        )
        is False
    )


def test_ansi_field_read_write_and_validation():
    ansi_arch = {
        "size": 12,
        "alignment": 4,
        "fields": [
            {"name": "tag", "offset": 0, "count": 1, "type": {"kind": "u32"}},
            {"name": "label", "offset": 4, "count": 8, "type": {"kind": "u8"}},
        ],
    }
    ansi_desc = json.dumps(
        {
            "name": "Test.AnsiLabel",
            "kind": "struct",
            "outputFields": [],
            "x86": ansi_arch,
            "x64": ansi_arch,
            "arm64": ansi_arch,
        }
    )
    s = DynWin32NativeStruct(ansi_desc)
    assert s.read_ansi_field("label") == ""
    s.write_ansi_field("label", "hello")
    assert s.read_ansi_field("label") == "hello"
    assert s.read_ansi_field(1) == "hello"
    # Overwriting with shorter text zero-pads remaining bytes cleanly.
    s.write_ansi_field(1, "hi")
    assert s.read_ansi_field("label") == "hi"
    assert s.get_field("label") == (ord("h"), ord("i"), 0, 0, 0, 0, 0, 0)

    with pytest.raises(ValueError, match="embedded NUL"):
        s.write_ansi_field("label", "a\0b")
    with pytest.raises(ValueError, match="ASCII"):
        s.write_ansi_field("label", "café")
    with pytest.raises(ValueError, match="exceed capacity"):
        s.write_ansi_field("label", "12345678")
    with pytest.raises(TypeError, match="u8/i8"):
        s.read_ansi_field("tag")
    with pytest.raises(TypeError, match="u8/i8"):
        s.write_ansi_field("tag", "x")


def test_builder_primitives_handle_counted_buffer_and_dpapi_bytes():
    # 1. set_handle_field with borrowed resource, bool rejection, cleanup check, and nullability.
    ptr_size = ctypes.sizeof(ctypes.c_void_p)
    handle_arch = {
        "size": ptr_size,
        "alignment": ptr_size,
        "fields": [
            {
                "name": "hStdOut",
                "offset": 0,
                "count": 1,
                "type": {"kind": "handle", "cleanup": "none"},
            }
        ],
    }
    handle_desc = json.dumps(
        {
            "name": "Test.HandleHolder",
            "kind": "struct",
            "outputFields": [],
            "x86": handle_arch,
            "x64": handle_arch,
            "arm64": handle_arch,
        }
    )
    holder = DynWin32NativeStruct(handle_desc)
    with pytest.raises(TypeError, match="not bool"):
        holder.set_handle_field("hStdOut", True)
    with pytest.raises(ValueError, match="nullable"):
        holder.set_handle_field("hStdOut", None, None, False)
    holder.set_handle_field("hStdOut", None, None, True)
    holder.set_handle_field("hStdOut", 0x1234)
    assert holder.get_field("hStdOut") == 0x1234

    create_event = win32_abi.bind(
        {
            "dll": "kernel32.dll",
            "entry_point": "CreateEventW",
            "parameters": [
                {"type": "pointer", "direction": "in", "nullable": True},
                {"type": "bool32", "direction": "in"},
                {"type": "bool32", "direction": "in"},
                {"type": "pointer", "direction": "in", "nullable": True},
            ],
            "return_type": "handle",
            "return_cleanup": "closeHandle",
            "success_rule": "nonnull",
        }
    )
    ev_val = create_event.invoke(
        [
            DynWin32.null_pointer(),
            DynWin32.bool32(True),
            DynWin32.bool32(False),
            DynWin32.null_pointer(),
        ]
    ).return_value
    assert ev_val is not None
    ev = DynWin32.to_resource(ev_val)
    assert ev is not None
    with ev:
        with pytest.raises(ValueError, match="cleanup does not match"):
            holder.set_handle_field("hStdOut", ev, "regCloseKey", True)
        holder.set_handle_field("hStdOut", ev, "closeHandle", True)
        assert holder.get_field("hStdOut") == ev.value
        holder.set_handle_field("hStdOut", None, "closeHandle", True)
    with pytest.raises(ValueError, match="closed"):
        holder.set_handle_field("hStdOut", ev, "closeHandle", True)

    # 2. set_counted_buffer_field + take_result_bytes live DPAPI round-trip.
    blob_x86 = {
        "size": 8,
        "alignment": 4,
        "fields": [
            {"name": "cbData", "offset": 0, "count": 1, "type": {"kind": "u32"}},
            {
                "name": "pbData",
                "offset": 4,
                "count": 1,
                "type": {"kind": "pointer", "cleanup": "localFree"},
            },
        ],
    }
    blob_x64 = {
        "size": 16,
        "alignment": 8,
        "fields": [
            {"name": "cbData", "offset": 0, "count": 1, "type": {"kind": "u32"}},
            {
                "name": "pbData",
                "offset": 8,
                "count": 1,
                "type": {"kind": "pointer", "cleanup": "localFree"},
            },
        ],
    }
    blob_desc = json.dumps(
        {
            "name": "Windows.Win32.Security.Cryptography.CRYPT_INTEGER_BLOB",
            "kind": "struct",
            "outputFields": ["cbData", "pbData"],
            "x86": blob_x86,
            "x64": blob_x64,
            "arm64": blob_x64,
        }
    )
    blob_in = DynWin32NativeStruct(blob_desc)
    with pytest.raises(TypeError, match="dynwinrt.win32.unsafe"):
        blob_in.set_counted_buffer_field("pbData", "cbData", 0x1000)
    with pytest.raises(TypeError, match="dynwinrt.win32.unsafe"):
        blob_in.set_counted_buffer_field("pbData", "cbData", True)
    with pytest.raises(ValueError, match="nullable"):
        blob_in.set_counted_buffer_field("pbData", "cbData", None, False)

    # Free-threaded safety: set_counted_buffer_field accepts ONLY immutable exact bytes
    # (or read-only memoryview backed by exact bytes) and rejects mutable bytearray,
    # writable/bytearray-backed memoryviews, bytes subclasses, and custom __buffer__ objects.
    class BytesSubclass(bytes):
        pass

    class CustomExporter:
        def __buffer__(self, flags: int) -> memoryview:
            return memoryview(b"custom")

    mutable_ba = bytearray(b"mutable-payload")
    for bad_buf in (
        mutable_ba,
        memoryview(mutable_ba),
        memoryview(mutable_ba).toreadonly(),
        BytesSubclass(b"sub"),
        CustomExporter(),
        array.array("B", [1, 2, 3]),
    ):
        with pytest.raises(TypeError, match="exact bytes"):
            blob_in.set_counted_buffer_field("pbData", "cbData", bad_buf, False)

    # Read-only memoryviews backed by exact bytes (including sliced and nested) succeed.
    blob_in.set_counted_buffer_field("pbData", "cbData", memoryview(b"xx1234yy")[2:6], False)
    blob_in.set_counted_buffer_field(
        "pbData", "cbData", memoryview(memoryview(b"nested-ok")), False
    )
    blob_in.set_counted_buffer_field("pbData", "cbData", None, True)
    payload = b"python-runtime-counted-buffer-secret"
    blob_in.set_counted_buffer_field("pbData", "cbData", payload, False)

    protect = win32_abi.bind(
        {
            "dll": "crypt32.dll",
            "entry_point": "CryptProtectData",
            "parameters": [
                {"type": "pointer", "direction": "in", "nullable": False},
                {"type": "pointer", "direction": "in", "nullable": True},
                {"type": "pointer", "direction": "in", "nullable": True},
                {"type": "pointer", "direction": "in", "nullable": True},
                {"type": "pointer", "direction": "in", "nullable": True},
                {"type": "u32", "direction": "in"},
                {
                    "type": "pointer",
                    "direction": "in",
                    "nullable": False,
                    "pointee_descriptor": blob_desc,
                },
            ],
            "return_type": "bool32",
            "success_rule": "nonzero",
            "capture_last_error": True,
        }
    )
    unprotect = win32_abi.bind(
        {
            "dll": "crypt32.dll",
            "entry_point": "CryptUnprotectData",
            "parameters": [
                {"type": "pointer", "direction": "in", "nullable": False},
                {"type": "pointer", "direction": "in", "nullable": True},
                {"type": "pointer", "direction": "in", "nullable": True},
                {"type": "pointer", "direction": "in", "nullable": True},
                {"type": "pointer", "direction": "in", "nullable": True},
                {"type": "u32", "direction": "in"},
                {
                    "type": "pointer",
                    "direction": "in",
                    "nullable": False,
                    "pointee_descriptor": blob_desc,
                },
            ],
            "return_type": "bool32",
            "success_rule": "nonzero",
            "capture_last_error": True,
        }
    )

    def _decrypt(cipher: bytes) -> bytes:
        c_in = DynWin32NativeStruct(blob_desc)
        c_in.set_counted_buffer_field("pbData", "cbData", cipher, False)
        with DynWin32NativeStruct(blob_desc) as p_out:
            unprotect.invoke(
                [
                    win32_abi.native_struct(c_in, blob_desc),
                    DynWin32.null_pointer(),
                    DynWin32.null_pointer(),
                    DynWin32.null_pointer(),
                    DynWin32.null_pointer(),
                    DynWin32.u32(0x1),
                    win32_abi.native_struct(p_out, blob_desc),
                ]
            )
            plain = p_out.take_result_bytes("pbData", "cbData", "localFree")
            assert plain is not None
            return plain

    with DynWin32NativeStruct(blob_desc) as blob_out:
        protect.invoke(
            [
                win32_abi.native_struct(blob_in, blob_desc),
                DynWin32.wide_string("test", True),
                DynWin32.null_pointer(),
                DynWin32.null_pointer(),
                DynWin32.null_pointer(),
                DynWin32.u32(0x1),
                win32_abi.native_struct(blob_out, blob_desc),
            ]
        )
        # Cannot overwrite un-taken owned output buffer until taken or prepared.
        with pytest.raises(RuntimeError, match="not been taken"):
            blob_out.set_counted_buffer_field("pbData", "cbData", b"clobber")
        out_len = blob_out.get_result_u32("cbData")
        assert out_len > len(payload)
        encrypted = blob_out.take_result_bytes("pbData", "cbData", "localFree")
        assert encrypted is not None and len(encrypted) == out_len
        # Second take returns None (already zeroed & freed).
        assert blob_out.take_result_bytes("pbData", "cbData", "localFree") is None
        assert _decrypt(encrypted) == payload

    # Regression check: read-only input `blob_in` MUST retain its buffer owner
    # across the first CryptProtectData call so reusing `blob_in` never UAFs.
    gc.collect()
    _heap_churn = [bytes(64) for _ in range(256)]
    with DynWin32NativeStruct(blob_desc) as blob_out_2:
        protect.invoke(
            [
                win32_abi.native_struct(blob_in, blob_desc),
                DynWin32.wide_string("test-reuse", True),
                DynWin32.null_pointer(),
                DynWin32.null_pointer(),
                DynWin32.null_pointer(),
                DynWin32.u32(0x1),
                win32_abi.native_struct(blob_out_2, blob_desc),
            ]
        )
        encrypted_2 = blob_out_2.take_result_bytes("pbData", "cbData", "localFree")
        assert encrypted_2 is not None
        assert _decrypt(encrypted_2) == payload
    del _heap_churn


def test_pointer_address_accepts_native_struct_and_rejects_by_value_aggregate():
    nested_arch = {
        "size": 24,
        "alignment": 4,
        "fields": [
            {
                "name": "bounds",
                "offset": 0,
                "count": 1,
                "type": {
                    "kind": "struct",
                    "name": "Windows.Win32.Foundation.RECT",
                    "layout": json.loads(RECT_DESCRIPTOR)["x64"],
                },
            },
            {
                "name": "origin",
                "offset": 16,
                "count": 1,
                "type": {
                    "kind": "struct",
                    "name": "Windows.Win32.Foundation.POINT",
                    "layout": json.loads(POINT_DESCRIPTOR)["x64"],
                },
            },
        ],
    }
    outer_desc = json.dumps(
        {
            "name": "Test.PointerAddrOuter",
            "kind": "struct",
            "outputFields": [],
            "x86": nested_arch,
            "x64": nested_arch,
            "arm64": nested_arch,
        }
    )

    outer = DynWin32NativeStruct(outer_desc)
    origin = outer.get_nested_view("origin")

    root_ptr = win32_abi.native_struct(outer, outer_desc)
    sub_ptr = win32_abi.native_struct(origin, POINT_DESCRIPTOR)
    root_addr = DynWin32Unsafe.pointer_address(root_ptr)
    sub_addr = DynWin32Unsafe.pointer_address(sub_ptr)
    assert root_addr != 0
    assert sub_addr == root_addr + 16

    root_val = win32_abi.native_struct_value(outer, outer_desc)
    sub_val = win32_abi.native_struct_value(origin, POINT_DESCRIPTOR)
    with pytest.raises(TypeError, match="value is not a data pointer"):
        DynWin32Unsafe.pointer_address(root_val)
    with pytest.raises(TypeError, match="value is not a data pointer"):
        DynWin32Unsafe.pointer_address(sub_val)
