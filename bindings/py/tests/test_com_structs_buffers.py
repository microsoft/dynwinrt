# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Comprehensive live Windows COM tests for W7-2 (Phase 1.2):
native POD structs, contiguous struct arrays with PEP 3118 memoryview locks,
C-POD unions, owned Win32 handles, managed allocations, BSTR/HSTRING/CoTaskMem,
counted/enumerator buffers, and rich IErrorInfo propagation."""

from __future__ import annotations

import array
import ctypes
import json
import os
import struct
import subprocess
import sys
import threading
import uuid
from pathlib import Path
from typing import Any

import pytest

import dynwinrt
import dynwinrt.com as com
import dynwinrt.com.abi as com_abi
import dynwinrt.com.unsafe as com_unsafe
from dynwinrt import WinGUID
from dynwinrt.com import (
    COINIT_APARTMENTTHREADED,
    COINIT_MULTITHREADED,
    ComApartment,
    DynComAllocation,
    DynComNativeStruct,
    DynComNativeStructArray,
    DynComNativeUnion,
    DynComOwnedHandle,
    from_capsule,
    get_error_info,
)
from dynwinrt.com.abi import (
    DynComInterface,
    DynComMethodSig,
    DynComType,
    DynComValue,
    co_create_instance,
    co_get_malloc,
    create_error_info,
    malloc_alloc,
    malloc_get_size,
    malloc_realloc,
    set_error_info,
)
from dynwinrt.com.unsafe import adopt_owned_handle

# Stock-Windows Classic COM CLSIDs & IIDs
CLSID_SHELL_LINK = "00021401-0000-0000-C000-000000000046"
IID_ISHELL_LINK_W = "000214F9-0000-0000-C000-000000000046"
IID_ISTREAM = "0000000C-0000-0000-C000-000000000046"
IID_IBIND_CTX = "0000000E-0000-0000-C000-000000000046"
IID_IENUM_STRING = "00000101-0000-0000-C000-000000000046"
IID_ISHELL_ITEM = "43826D1E-E718-42EE-BC55-A1E261C37BFE"
IID_ICREATE_ERROR_INFO = "22F03340-547D-101B-8E65-08002B2BD119"
IID_IERROR_INFO = "1CF2B120-547D-101B-8E65-08002B2BD119"

STG_E_SEEKERROR = -2147287015  # 0x80030019
S_OK = 0
S_FALSE = 1

# Native POD layout descriptors (architecture-explicit for x86, x64, arm64)
_POINT_LAYOUT = {
    "size": 8,
    "alignment": 4,
    "fields": [
        {"name": "x", "offset": 0, "count": 1, "type": {"kind": "i32"}},
        {"name": "y", "offset": 4, "count": 1, "type": {"kind": "i32"}},
    ],
}
POINT_DESCRIPTOR = json.dumps(
    {
        "name": "Windows.Win32.Foundation.POINT",
        "x86": _POINT_LAYOUT,
        "x64": _POINT_LAYOUT,
        "arm64": _POINT_LAYOUT,
    }
)

_RECT_LAYOUT = {
    "size": 16,
    "alignment": 4,
    "fields": [
        {"name": "left", "offset": 0, "count": 1, "type": {"kind": "i32"}},
        {"name": "top", "offset": 4, "count": 1, "type": {"kind": "i32"}},
        {"name": "right", "offset": 8, "count": 1, "type": {"kind": "i32"}},
        {"name": "bottom", "offset": 12, "count": 1, "type": {"kind": "i32"}},
    ],
}
RECT_DESCRIPTOR = json.dumps(
    {
        "name": "Windows.Win32.Foundation.RECT",
        "x86": _RECT_LAYOUT,
        "x64": _RECT_LAYOUT,
        "arm64": _RECT_LAYOUT,
    }
)

_SIZED_POD_LAYOUT = {
    "size": 16,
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
    ],
}
SIZED_POD_DESCRIPTOR = json.dumps(
    {
        "name": "Test.SizedPod",
        "initializers": [{"kind": "sizeOfLayout", "field": "cbSize"}],
        "x86": _SIZED_POD_LAYOUT,
        "x64": _SIZED_POD_LAYOUT,
        "arm64": _SIZED_POD_LAYOUT,
    }
)

# Exact Windows WIN32_FIND_DATAW layout (identical 592 bytes on x86/x64/arm64)
_FILETIME_LAYOUT = {
    "size": 8,
    "alignment": 4,
    "fields": [
        {"name": "dwLowDateTime", "offset": 0, "count": 1, "type": {"kind": "u32"}},
        {"name": "dwHighDateTime", "offset": 4, "count": 1, "type": {"kind": "u32"}},
    ],
}
_WIN32_FIND_DATAW_LAYOUT = {
    "size": 592,
    "alignment": 4,
    "fields": [
        {"name": "dwFileAttributes", "offset": 0, "count": 1, "type": {"kind": "u32"}},
        {
            "name": "ftCreationTime",
            "offset": 4,
            "count": 1,
            "type": {"kind": "struct", "name": "FILETIME", "layout": _FILETIME_LAYOUT},
        },
        {
            "name": "ftLastAccessTime",
            "offset": 12,
            "count": 1,
            "type": {"kind": "struct", "name": "FILETIME", "layout": _FILETIME_LAYOUT},
        },
        {
            "name": "ftLastWriteTime",
            "offset": 20,
            "count": 1,
            "type": {"kind": "struct", "name": "FILETIME", "layout": _FILETIME_LAYOUT},
        },
        {"name": "nFileSizeHigh", "offset": 28, "count": 1, "type": {"kind": "u32"}},
        {"name": "nFileSizeLow", "offset": 32, "count": 1, "type": {"kind": "u32"}},
        {"name": "dwReserved0", "offset": 36, "count": 1, "type": {"kind": "u32"}},
        {"name": "dwReserved1", "offset": 40, "count": 1, "type": {"kind": "u32"}},
        {"name": "cFileName", "offset": 44, "count": 260, "type": {"kind": "u16"}},
        {"name": "cAlternateFileName", "offset": 564, "count": 14, "type": {"kind": "u16"}},
    ],
}
WIN32_FIND_DATAW_DESCRIPTOR = json.dumps(
    {
        "name": "Windows.Win32.Storage.FileSystem.WIN32_FIND_DATAW",
        "x86": _WIN32_FIND_DATAW_LAYOUT,
        "x64": _WIN32_FIND_DATAW_LAYOUT,
        "arm64": _WIN32_FIND_DATAW_LAYOUT,
    }
)

_SCALAR_UNION_LAYOUT = {
    "size": 8,
    "alignment": 8,
    "complete": True,
    "fields": [
        {"name": "as_u64", "count": 1, "type": {"kind": "u64"}},
        {"name": "as_i32", "count": 1, "type": {"kind": "i32"}},
        {"name": "as_f64", "count": 1, "type": {"kind": "f64"}},
        {"name": "as_bytes", "count": 8, "type": {"kind": "u8"}},
    ],
}
SCALAR_UNION_DESCRIPTOR = {
    "name": "Test.ScalarUnion",
    "x86": _SCALAR_UNION_LAYOUT,
    "x64": _SCALAR_UNION_LAYOUT,
    "arm64": _SCALAR_UNION_LAYOUT,
}


def _run_in_thread(fn: Any) -> Any:
    result: list[Any] = []
    error: list[BaseException] = []

    def target() -> None:
        try:
            result.append(fn())
        except BaseException as exc:  # noqa: BLE001
            error.append(exc)

    thread = threading.Thread(target=target)
    thread.start()
    thread.join(timeout=30)
    assert not thread.is_alive(), "worker thread timed out"
    if error:
        raise error[0]
    return result[0]


def _make_capsule(raw_ptr: int, name: bytes) -> Any:
    new_cap = ctypes.pythonapi.PyCapsule_New
    new_cap.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_void_p]
    new_cap.restype = ctypes.py_object
    return new_cap(raw_ptr, name, None)


# ======================================================================
# 1. Surface Partitioning & Anti-Forgery
# ======================================================================


def test_phase12_exports_stay_isolated_from_winrt_root():
    phase12_safe = {
        "DynComNativeStruct",
        "DynComNativeStructArray",
        "DynComNativeUnion",
        "DynComOwnedHandle",
        "DynComAllocation",
    }
    phase12_abi_only = {
        "malloc_alloc",
        "malloc_get_size",
        "malloc_realloc",
    }
    phase12_unsafe_only = {
        "adopt_owned_handle",
    }

    assert phase12_safe.issubset(set(com.__all__))
    assert phase12_safe.isdisjoint(set(com_abi.__all__))
    assert phase12_safe.isdisjoint(set(com_unsafe.__all__))
    assert phase12_abi_only.isdisjoint(set(com.__all__))
    assert phase12_abi_only.issubset(set(com_abi.__all__))
    assert phase12_abi_only.isdisjoint(set(com_unsafe.__all__))
    assert phase12_unsafe_only.isdisjoint(set(com.__all__))
    assert phase12_unsafe_only.isdisjoint(set(com_abi.__all__))
    assert phase12_unsafe_only.issubset(set(com_unsafe.__all__))

    # Zero leakage into WinRT root.
    root_all = set(dynwinrt.__all__) | set(dynwinrt.dynwinrt.__all__)
    assert root_all.isdisjoint(phase12_safe | phase12_abi_only | phase12_unsafe_only)

    # Safe handle & allocation classes cannot be forged via __new__.
    with pytest.raises(TypeError):
        DynComOwnedHandle()  # type: ignore[call-arg]
    with pytest.raises(TypeError):
        DynComAllocation()  # type: ignore[call-arg]


# ======================================================================
# 2. DynComNativeStruct + Live IShellLinkW::GetPath (WIN32_FIND_DATAW)
# ======================================================================


def test_native_struct_fields_initializers_clone_and_lifecycle():
    with DynComNativeStruct(SIZED_POD_DESCRIPTOR) as pod:
        assert pod.name == "Test.SizedPod"
        assert pod.byte_size == 16
        assert pod.alignment == 4
        assert pod.field_count == 3
        assert pod.field_names == ("cbSize", "flags", "origin")
        assert not pod.is_released

        # sizeOfLayout initializer auto-populates cbSize == 16
        assert pod["cbSize"] == 16
        assert pod.get_field(0) == 16
        assert pod.get_field(-3) == 16

        pod["flags"] = 0xCAFEBABE
        pt = DynComNativeStruct(POINT_DESCRIPTOR)
        pt["x"] = -42
        pt["y"] = 1337
        pod["origin"] = pt

        read_pt = pod["origin"]
        assert isinstance(read_pt, DynComNativeStruct)
        assert read_pt["x"] == -42 and read_pt["y"] == 1337

        raw = pod.to_bytes()
        assert raw == struct.pack("<IIii", 16, 0xCAFEBABE, -42, 1337)

        cloned = pod.clone()
        cloned["flags"] = 1
        assert pod["flags"] == 0xCAFEBABE
        assert cloned["flags"] == 1

        # Strict typing rejects bool for integer fields and wrong sizeOfLayout bytes
        with pytest.raises(TypeError):
            pod["flags"] = True
        with pytest.raises(OverflowError):
            pod["flags"] = 1 << 40
        with pytest.raises(OSError):
            DynComNativeStruct.from_bytes(SIZED_POD_DESCRIPTOR, struct.pack("<IIii", 99, 0, 0, 0))

    assert pod.is_released
    with pytest.raises(RuntimeError):
        pod.to_bytes()

    # Shared core 1 MiB descriptor DoS cap rejects oversized JSON before parsing
    with pytest.raises(ValueError, match="limit"):
        DynComNativeStruct(" " * (1024 * 1024 + 1))


def test_ishell_link_get_path_populates_win32_find_dataw(tmp_path: Path):
    target_file = tmp_path / "dynwinrt_w7_2_target.txt"
    payload = b"hello from W7-2 WIN32_FIND_DATAW POD struct test!"
    target_file.write_bytes(payload)

    def worker() -> None:
        # IShellLinkW vtable:
        #   slot 3: GetPath(pszFile, cch, pfd: WIN32_FIND_DATAW*, fFlags)
        #   slot 20: SetPath(pszFile)
        ishell_ptr_sig = (
            DynComMethodSig()
            .add_in(DynComType.data_pointer())
            .add_in(DynComType.i32())
            .add_in(DynComType.data_pointer())
            .add_in(DynComType.u32())
        )
        ishell_out_sig = (
            DynComMethodSig()
            .add_in(DynComType.data_pointer())
            .add_in(DynComType.i32())
            .add_out(DynComType.native_struct(WIN32_FIND_DATAW_DESCRIPTOR))
            .add_in(DynComType.u32())
        )
        ishell_ptr = (
            DynComInterface.register_iunknown("IShellLinkW_Ptr", IID_ISHELL_LINK_W)
            .add_method_at(3, "GetPath", ishell_ptr_sig)
            .add_method_at(20, "SetPath", DynComMethodSig().add_in(DynComType.pwstr()))
        )
        ishell_out = (
            DynComInterface.register_iunknown("IShellLinkW_Out", IID_ISHELL_LINK_W)
            .add_method_at(3, "GetPath", ishell_out_sig)
        )

        with ComApartment(COINIT_APARTMENTTHREADED):
            with co_create_instance(CLSID_SHELL_LINK, IID_ISHELL_LINK_W) as link:
                ishell_ptr.method(20).invoke(link, [DynComValue.from_pwstr(str(target_file))])

                # Path 1: Pass DynComNativeStruct directly by exclusive mutable pointer
                with (
                    DynComNativeStruct(WIN32_FIND_DATAW_DESCRIPTOR) as find_data,
                    DynComValue.alloc_buffer(520) as path_buf,
                ):
                    ishell_ptr.method(3).invoke(
                        link,
                        [
                            path_buf,
                            DynComValue.from_i32(260),
                            DynComValue.from_native_struct_pointer(find_data),
                            DynComValue.from_u32(0),
                        ],
                    )
                    assert Path(path_buf.read_utf16()).resolve() == target_file.resolve()
                    assert find_data["nFileSizeLow"] == len(payload)
                    assert find_data["nFileSizeHigh"] == 0
                    assert find_data["dwFileAttributes"] != 0
                    assert find_data.read_utf16_field("cFileName").lower() == target_file.name.lower()

                    # Same-call aliasing of the same struct pointer MUST fail closed!
                    with pytest.raises(RuntimeError, match="exclusively borrow|alias"):
                        ishell_ptr.method(3).invoke(
                            link,
                            [
                                DynComValue.from_native_struct_pointer(find_data),
                                DynComValue.from_i32(260),
                                DynComValue.from_native_struct_pointer(find_data),
                                DynComValue.from_u32(0),
                            ],
                        )

                # Path 2: Typed Out WIN32_FIND_DATAW returning DynComValue -> to_native_struct()
                with DynComValue.alloc_buffer(520) as path_buf2:
                    res = ishell_out.method(3).invoke(
                        link,
                        [
                            path_buf2,
                            DynComValue.from_i32(260),
                            DynComValue.from_u32(0),
                        ],
                    )
                    assert res is not None
                    with res.to_native_struct() as out_fd:
                        assert out_fd["nFileSizeLow"] == len(payload)
                        assert out_fd.read_utf16_field("cFileName").lower() == target_file.name.lower()

    _run_in_thread(worker)


# ======================================================================
# 3. DynComNativeStructArray + PEP 3118 memoryview Lock
# ======================================================================


def test_native_struct_array_pep3118_lock_and_exclusive_invocation():
    p0 = DynComNativeStruct(POINT_DESCRIPTOR)
    p0["x"], p0["y"] = 10, 20
    p1 = DynComNativeStruct(POINT_DESCRIPTOR)
    p1["x"], p1["y"] = -30, 40

    with DynComNativeStructArray.from_structs(POINT_DESCRIPTOR, [p0, p1]) as arr:
        assert len(arr) == 2
        assert arr.element_size == 8
        assert arr.byte_size == 16
        assert arr.alignment == 4
        assert arr[0]["x"] == 10 and arr[0]["y"] == 20
        assert arr[-1]["x"] == -30 and arr[-1]["y"] == 40
        assert arr.to_bytes() == struct.pack("<iiii", 10, 20, -30, 40)

        # Open PEP 3118 memoryview -> read-only, structured format, locks release/mutate/exclusive call
        mv = memoryview(arr)
        try:
            assert mv.readonly
            assert mv.itemsize == 8
            assert mv.shape == (2,)
            assert mv.nbytes == 16
            assert arr.active_buffer_exports == 1
            assert mv.cast("B").tobytes() == arr.to_bytes()
            assert mv.format == "T{<i:x:<i:y:}"

            # Writable view request must fail closed
            with pytest.raises((TypeError, BufferError)):
                ctypes.c_char.from_buffer(arr)

            # release() and element mutation must fail closed with BufferError while mv is open
            with pytest.raises(BufferError):
                arr.release()
            with pytest.raises(BufferError):
                arr[0] = p1

            # Exclusive native COM invocation using array pointer must ALSO fail closed while mv is open!
            def invoke_blocked() -> None:
                ishell = DynComInterface.register_iunknown("IShellLinkW_Lock", IID_ISHELL_LINK_W)
                ishell.add_method_at(
                    6,
                    "GetDescription",
                    DynComMethodSig().add_in(DynComType.data_pointer()).add_in(DynComType.i32()),
                )
                with ComApartment(COINIT_APARTMENTTHREADED):
                    with co_create_instance(CLSID_SHELL_LINK, IID_ISHELL_LINK_W) as link:
                        with pytest.raises(BufferError):
                            ishell.method(6).invoke(
                                link,
                                [
                                    DynComValue.from_native_struct_array_pointer(arr),
                                    DynComValue.from_i32(4),
                                ],
                            )

            _run_in_thread(invoke_blocked)
        finally:
            mv.release()

        assert arr.active_buffer_exports == 0
        arr[0] = p1
        assert arr[0]["x"] == -30 and arr[0]["y"] == 40

    assert arr.is_released
    with pytest.raises(RuntimeError):
        len(arr)


# ======================================================================
# 4. DynComNativeUnion
# ======================================================================


def test_native_union_field_switching_validation_and_policy():
    with DynComNativeUnion(SCALAR_UNION_DESCRIPTOR, "as_u64") as u:
        assert u.name == "Test.ScalarUnion"
        assert u.active_field == "as_u64"
        assert u.byte_size == 8
        assert u.alignment == 8
        assert u.field_names == ("as_u64", "as_i32", "as_f64", "as_bytes")

        u.set_field("as_u64", 0x0102030405060708)
        assert u.get_field() == 0x0102030405060708
        assert u.get_field("as_bytes") == [8, 7, 6, 5, 4, 3, 2, 1]

        # Switching to narrower field zeroes stale tail bytes!
        u.set_field("as_i32", -7)
        assert u.active_field == "as_i32"
        assert u.get_field() == -7
        assert u.to_bytes()[4:] == b"\x00\x00\x00\x00"

        u.set_field("as_f64", 3.5)
        assert u.get_field() == pytest.approx(3.5)

        cloned = u.clone()
        assert cloned.active_field == "as_f64"
        assert cloned.to_bytes() == u.to_bytes()

    assert u.is_released

    # Incomplete union (missing complete=True) must be rejected for raw_native_union by-value.
    incomplete_desc = {
        "name": "Test.IncompleteUnion",
        "x86": {**_SCALAR_UNION_LAYOUT, "complete": False},
        "x64": {**_SCALAR_UNION_LAYOUT, "complete": False},
        "arm64": {**_SCALAR_UNION_LAYOUT, "complete": False},
    }
    with pytest.raises(OSError):
        DynComType.raw_native_union(incomplete_desc)

    # Complete union works for native_union_pointer and on non-ARM64 for raw_native_union.
    assert DynComType.native_union_pointer(SCALAR_UNION_DESCRIPTOR) is not None


# ======================================================================
# 5. DynComOwnedHandle (Resource-Specific Win32 Handles + Retryable Release)
# ======================================================================


def test_owned_handle_win32_resources_and_failure_retention():
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    gdi32 = ctypes.WinDLL("gdi32", use_last_error=True)
    user32 = ctypes.WinDLL("user32", use_last_error=True)
    advapi32 = ctypes.WinDLL("advapi32", use_last_error=True)

    # 1. HANDLE / CloseHandle
    kernel32.CreateEventW.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.c_int, ctypes.c_wchar_p]
    kernel32.CreateEventW.restype = ctypes.c_void_p
    ev = kernel32.CreateEventW(None, 0, 0, None)
    assert ev
    with adopt_owned_handle(ev, "CloseHandle") as h_event:
        assert h_event.value == ev
        assert h_event.cleanup_kind == "CloseHandle"
        assert not h_event.is_released
    assert h_event.is_released
    h_event.release()  # idempotent

    # 2. HBITMAP / DeleteObject
    gdi32.CreateBitmap.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_uint, ctypes.c_uint, ctypes.c_void_p]
    gdi32.CreateBitmap.restype = ctypes.c_void_p
    gdi32.GetObjectW.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.c_void_p]
    gdi32.GetObjectW.restype = ctypes.c_int
    bmp = gdi32.CreateBitmap(4, 4, 1, 1, None)
    bmp_info = ctypes.create_string_buffer(64)
    assert bmp and gdi32.GetObjectW(bmp, 32, bmp_info) > 0
    with adopt_owned_handle(bmp, "DeleteObject") as h_bmp:
        assert h_bmp.cleanup_kind == "DeleteObject"
    assert gdi32.GetObjectW(bmp, 32, bmp_info) == 0

    # 3. HDC / DeleteDC
    gdi32.CreateCompatibleDC.argtypes = [ctypes.c_void_p]
    gdi32.CreateCompatibleDC.restype = ctypes.c_void_p
    dc = gdi32.CreateCompatibleDC(None)
    assert dc
    with adopt_owned_handle(dc, "DeleteDC") as h_dc:
        assert h_dc.cleanup_kind == "DeleteDC"
    assert h_dc.is_released

    # 4. HKEY / RegCloseKey
    HKEY_CURRENT_USER = 0x80000001
    KEY_READ = 0x20019
    advapi32.RegOpenKeyExW.argtypes = [
        ctypes.c_void_p,
        ctypes.c_wchar_p,
        ctypes.c_uint32,
        ctypes.c_uint32,
        ctypes.POINTER(ctypes.c_void_p),
    ]
    advapi32.RegOpenKeyExW.restype = ctypes.c_long
    hkey_out = ctypes.c_void_p()
    assert advapi32.RegOpenKeyExW(HKEY_CURRENT_USER, "Software", 0, KEY_READ, ctypes.byref(hkey_out)) == 0
    with adopt_owned_handle(hkey_out.value, "RegCloseKey") as h_reg:
        assert h_reg.cleanup_kind == "RegCloseKey"
    assert h_reg.is_released

    # 5. HICON / DestroyIcon
    user32.CreateIcon.argtypes = [
        ctypes.c_void_p,
        ctypes.c_int,
        ctypes.c_int,
        ctypes.c_ubyte,
        ctypes.c_ubyte,
        ctypes.c_void_p,
        ctypes.c_void_p,
    ]
    user32.CreateIcon.restype = ctypes.c_void_p
    and_mask = (ctypes.c_ubyte * 32)(*([0xFF] * 32))
    xor_mask = (ctypes.c_ubyte * 32)(*([0x00] * 32))
    hicon = user32.CreateIcon(None, 16, 16, 1, 1, and_mask, xor_mask)
    assert hicon
    with adopt_owned_handle(hicon, "DestroyIcon") as h_icon:
        assert h_icon.cleanup_kind == "DestroyIcon"
    assert h_icon.is_released

    # 6. Thread-affine HMENU / DestroyMenu rejects cross-thread access & release
    user32.CreatePopupMenu.argtypes = []
    user32.CreatePopupMenu.restype = ctypes.c_void_p
    hmenu = user32.CreatePopupMenu()
    assert hmenu
    owned_menu = adopt_owned_handle(hmenu, "DestroyMenu")
    try:
        with pytest.raises(RuntimeError, match="thread"):
            _run_in_thread(lambda: owned_menu.release())
        assert not owned_menu.is_released
    finally:
        owned_menu.release()
    assert owned_menu.is_released

    # 6. Fallible retryable release: invalid GDI handle fails AND retains handle + provenance!
    bogus_gdi = adopt_owned_handle(0x0BADF00D, "DeleteObject")
    with pytest.raises(OSError):
        bogus_gdi.release()
    assert not bogus_gdi.is_released
    assert bogus_gdi.value == 0x0BADF00D
    assert bogus_gdi.cleanup_kind == "DeleteObject"
    with pytest.raises(OSError):
        bogus_gdi.release()

    # Unknown cleanup or null handle fail closed
    with pytest.raises(ValueError):
        adopt_owned_handle(0, "CloseHandle")
    with pytest.raises(ValueError):
        adopt_owned_handle(1234, "NotARealCleanup")


# ======================================================================
# 6. DynComAllocation (CoTaskMem / LocalAlloc / GlobalAlloc / IMalloc)
# ======================================================================


def test_allocations_checked_accessors_and_imalloc():
    for factory, expected_kind in (
        (DynComAllocation.alloc_co_task_mem, "CoTaskMem"),
        (DynComAllocation.alloc_local, "LocalAlloc"),
        (DynComAllocation.alloc_global, "GlobalAlloc"),
    ):
        with factory(32) as alloc:
            assert alloc.allocator_kind == expected_kind
            assert alloc.byte_size == 32
            assert not alloc.is_released
            assert alloc.read_bytes() == b"\x00" * 32

            alloc.write_bytes(b"ABCD", offset=4)
            assert alloc.read_bytes(4, offset=4) == b"ABCD"

            # Bounds overflow fails closed
            with pytest.raises(ValueError):
                alloc.read_bytes(10, offset=25)
            with pytest.raises(ValueError):
                alloc.write_bytes(b"0123456789", offset=25)
            with pytest.raises(TypeError):
                alloc.read_bytes(4, offset=True)  # type: ignore[arg-type]

            # UTF-16 bounded read inside known-size allocation
            alloc.write_bytes("Hello\0".encode("utf-16-le"), offset=0)
            assert alloc.read_utf16() == "Hello"
        assert alloc.is_released

    # IMalloc allocation lifecycle, realloc, and apartment drain
    def worker() -> None:
        with ComApartment(COINIT_MULTITHREADED):
            with co_get_malloc() as imalloc:
                alloc = malloc_alloc(imalloc, 64)
                assert alloc is not None
                assert alloc.allocator_kind == "IMalloc"
                assert alloc.byte_size == 64
                actual_size = malloc_get_size(imalloc, alloc)
                assert actual_size is not None and actual_size >= 64
                alloc.write_bytes(b"dynwinrt-imalloc", offset=0)
                assert alloc.read_bytes(16) == b"dynwinrt-imalloc"

                grown = malloc_realloc(imalloc, alloc, 128)
                assert grown is not None
                assert alloc.is_released
                assert grown.byte_size == 128
                assert grown.read_bytes(16) == b"dynwinrt-imalloc"

                # Free via realloc(..., 0)
                freed = malloc_realloc(imalloc, grown, 0)
                assert freed is None
                assert grown.is_released

                # Leave one allocation open so ComApartment exit drains it cleanly
                leaked_to_apt = malloc_alloc(imalloc, 32)
                assert leaked_to_apt is not None
        assert leaked_to_apt.is_released

    _run_in_thread(worker)

    # Unknown-size CoTaskMemWideString adopted via take_allocation() allows read_utf16()
    # but rejects unbounded read_bytes().
    def shell_item_worker() -> None:
        shell32 = ctypes.WinDLL("shell32")
        create_item = shell32.SHCreateItemFromParsingName
        create_item.argtypes = [
            ctypes.c_wchar_p,
            ctypes.c_void_p,
            ctypes.c_void_p,
            ctypes.POINTER(ctypes.c_void_p),
        ]
        create_item.restype = ctypes.c_long
        iid_bytes = uuid.UUID(IID_ISHELL_ITEM).bytes_le
        with ComApartment(COINIT_APARTMENTTHREADED):
            ppv = ctypes.c_void_p()
            assert create_item(r"C:\Windows", None, iid_bytes, ctypes.byref(ppv)) == 0
            cap = _make_capsule(ppv.value, b"shell.item.alloc")
            iface = DynComInterface.register_iunknown("IShellItem_Alloc", IID_ISHELL_ITEM)
            iface.add_method_at(
                5,
                "GetDisplayName",
                DynComMethodSig()
                .add_in(DynComType.u32())
                .add_out(DynComType.co_task_mem_wide_string()),
            )
            with from_capsule(cap, name="shell.item.alloc", adopt=True) as item:
                out_val = iface.method(5).invoke(item, [DynComValue.from_u32(0x80058000)])
                assert out_val is not None
                with out_val.take_allocation() as ctm_alloc:
                    assert out_val.is_released()
                    assert ctm_alloc.allocator_kind == "CoTaskMem"
                    assert ctm_alloc.byte_size is None
                    assert ctm_alloc.read_utf16().lower() == r"c:\windows"
                    with pytest.raises(ValueError, match="byte_size is unknown"):
                        ctm_alloc.read_bytes()

    _run_in_thread(shell_item_worker)


# ======================================================================
# 7. Live IStream (CreateStreamOnHGlobal) Counted Buffers + IErrorInfo
# ======================================================================


def test_istream_counted_read_write_and_ierrorinfo_on_failing_method():
    def worker() -> None:
        ole32 = ctypes.WinDLL("ole32")
        create_stream = ole32.CreateStreamOnHGlobal
        create_stream.argtypes = [
            ctypes.c_void_p,
            ctypes.c_int,
            ctypes.POINTER(ctypes.c_void_p),
        ]
        create_stream.restype = ctypes.c_long

        # IStream vtable:
        #   slot 3: ISequentialStream::Read(pv: CallerOutputBuffer(u8,1,2,bytes), cb: u32, pcbRead: Out u32)
        #   slot 4: ISequentialStream::Write(pv: InputBuffer(u8,1,2,bytes), cb: u32, pcbWritten: Out u32)
        #   slot 5: IStream::Seek(dlibMove: i64, dwOrigin: u32, plibNewPosition: Out u64)
        istream = (
            DynComInterface.register_iunknown("IStream", IID_ISTREAM)
            .add_method_at(
                3,
                "Read",
                DynComMethodSig()
                .add_caller_output_buffer(DynComType.u8(), 1, 2, count_in_bytes=True)
                .add_in(DynComType.u32())
                .add_out(DynComType.u32()),
            )
            .add_method_at(
                4,
                "Write",
                DynComMethodSig()
                .add_input_buffer(DynComType.u8(), 1, 2, count_in_bytes=True)
                .add_in(DynComType.u32())
                .add_out(DynComType.u32()),
            )
            .add_method_at(
                5,
                "Seek",
                DynComMethodSig()
                .add_in(DynComType.i64())
                .add_in(DynComType.u32())
                .add_out(DynComType.u64()),
            )
        )

        icreate = (
            DynComInterface.register_iunknown("ICreateErrorInfo_Stream", IID_ICREATE_ERROR_INFO)
            .add_method_at(4, "SetSource", DynComMethodSig().add_in(DynComType.pwstr()))
            .add_method_at(5, "SetDescription", DynComMethodSig().add_in(DynComType.pwstr()))
        )

        with ComApartment(COINIT_MULTITHREADED):
            raw_stream = ctypes.c_void_p()
            assert create_stream(None, 1, ctypes.byref(raw_stream)) == 0 and raw_stream.value
            cap = _make_capsule(raw_stream.value, b"ole32.IStream")

            with from_capsule(cap, name="ole32.IStream", adopt=True) as stream:
                # 1. Write immutable bytes (zero-copy PyBackedBytes path)
                part1 = b"Hello, counted "
                written1 = istream.method(4).invoke(
                    stream, [DynComValue.from_input_buffer(part1)]
                )
                assert written1 is not None and written1.to_int() == len(part1)

                # 2. Write mutable bytearray (snapshotted BEFORE py.detach())
                part2 = bytearray(b"COM stream buffers!")
                written2 = istream.method(4).invoke(
                    stream, [DynComValue.from_input_buffer(memoryview(part2))]
                )
                assert written2 is not None and written2.to_int() == len(part2)

                # 3. Write typed array.array('H') as raw bytes
                arr_u16 = array.array("H", [0x1234, 0xABCD])
                written3 = istream.method(4).invoke(
                    stream, [DynComValue.from_input_buffer(arr_u16, element_size=1)]
                )
                assert written3 is not None and written3.to_int() == 4

                expected = part1 + bytes(part2) + arr_u16.tobytes()

                # Seek back to start (STREAM_SEEK_SET = 0)
                pos = istream.method(5).invoke(
                    stream, [DynComValue.from_i64(0), DynComValue.from_u32(0)]
                )
                assert pos is not None and pos.to_int() == 0

                # Read with larger capacity than stream length -> actual-length truncation!
                read_out = istream.method(3).invoke(
                    stream, [DynComValue.from_caller_output_buffer(DynComType.u8(), 256)]
                )
                assert read_out is not None
                assert read_out.buffer_count() == len(expected)
                assert read_out.to_bytes() == expected

                # 4. Rich IErrorInfo on real failing COM method (Seek with invalid origin 99)
                set_error_info(None)
                with pytest.raises(OSError) as plain_exc:
                    istream.method(5).invoke(
                        stream, [DynComValue.from_i64(0), DynComValue.from_u32(99)]
                    )
                assert plain_exc.value.winerror == STG_E_SEEKERROR

                with create_error_info() as cei:
                    icreate.method(4).invoke(cei, [DynComValue.from_pwstr("DynWinRT.StreamTest")])
                    icreate.method(5).invoke(
                        cei, [DynComValue.from_pwstr("Custom COM stream seek error")]
                    )
                    with cei.query_interface(IID_IERROR_INFO) as ei:
                        set_error_info(ei)

                with pytest.raises(OSError) as rich_exc:
                    istream.method(5).invoke(
                        stream, [DynComValue.from_i64(0), DynComValue.from_u32(99)]
                    )
                assert rich_exc.value.winerror == STG_E_SEEKERROR
                assert "DynWinRT.StreamTest" in str(rich_exc.value)
                assert "Custom COM stream seek error" in str(rich_exc.value)
                assert get_error_info() is None

    _run_in_thread(worker)


# ======================================================================
# 8. Live IBindCtx / IEnumString EnumeratorNext + BSTR & HSTRING
# ======================================================================


def test_native_caller_outputs_copy_pods_and_trim_scalar_prefix():
    pod = DynComType.native_struct(POINT_DESCRIPTOR)
    iface = DynComInterface.register_iunknown("Test.IOutput", "5ff461d8-205d-4976-9080-10aef5aeb75a")
    iface.add_method_at(3, "Points", DynComMethodSig().add_caller_output_buffer(pod, 1).add_in(DynComType.u32()))
    iface.add_method_at(4, "Floats", DynComMethodSig().add_caller_output_buffer(
        DynComType.f32(), 1, 2
    ).add_in(DynComType.u32()).add_out(DynComType.u32()))
    for count in (-1, 1 << 63):
        with pytest.raises((ValueError, OverflowError, OSError)):
            DynComValue.from_caller_output_buffer(pod, count)

    def fill(slot, capacity):
        assert capacity.to_int() == 2
        data = struct.pack("<iiii", 10, 20, -30, 40) if slot == 3 else struct.pack("<f", 1.25)
        return S_OK, DynComValue.from_input_buffer(data)

    with ComApartment(COINIT_MULTITHREADED), com_abi.create_sink_handle(iface, fill) as sink:
        with iface.method(3).invoke(sink.value, [DynComValue.from_caller_output_buffer(pod, 2)]) as out:
            with out.to_native_struct_array(POINT_DESCRIPTOR) as points:
                assert [(points[i]["x"], points[i]["y"]) for i in range(len(points))] == [(10, 20), (-30, 40)]
        with iface.method(4).invoke(sink.value, [DynComValue.from_caller_output_buffer(DynComType.f32(), 2)]) as out:
            assert out.to_bytes() == struct.pack("<f", 1.25)


@pytest.mark.parametrize(("kind", "iid"), [
    ("and", "a7d0af36-b912-45fe-9855-091ddc174aec"),
    ("or", "8753f032-3db1-47b5-a1fc-6e34a266c712"),
])
def test_callee_children_transfer_once_and_release_failed_outputs(kind, iid):
    from dynwinrt import dynwinrt as native

    if not hasattr(native, "_test_callee_array"):
        pytest.skip("requires test-hooks")
    child = WinGUID.parse("352ffba8-0973-437c-a61f-f64cafd81df9")
    method = DynComInterface.register_iunknown(kind, iid).add_method_at(
        4, "GetChildrenAsNativeArray",
        DynComMethodSig().add_co_task_mem_output_buffer(DynComType.interface_type(child), 1)
        .add_out(DynComType.i32()),
    ).method(4)
    with ComApartment(COINIT_MULTITHREADED):
        before = dynwinrt.get_runtime_diagnostics().com.references
        for mode, status, count in [
            ("normal", 0, 2), ("empty", 0, 0), ("allocatedEmpty", 0, 0), ("hole", 0, None),
            ("negative", 0, None), ("overflow", 0, None), ("null", 0, None), ("normal", -2147467259, None),
        ]:
            with native._test_callee_array(kind, status, mode) as owner:
                if count is None:
                    with pytest.raises(OSError):
                        method.invoke(owner, [])
                else:
                    result = method.invoke(owner, [])
                    items = result.take_com_list()
                    try:
                        assert len(items) == count
                        assert result.is_released()
                        for item in items:
                            item.query_interface(child).release()
                    finally:
                        for item in items:
                            item.release()
            assert dynwinrt.get_runtime_diagnostics().com.references == before


def test_callee_scalar_pod_and_layout_identity():
    from dynwinrt import dynwinrt as native

    if not hasattr(native, "_test_callee_array"):
        pytest.skip("requires test-hooks")
    fields = ["wYear", "wMonth", "wDayOfWeek", "wDay", "wHour", "wMinute", "wSecond", "wMilliseconds"]
    layout = {"size": 16, "alignment": 2, "fields": [
        {"name": name, "offset": i * 2, "count": 1, "type": {"kind": "u16"}}
        for i, name in enumerate(fields)
    ]}
    time = json.dumps({"name": "Windows.Win32.Foundation.SYSTEMTIME", "x86": layout, "x64": layout, "arm64": layout})
    automation = DynComInterface.register_iunknown("IUIAutomation", "30cbe57d-d9d0-452a-ab13-7ac5ac4825ee")
    for slot, name, kind, element in [
        (43, "IntSafeArrayToNativeArray", "i32", DynComType.i32()),
        (46, "SafeArrayToRectNativeArray", "f64", DynComType.native_struct(RECT_DESCRIPTOR)),
    ]:
        automation.add_method_at(slot, name, DynComMethodSig().add_in(DynComType.safe_array(kind))
                                 .add_co_task_mem_output_buffer(element, 2).add_out(DynComType.i32()))
    with ComApartment(COINIT_MULTITHREADED):
        before = dynwinrt.get_runtime_diagnostics().com.references
        with (
            native._test_callee_array("automation", 0, "normal") as owner,
            com.DynComSafeArray.from_i32([-7, 42]) as ints,
            com.DynComSafeArray.from_f64([-10, 20, 40, 20, 50, 60, 20, 20]) as doubles,
        ):
            with automation.method(43).invoke(owner, [DynComValue.from_safe_array(ints)]) as result:
                assert result.to_bytes() == struct.pack("<ii", -7, 42)
            with automation.method(46).invoke(owner, [DynComValue.from_safe_array(doubles)]) as result:
                with pytest.raises(OSError, match="layout identity"):
                    result.to_native_struct_array(time)
                with result.to_native_struct_array(RECT_DESCRIPTOR) as rects:
                    assert [rects[i]["left"] for i in range(len(rects))] == [-10, 50]
            for slot, array in [(43, ints), (46, doubles)]:
                for mode, status in [("empty", 0), ("allocatedEmpty", 0), ("negative", 0),
                                     ("null", 0), ("normal", -2147467259)]:
                    with native._test_callee_array("automation", status, mode) as fixture:
                        with DynComValue.from_safe_array(array) as arg:
                            if mode in ("empty", "allocatedEmpty"):
                                with automation.method(slot).invoke(fixture, [arg]) as result:
                                    assert result.to_bytes() == b""
                            else:
                                with pytest.raises(OSError):
                                    automation.method(slot).invoke(fixture, [arg])
        assert dynwinrt.get_runtime_diagnostics().com.references == before


def test_callee_generated_task_registers_inherited_dispatch_and_preserves_status(tmp_path, monkeypatch):
    from contextlib import ExitStack
    from dynwinrt import dynwinrt as native

    codegen = os.environ.get("DYNWINRT_CODEGEN")
    winmd = os.environ.get("DYNWINRT_WIN32_WINMD")
    if not hasattr(native, "_test_callee_array") or not codegen or not winmd:
        pytest.skip("requires test-hooks, codegen and Win32 metadata")
    subprocess.run([
        codegen, "generate", "--lang", "py", "--no-pyi", "--winmd", winmd,
        "--class-name", "Windows.Win32.System.TaskScheduler.IRegisteredTask",
        "--output", str(tmp_path / "generated_task"),
    ], check=True)
    monkeypatch.syspath_prepend(str(tmp_path))
    from generated_task.com import IRegisteredTask, SYSTEMTIME

    with ComApartment(COINIT_MULTITHREADED):
        before = dynwinrt.get_runtime_diagnostics().com.references
        with SYSTEMTIME(w_year=2025) as start, SYSTEMTIME(w_year=2026) as end:
            for status, requested in [(0, 3), (1, 2), (0, 1), (2, 2), (-2147467259, 2)]:
                with (
                    native._test_callee_array("task", status, "normal") as raw,
                    com.project_as(raw, IRegisteredTask) as task,
                ):
                    if status < 0 or status == 2 or requested == 1:
                        with pytest.raises(OSError):
                            task.get_run_times(start, end, requested)
                    else:
                        hr, times = task.get_run_times(start, end, requested)
                        with ExitStack() as owners:
                            years = [owners.enter_context(run).w_year for run in times]
                            assert hr == status
                            assert years == [2025, 2026]
        assert dynwinrt.get_runtime_diagnostics().com.references == before


def test_timed_wmi_next_releases_partial_and_failed_outputs():
    from dynwinrt import dynwinrt as native
    if not hasattr(native, "_test_wbem_enumerator"):
        pytest.skip("requires test-hooks")
    row = DynComType.interface_type(WinGUID.parse("dc12a681-737f-11cf-884d-00aa004b2e24"))
    iface = DynComInterface.register_iunknown("IEnumWbemClassObject", "027947e1-d731-11ce-a357-000000000001")
    iface.add_method_at(4, "Next", DynComMethodSig().add_in(DynComType.i32()).add_in(DynComType.u32())
                        .add_enumerator_next_buffer(row, 1, 3).add_out(DynComType.u32()).enumerator_next_hresult(4))
    with ComApartment(COINIT_MULTITHREADED):
        before = dynwinrt.get_runtime_diagnostics().com.references
        for status, fetched in [(0, 2), (1, 1), (0x40004, 1), (1, 3), (-2147467259, 1)]:
            with native._test_wbem_enumerator(status, fetched) as rows:
                args = [DynComValue.from_i32(-1), DynComValue.from_enumerator_output_buffer(row, 2)]
                if status < 0 or fetched > 2:
                    with pytest.raises((ValueError, OSError)):
                        iface.method(4).invoke_all(rows, args)
                else:
                    hr, batch = iface.method(4).invoke_all(rows, args)
                    assert hr.to_hresult() == status
                    items = batch.take_com_list()
                    assert len(items) == fetched
                    for item in items:
                        item.release()
            assert dynwinrt.get_runtime_diagnostics().com.references == before


def test_timed_wmi_next_generated_row_outputs(tmp_path, monkeypatch):
    from dynwinrt import dynwinrt as native

    if not hasattr(native, "_test_wbem_enumerator"):
        pytest.skip("requires test-hooks")
    codegen = os.environ.get("DYNWINRT_CODEGEN")
    winmd = os.environ.get("DYNWINRT_WIN32_WINMD")
    if not codegen or not winmd:
        pytest.skip("requires codegen and Win32 metadata")
    subprocess.run(
        [
            codegen, "generate", "--lang", "py", "--no-pyi", "--winmd", winmd,
            "--class-name", "Windows.Win32.System.Wmi.IEnumWbemClassObject,Windows.Win32.System.Wmi.IWbemClassObject",
            "--output", str(tmp_path / "generated_wmi"),
        ],
        check=True,
    )
    monkeypatch.syspath_prepend(str(tmp_path))
    from generated_wmi.com import IEnumWbemClassObject

    with ComApartment(COINIT_MULTITHREADED):
        before = dynwinrt.get_runtime_diagnostics().com.references
        with native._test_wbem_enumerator(0, 2) as raw, IEnumWbemClassObject.from_value(raw) as rows:
            status, items = rows.next(-1, 2)
            assert status == 0
            with items[0] as row, items[1] as failing:
                for key, vt, cim, expected in [
                    ("Caption", 8, 8, "Windows\0fixture"),
                    ("Count", 3, 3, -42),
                    ("Absent", 1, 8, None),
                ]:
                    value, ty, flavor = row.get(key, 0)
                    with value:
                        assert (value.vt, ty, flavor, value.to_py()) == (vt, cim, 32, expected)
                with pytest.raises(ValueError, match="embedded NUL"):
                    row.get("Caption\0truncated", 0)
                row.put("NewCount", 0, None, 3)
                with com.DynComVariant.from_i32(-42) as count:
                    row.put("Count", 0, count, 0)
                    assert count.to_int() == -42

                hr, name, child, ty, flavor = row.next(0)
                with child, child.to_interface() as nested:
                    assert (hr, name, child.vt, ty, flavor) == (0, "Child", 13, 13, 32)
                    assert not nested.is_null()
                hr, name, in_signature, out_signature = row.next_method(0)
                with in_signature, out_signature:
                    assert (hr, name) == (0, "Run")
                    assert not in_signature.is_null() and not out_signature.is_null()

                active = dynwinrt.get_runtime_diagnostics().com.references
                assert row.next(0) == (0x40005,)
                assert row.next_method(0) == (0x40005,)
                assert dynwinrt.get_runtime_diagnostics().com.references == active
                for call in (
                    lambda: failing.get("Caption", 0),
                    lambda: failing.next(0),
                    lambda: failing.next_method(0),
                ):
                    with pytest.raises(OSError) as error:
                        call()
                    assert error.value.winerror == -2147467259  # E_FAIL
                    assert dynwinrt.get_runtime_diagnostics().com.references == active
        assert dynwinrt.get_runtime_diagnostics().com.references == before


def test_live_ienumstring_next_and_bstr_hstring_embedded_nul():
    def worker() -> None:
        # Stock-Windows CLSID_ACListISF (Shell AutoComplete Namespace) implements
        # IEnumString (slot 3: Next, slot 5: Reset) and enumerates real shell paths
        # as CoTaskMem-allocated UTF-16 strings!
        CLSID_ACLIST_ISF = "03C036F1-A186-11D0-824A-00AA005B4383"
        ienum_string = (
            DynComInterface.register_iunknown("IEnumString", IID_IENUM_STRING)
            .add_method_at(
                3,
                "Next",
                DynComMethodSig()
                .add_in(DynComType.u32())
                .add_enumerator_next_buffer(DynComType.co_task_mem_wide_string(), 0, 2)
                .add_out(DynComType.u32())
                .enumerator_next_hresult(),
            )
            .add_method_at(5, "Reset", DynComMethodSig())
        )

        with ComApartment(COINIT_APARTMENTTHREADED):
            with co_create_instance(CLSID_ACLIST_ISF, IID_IENUM_STRING) as enum_obj:
                ienum_string.method(5).invoke(enum_obj)
                hr_val, batch_val = ienum_string.method(3).invoke_all(
                    enum_obj,
                    [
                        DynComValue.from_enumerator_output_buffer(
                            DynComType.co_task_mem_wide_string(), 4
                        )
                    ],
                )
                hr = hr_val.to_hresult()
                assert hr in (S_OK, S_FALSE)
                items = batch_val.to_string_list()
                assert all(isinstance(s, str) and len(s) > 0 for s in items)
                if hr == S_OK:
                    assert 1 <= len(items) <= 4
                else:
                    assert len(items) <= 4

    _run_in_thread(worker)

    # BSTR embedded NUL preservation (Python -> DynComValue -> to_bstr)
    bstr_val = DynComValue.from_bstr("a\x00b\x00c")
    assert bstr_val.to_bstr() == "a\x00b\x00c"
    assert bstr_val.to_str() == "a\x00b\x00c"
    assert DynComValue.from_bstr(None).to_bstr() is None

    # HSTRING embedded NUL preservation and strict non-pointer projection
    hs_val = DynComValue.from_hstring("x\x00y")
    assert hs_val.to_str() == "x\x00y"
    with pytest.raises(TypeError):
        hs_val.to_pointer()
    with pytest.raises(TypeError):
        hs_val.to_handle()
    with pytest.raises(TypeError):
        hs_val.to_int()


# ======================================================================
# 9. Strict Typing Checks (mypy --strict & pyright strict on 3.12 & 3.13)
# ======================================================================


def test_phase12_stubs_mypy_and_pyright_strict(tmp_path: Path):
    positive = tmp_path / "phase12_positive.py"
    positive.write_text(
        """
from __future__ import annotations
import dynwinrt.com as com
import dynwinrt.com.abi as com_abi
import dynwinrt.com.unsafe as com_unsafe

desc: dict[str, object] = {"name": "P"}
with com.DynComNativeStruct(desc) as st:
    _sz: int = st.byte_size
    _al: int = st.alignment
    _raw: bytes = st.to_bytes()
    _copy: com.DynComNativeStruct = st.clone()
    _txt: str = st.read_utf16_field("name")
    st.write_utf16_field("name", "ok")

with com.DynComNativeStructArray(desc, 2) as arr:
    _n: int = len(arr)
    _el: com.DynComNativeStruct = arr[0]
    arr[1] = _el
    mv = memoryview(arr)
    mv.release()

with com.DynComNativeUnion(desc, "x") as un:
    _af: str | None = un.active_field
    _ub: bytes = un.to_bytes()

with com.DynComAllocation.alloc_co_task_mem(16) as alloc:
    _ak: str = alloc.allocator_kind
    _bs: int | None = alloc.byte_size
    alloc.write_bytes(b"abcd", offset=0)
    _rb: bytes = alloc.read_bytes(4, offset=0)
    _u16: str = alloc.read_utf16()

with com_unsafe.adopt_owned_handle(1, "CloseHandle") as oh:
    _hv: int = oh.value
    _ck: str = oh.cleanup_kind
    _rel: bool = oh.is_released

sig = (
    com_abi.DynComMethodSig()
    .add_input_buffer(com_abi.DynComType.u8(), 1, 2, count_in_bytes=True)
    .add_caller_output_buffer(com_abi.DynComType.u8(), 1, 2, count_in_bytes=True, two_call=True)
    .add_enumerator_next_buffer(com_abi.DynComType.co_task_mem_wide_string(), 0, 2)
    .add_co_task_mem_output_buffer(com_abi.DynComType.u32(), 1)
    .enumerator_next_hresult()
)
_v1: com_abi.DynComValue = com_abi.DynComValue.from_input_buffer(b"abc")
_v2: com_abi.DynComValue = com_abi.DynComValue.from_caller_output_buffer(
    com_abi.DynComType.u8(), 8
)
_ = (sig, _v1, _v2, _sz, _al, _raw, _copy, _txt, _n, _af, _ub, _ak, _bs, _rb, _u16, _hv, _ck, _rel)
""".strip()
        + "\n",
        encoding="utf-8",
    )
    negative = tmp_path / "phase12_negative.py"
    negative.write_text(
        """
from __future__ import annotations
import dynwinrt.com as com
import dynwinrt.com.unsafe as com_unsafe

com.DynComNativeStruct(123)  # type: ignore[arg-type]
com.DynComNativeStructArray("{}", "two")  # type: ignore[arg-type]
com.DynComAllocation.alloc_co_task_mem("16")  # type: ignore[arg-type]
_leak = com.adopt_owned_handle  # type: ignore[attr-defined]
com_unsafe.adopt_owned_handle("bad", "CloseHandle")  # type: ignore[arg-type]
""".strip()
        + "\n",
        encoding="utf-8",
    )

    for py_ver in ("3.12", "3.13"):
        result = subprocess.run(
            [
                sys.executable,
                "-m",
                "mypy",
                "--strict",
                "--warn-unused-ignores",
                "--python-version",
                py_ver,
                "--no-incremental",
                "--cache-dir",
                str(tmp_path / f"mypy_cache_{py_ver}"),
                str(positive),
                str(negative),
            ],
            capture_output=True,
            text=True,
            timeout=60,
        )
        assert result.returncode == 0, f"mypy {py_ver}:\n" + result.stdout + result.stderr

    pyright_exe = Path(sys.executable).parent / "pyright.exe"
    if pyright_exe.is_file():
        pyright_config = tmp_path / "pyrightconfig.json"
        pyright_config.write_text(
            '{"typeCheckingMode": "strict", "reportUnnecessaryTypeIgnoreComment": true}\n',
            encoding="utf-8",
        )
        pyright_negative = tmp_path / "phase12_pyright_negative.py"
        pyright_negative.write_text(
            """
from __future__ import annotations
import dynwinrt.com as com
import dynwinrt.com.unsafe as com_unsafe

com.DynComNativeStruct(123)  # pyright: ignore[reportArgumentType]
com.DynComNativeStructArray("{}", "two")  # pyright: ignore[reportArgumentType]
com.DynComAllocation.alloc_co_task_mem("16")  # pyright: ignore[reportArgumentType]
com.adopt_owned_handle  # pyright: ignore[reportAttributeAccessIssue, reportUnknownMemberType]
com_unsafe.adopt_owned_handle("bad", "CloseHandle")  # pyright: ignore[reportArgumentType]
""".strip()
            + "\n",
            encoding="utf-8",
        )
        for py_ver in ("3.12", "3.13"):
            pr = subprocess.run(
                [
                    str(pyright_exe),
                    "-p",
                    str(pyright_config),
                    "--pythonversion",
                    py_ver,
                    "--pythonpath",
                    sys.executable,
                    str(positive),
                    str(pyright_negative),
                ],
                capture_output=True,
                text=True,
                timeout=60,
            )
            assert pr.returncode == 0, f"pyright {py_ver}:\n" + pr.stdout + pr.stderr


# ======================================================================
# 10. Lock-Reentrancy & Live OwnedHandle COM Output Regressions
# ======================================================================


def test_reentrant_index_does_not_deadlock_allocation_struct_union_or_array():
    # 1. DynComAllocation.read_bytes / write_bytes with reentrant __index__
    with DynComAllocation.alloc_co_task_mem(16) as alloc:
        alloc.write_bytes(b"0123456789abcdef")

        class _ReentrantAllocLen:
            def __init__(self, target: DynComAllocation, n: int) -> None:
                self._target = target
                self._n = n
                self.observed_released: bool | None = None
                self.observed_size: int | None = None

            def __index__(self) -> int:
                self.observed_released = self._target.is_released
                self.observed_size = self._target.byte_size
                assert self._target.read_bytes(2) == b"01"
                return self._n

        re_len = _ReentrantAllocLen(alloc, 4)
        assert alloc.read_bytes(re_len, offset=2) == b"2345"
        assert re_len.observed_released is False
        assert re_len.observed_size == 16

        re_off = _ReentrantAllocLen(alloc, 6)
        alloc.write_bytes(b"ZZ", offset=re_off)
        assert alloc.read_bytes(2, offset=6) == b"ZZ"

    # 2. DynComNativeStruct.set_field (scalar AND fixed-array sequence element)
    array_pod_layout = {
        "size": 16,
        "alignment": 4,
        "fields": [
            {"name": "tag", "offset": 0, "count": 1, "type": {"kind": "u32"}},
            {"name": "items", "offset": 4, "count": 3, "type": {"kind": "u32"}},
        ],
    }
    array_pod_desc = {
        "name": "Test.ReentrantArrayPod",
        "x86": array_pod_layout,
        "x64": array_pod_layout,
        "arm64": array_pod_layout,
    }
    with DynComNativeStruct(array_pod_desc) as pod:
        pod["tag"] = 7

        class _ReentrantStructInt:
            def __init__(self, target: DynComNativeStruct, val: int) -> None:
                self._target = target
                self._val = val

            def __index__(self) -> int:
                assert not self._target.is_released
                _ = self._target.to_bytes()
                return self._val + int(self._target["tag"])

        pod.set_field("tag", _ReentrantStructInt(pod, 10))
        assert pod["tag"] == 17

        pod.set_field(
            "items",
            [
                _ReentrantStructInt(pod, 1),
                _ReentrantStructInt(pod, 2),
                _ReentrantStructInt(pod, 3),
            ],
        )
        assert pod["items"] == [18, 19, 20]

    # 3. DynComNativeStructArray indexing & mutation with reentrant __index__
    pt = DynComNativeStruct(POINT_DESCRIPTOR)
    pt["x"], pt["y"] = 5, 6
    with DynComNativeStructArray(POINT_DESCRIPTOR, 2) as arr:

        class _ReentrantArrayIdx:
            def __init__(self, target: DynComNativeStructArray, idx: int) -> None:
                self._target = target
                self._idx = idx

            def __index__(self) -> int:
                assert len(self._target) == 2
                _ = self._target.to_bytes()
                return self._idx

        arr[_ReentrantArrayIdx(arr, 1)] = pt
        fetched = arr[_ReentrantArrayIdx(arr, 1)]
        assert fetched["x"] == 5 and fetched["y"] == 6

    # 4. DynComNativeUnion.set_field with reentrant __index__
    with DynComNativeUnion(SCALAR_UNION_DESCRIPTOR, "as_u64") as un:

        class _ReentrantUnionInt:
            def __init__(self, target: DynComNativeUnion, val: int) -> None:
                self._target = target
                self._val = val

            def __index__(self) -> int:
                assert self._target.active_field == "as_u64"
                _ = self._target.to_bytes()
                return self._val

        un.set_field("as_i32", _ReentrantUnionInt(un, 99))
        assert un.active_field == "as_i32"
        assert un.get_field() == 99


def test_live_com_owned_handle_output_adopts_and_releases_hbitmap():
    def worker() -> None:
        gdi32 = ctypes.WinDLL("gdi32", use_last_error=True)
        gdi32.CreateBitmap.argtypes = [
            ctypes.c_int,
            ctypes.c_int,
            ctypes.c_uint,
            ctypes.c_uint,
            ctypes.c_void_p,
        ]
        gdi32.CreateBitmap.restype = ctypes.c_void_p
        gdi32.GetObjectW.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.c_void_p]
        gdi32.GetObjectW.restype = ctypes.c_int

        # Minimal live COM object implementing conforming IUnknown + slot 3
        # GetBitmap(HBITMAP* out) to exercise the full Python invoke ->
        # PointerOutputKind::OwnedHandle -> AdoptedInvokeOutput::OwnedHandle ->
        # take_owned_handle -> DynComOwnedHandle path.
        IID_IUNKNOWN_BYTES = uuid.UUID("00000000-0000-0000-C000-000000000046").bytes_le
        IID_BITMAP_PRODUCER = "9f4307c2-0d5b-4382-b8b8-13d55ef85d77"
        IID_BITMAP_PRODUCER_BYTES = uuid.UUID(IID_BITMAP_PRODUCER).bytes_le
        E_POINTER = -2147467261
        E_NOINTERFACE = -2147467262

        produced_handles: list[int] = []

        QI_FN = ctypes.WINFUNCTYPE(
            ctypes.c_long, ctypes.c_void_p, ctypes.c_void_p, ctypes.POINTER(ctypes.c_void_p)
        )
        REF_FN = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)
        GET_BMP_FN = ctypes.WINFUNCTYPE(
            ctypes.c_long, ctypes.c_void_p, ctypes.POINTER(ctypes.c_void_p)
        )

        refcount = [1]

        def _qi(this: int, iid_ptr: int, out_ppv: Any) -> int:
            if not out_ppv:
                return E_POINTER
            out_ppv[0] = None
            if not iid_ptr:
                return E_POINTER
            requested = ctypes.string_at(iid_ptr, 16)
            if requested in (IID_IUNKNOWN_BYTES, IID_BITMAP_PRODUCER_BYTES):
                refcount[0] += 1
                out_ppv[0] = this
                return 0
            return E_NOINTERFACE

        def _addref(_this: int) -> int:
            refcount[0] += 1
            return refcount[0]

        def _release(_this: int) -> int:
            refcount[0] -= 1
            return refcount[0]

        def _get_bmp(_this: int, out_hbmp: Any) -> int:
            bmp = gdi32.CreateBitmap(2, 2, 1, 1, None)
            assert bmp
            produced_handles.append(int(bmp))
            out_hbmp[0] = bmp
            return 0

        qi_cb = QI_FN(_qi)
        addref_cb = REF_FN(_addref)
        release_cb = REF_FN(_release)
        get_bmp_cb = GET_BMP_FN(_get_bmp)

        vtable = (ctypes.c_void_p * 4)(
            ctypes.cast(qi_cb, ctypes.c_void_p).value,
            ctypes.cast(addref_cb, ctypes.c_void_p).value,
            ctypes.cast(release_cb, ctypes.c_void_p).value,
            ctypes.cast(get_bmp_cb, ctypes.c_void_p).value,
        )
        com_obj = ctypes.c_void_p(ctypes.addressof(vtable))

        iface = DynComInterface.register_iunknown(
            "Test.IBitmapProducer", IID_BITMAP_PRODUCER
        ).add_method_at(
            3,
            "GetBitmap",
            DynComMethodSig().add_out(DynComType.delete_object_handle()),
        )

        bmp_info = ctypes.create_string_buffer(64)
        with ComApartment(COINIT_MULTITHREADED):
            cap = _make_capsule(ctypes.addressof(com_obj), b"test.IBitmapProducer")
            with from_capsule(cap, name="test.IBitmapProducer", adopt=True) as producer:
                # Verify conforming QueryInterface on the fixture
                with producer.cast(IID_BITMAP_PRODUCER) as same_iface:
                    assert not same_iface.is_null()
                assert producer.try_cast("11111111-2222-3333-4444-555555555555") is None

                out_val = iface.method(3).invoke(producer)
                assert out_val is not None
                assert len(produced_handles) == 1
                raw_bmp = produced_handles[0]
                assert gdi32.GetObjectW(raw_bmp, 32, bmp_info) > 0

                with out_val.take_owned_handle() as owned:
                    assert out_val.is_released()
                    assert owned.value == raw_bmp
                    assert owned.cleanup_kind == "DeleteObject"
                    assert gdi32.GetObjectW(raw_bmp, 32, bmp_info) > 0

                assert owned.is_released
                assert gdi32.GetObjectW(raw_bmp, 32, bmp_info) == 0

    _run_in_thread(worker)


def test_malloc_realloc_zeroes_newly_grown_tail_bytes():
    def worker() -> None:
        with ComApartment(COINIT_MULTITHREADED):
            with co_get_malloc() as imalloc:
                # Poison recycled heap blocks with 0xAB so an unzeroed HeapReAlloc
                # tail would expose non-zero heap bytes.
                poison_blocks = []
                for _ in range(8):
                    blk = malloc_alloc(imalloc, 256)
                    assert blk is not None
                    blk.write_bytes(b"\xab" * 256)
                    poison_blocks.append(blk)
                for blk in poison_blocks:
                    blk.release()

                alloc = malloc_alloc(imalloc, 16)
                assert alloc is not None
                alloc.write_bytes(b"0123456789abcdef")

                grown = malloc_realloc(imalloc, alloc, 256)
                assert grown is not None
                assert alloc.is_released
                assert grown.byte_size == 256
                data = grown.read_bytes()
                assert data[:16] == b"0123456789abcdef"
                assert data[16:] == b"\x00" * (256 - 16)

                # Shrinking preserves prefix and keeps exact byte_size
                shrunk = malloc_realloc(imalloc, grown, 8)
                assert shrunk is not None
                assert grown.is_released
                assert shrunk.read_bytes() == b"01234567"
                shrunk.release()

    _run_in_thread(worker)


def test_native_struct_array_enforces_size_of_layout_in_from_structs_set_and_pointer():
    good = DynComNativeStruct(SIZED_POD_DESCRIPTOR)
    good["flags"] = 42

    # 1. set_field / __setitem__ fail closed when mutating a sizeOfLayout field != layout.size()
    with pytest.raises(ValueError, match="sizeOfLayout"):
        good["cbSize"] = 999
    with pytest.raises(ValueError, match="sizeOfLayout"):
        good.set_field("cbSize", 8)
    assert good["cbSize"] == 16
    # Writing back the exact layout size remains permitted (e.g. repairing native-corrupted bytes)
    good["cbSize"] = 16
    assert good["cbSize"] == 16

    # 2. Valid structs succeed in from_structs() and arr[i] = ...
    with DynComNativeStructArray.from_structs(SIZED_POD_DESCRIPTOR, [good, good]) as arr:
        assert arr[0]["cbSize"] == 16 and arr[0]["flags"] == 42
        assert arr[1]["cbSize"] == 16 and arr[1]["flags"] == 42

    # 3. memoryview(bytearray) snapshot via DynComValue.from_bytes uses dual-lock critical section
    backing = bytearray(b"hello-mv")
    mv = memoryview(backing)
    try:
        val = DynComValue.from_bytes(mv)
        backing[:] = b"mutated!"
        assert val.to_bytes() == b"hello-mv"
    finally:
        mv.release()


def test_interface_array_and_take_com_list_off_gil_paths():
    def worker() -> None:
        IID_IUNKNOWN = "00000000-0000-0000-C000-000000000046"
        IID_IMALLOC = "00000002-0000-0000-C000-000000000046"
        with ComApartment(COINIT_MULTITHREADED):
            with co_get_malloc() as m1, co_get_malloc() as m2:
                # Valid interface array runs QI off-GIL
                with DynComValue.from_interface_array(IID_IMALLOC, [m1, m2]) as arr_val:
                    assert arr_val.buffer_count() == 2
                # Unsupported IID fails cleanly with E_NOINTERFACE off-GIL
                with pytest.raises(OSError):
                    DynComValue.from_interface_array(
                        "11111111-2222-3333-4444-555555555555", [m1]
                    )
                # take_com_list on a non-COM buffer rejects with TypeError and leaves value live
                with DynComValue.from_input_buffer(b"abcd") as non_com:
                    with pytest.raises(TypeError):
                        non_com.take_com_list()
                    assert not non_com.is_released()
                    assert non_com.to_bytes() == b"abcd"
                # Valid IUnknown interface array also works
                with DynComValue.from_interface_array(IID_IUNKNOWN, [m1]) as unk_arr:
                    assert unk_arr.buffer_count() == 1

                # Custom PySequence subclass yielding a fresh COM object on index 0
                # and failing on index 1 exercises off-GIL cleanup of pinned COM
                # args/pins on error.
                class FailingArgSequence(list):
                    def __init__(self) -> None:
                        super().__init__([None, None])

                    def __getitem__(self, idx: int):
                        if idx == 0:
                            # Fresh unreferenced DynComValue so arg_pin/pinned_arg
                            # can become the last owner before index 1 fails.
                            return co_get_malloc()
                        raise ValueError("boom on second argument")

                with pytest.raises(ValueError, match="boom on second argument"):
                    DynComValue.from_interface_array(IID_IMALLOC, FailingArgSequence())

                sig = (
                    DynComMethodSig()
                    .add_in(DynComType.interface_type(IID_IMALLOC))
                    .add_in(DynComType.u32())
                )
                iface = DynComInterface.register_iunknown(
                    "ITestArgFail", IID_IMALLOC
                ).add_method_at(3, "FailMethod", sig)
                method = iface.method(3)
                with pytest.raises(ValueError, match="boom on second argument"):
                    method.invoke(m1, FailingArgSequence())

    _run_in_thread(worker)


def test_native_struct_array_pointer_invalid_cbsize_and_reusable_after_error():
    def worker() -> None:
        desc = {
            "name": "Test.SizedArrayPtr",
            "initializers": [{"kind": "sizeOfLayout", "field": "cbSize"}],
            "x86": {
                "size": 8,
                "alignment": 4,
                "fields": [
                    {"name": "cbSize", "offset": 0, "count": 1, "type": {"kind": "u32"}},
                    {"name": "val", "offset": 4, "count": 1, "type": {"kind": "u32"}},
                ],
            },
            "x64": {
                "size": 8,
                "alignment": 4,
                "fields": [
                    {"name": "cbSize", "offset": 0, "count": 1, "type": {"kind": "u32"}},
                    {"name": "val", "offset": 4, "count": 1, "type": {"kind": "u32"}},
                ],
            },
            "arm64": {
                "size": 8,
                "alignment": 4,
                "fields": [
                    {"name": "cbSize", "offset": 0, "count": 1, "type": {"kind": "u32"}},
                    {"name": "val", "offset": 4, "count": 1, "type": {"kind": "u32"}},
                ],
            },
        }
        IID_MUTATOR = "44444444-5555-6666-7777-888888888888"
        IID_IUNKNOWN_BYTES = uuid.UUID("00000000-0000-0000-C000-000000000046").bytes_le
        IID_MUTATOR_BYTES = uuid.UUID(IID_MUTATOR).bytes_le

        refcount = [1]
        QI_FN = ctypes.WINFUNCTYPE(ctypes.c_long, ctypes.c_void_p, ctypes.c_void_p, ctypes.POINTER(ctypes.c_void_p))
        ADDREF_FN = ctypes.WINFUNCTYPE(ctypes.c_ulong, ctypes.c_void_p)
        RELEASE_FN = ctypes.WINFUNCTYPE(ctypes.c_ulong, ctypes.c_void_p)
        CORRUPT_FN = ctypes.WINFUNCTYPE(ctypes.c_long, ctypes.c_void_p, ctypes.c_void_p)
        READBUF_FN = ctypes.WINFUNCTYPE(
            ctypes.c_long, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_uint32
        )

        def _qi(this_ptr, riid_ptr, ppv):
            if not ppv:
                return -2147467261  # E_POINTER
            riid = ctypes.string_at(riid_ptr, 16)
            if riid in (IID_IUNKNOWN_BYTES, IID_MUTATOR_BYTES):
                refcount[0] += 1
                ppv[0] = this_ptr
                return 0
            ppv[0] = 0
            return -2147467262  # E_NOINTERFACE

        def _addref(_this_ptr):
            refcount[0] += 1
            return refcount[0]

        def _release(_this_ptr):
            refcount[0] -= 1
            return refcount[0]

        call_count = [0]
        readbuf_count = [0]

        def _corrupt(_this_ptr, arr_ptr):
            call_count[0] += 1
            # Overwrite element 1's cbSize (at byte offset 8) with invalid 999.
            ctypes.c_uint32.from_address(arr_ptr + 8).value = 999
            return 0

        def _readbuf(_this_ptr, _buf_ptr, _count):
            readbuf_count[0] += 1
            return -2147467259  # E_FAIL

        class VTable(ctypes.Structure):
            _fields_ = [
                ("QueryInterface", QI_FN),
                ("AddRef", ADDREF_FN),
                ("Release", RELEASE_FN),
                ("CorruptElement1", CORRUPT_FN),
                ("ReadBuf", READBUF_FN),
            ]

        class ComObj(ctypes.Structure):
            _fields_ = [("lpVtbl", ctypes.POINTER(VTable))]

        qi_cb = QI_FN(_qi)
        addref_cb = ADDREF_FN(_addref)
        release_cb = RELEASE_FN(_release)
        corrupt_cb = CORRUPT_FN(_corrupt)
        readbuf_cb = READBUF_FN(_readbuf)
        vtbl = VTable(qi_cb, addref_cb, release_cb, corrupt_cb, readbuf_cb)
        obj = ComObj(ctypes.pointer(vtbl))
        obj_addr = ctypes.addressof(obj)

        PyCapsule_New = ctypes.pythonapi.PyCapsule_New
        PyCapsule_New.restype = ctypes.py_object
        PyCapsule_New.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_void_p]

        with ComApartment(COINIT_MULTITHREADED):
            cap = PyCapsule_New(ctypes.c_void_p(obj_addr), b"dynwinrt.com.IUnknown", None)
            with from_capsule(cap, adopt=True) as receiver, DynComNativeStructArray(desc, 2) as arr:
                sig_ptr = DynComMethodSig().add_in(DynComType.data_pointer())
                sig_buf = (
                    DynComMethodSig()
                    .add_input_buffer(DynComType.native_struct(desc), 1)
                    .add_in(DynComType.u32())
                )
                iface = (
                    DynComInterface.register_iunknown("ITestBadCbSizeArr", IID_MUTATOR)
                    .add_method_at(3, "CorruptElement1", sig_ptr)
                    .add_method_at(4, "ReadBuf", sig_buf)
                )
                m_ptr = iface.method(3)
                m_buf = iface.method(4)

                # Call 1 succeeds (valid cbSize == 8) and native code corrupts element 1's cbSize.
                with DynComValue.from_native_struct_array_pointer(arr) as ptr_val:
                    m_ptr.invoke(receiver, [ptr_val])
                assert call_count[0] == 1

                # Call 2 via exclusive pointer MUST fail cbSize validation BEFORE invoking native code.
                with DynComValue.from_native_struct_array_pointer(arr) as ptr_val:
                    with pytest.raises(OSError, match="size field"):
                        m_ptr.invoke(receiver, [ptr_val])
                assert call_count[0] == 1

                # Call 3 via shared buffer input MUST also fail cbSize validation BEFORE invoking native code.
                with (
                    DynComValue.from_native_struct_array(arr) as buf_val,
                    DynComValue.from_u32(2) as cnt_val,
                ):
                    with pytest.raises(OSError, match="size field"):
                        m_buf.invoke(receiver, [buf_val, cnt_val])
                assert call_count[0] == 1
                assert readbuf_count[0] == 0

                # Defense in depth: from_structs(), arr2[i] = corrupted_subview, and
                # single DynComNativeStruct pointer MUST all reject native-corrupted cbSize
                # and release their leases cleanly.
                corrupted = arr[1]
                assert corrupted["cbSize"] == 999
                with pytest.raises(OSError, match="size field"):
                    DynComNativeStructArray.from_structs(desc, [arr[0], corrupted])
                with DynComNativeStructArray(desc, 2) as arr2:
                    with pytest.raises(OSError, match="size field"):
                        arr2[1] = corrupted
                with DynComValue.from_native_struct_pointer(corrupted) as sptr:
                    with pytest.raises(OSError, match="size field"):
                        m_ptr.invoke(receiver, [sptr])
                assert call_count[0] == 1

                # Both failed acquisitions must have released their leases so `arr`
                # can be repaired either via `set()` or writing back exact layout.size().
                corrupted["cbSize"] = 8
                assert arr[1]["cbSize"] == 8
                with DynComNativeStruct(desc) as repaired:
                    with pytest.raises(ValueError, match="sizeOfLayout"):
                        repaired["cbSize"] = 999
                    repaired["val"] = 77
                    arr[1] = repaired
                assert arr[1]["cbSize"] == 8
                assert arr[1]["val"] == 77

    _run_in_thread(worker)
