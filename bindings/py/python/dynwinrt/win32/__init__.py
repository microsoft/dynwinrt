# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Safe user-facing Flat Win32 runtime surface for ``dynwinrt``.

Safe byte-buffer helpers accept only exact built-in ``bytes``, ``bytearray``,
or nested ``memoryview`` chains backed by exact ``bytes``/``bytearray``.
Writable outputs are staged into owned 8-byte-aligned native buffers during
GIL-released Win32 calls and copied back inside the root ``bytearray`` critical
section. Concurrent Python mutations through sibling ``memoryview`` aliases on
the same ``bytearray`` while a Win32 call is in flight are unsynchronized in
CPython itself (standard CPython ``bytearray``/``memoryview`` semantics) and
must be avoided by callers.
"""

from __future__ import annotations

from enum import StrEnum as _StrEnum
from importlib import import_module as _import_module
from typing import TYPE_CHECKING as _TYPE_CHECKING, Any as _Any

if _TYPE_CHECKING:
    from asyncio import Future as _Future

from .._handles import (
    DPI_AWARENESS_CONTEXT as DPI_AWARENESS_CONTEXT,
    HACCEL as HACCEL,
    HANDLE as HANDLE,
    HBITMAP as HBITMAP,
    HBRUSH as HBRUSH,
    HCERTSTORE as HCERTSTORE,
    HCURSOR as HCURSOR,
    HDC as HDC,
    HDESK as HDESK,
    HDWP as HDWP,
    HENHMETAFILE as HENHMETAFILE,
    HFILE as HFILE,
    HFONT as HFONT,
    HGDIOBJ as HGDIOBJ,
    HGLOBAL as HGLOBAL,
    HHOOK as HHOOK,
    HICON as HICON,
    HIMAGELIST as HIMAGELIST,
    HINSTANCE as HINSTANCE,
    HKEY as HKEY,
    HKL as HKL,
    HLOCAL as HLOCAL,
    HMENU as HMENU,
    HMETAFILE as HMETAFILE,
    HMODULE as HMODULE,
    HMONITOR as HMONITOR,
    HPALETTE as HPALETTE,
    HPEN as HPEN,
    HRAWINPUT as HRAWINPUT,
    HRGN as HRGN,
    HRSRC as HRSRC,
    HTHEME as HTHEME,
    HWINSTA as HWINSTA,
    HWND as HWND,
    SC_HANDLE as SC_HANDLE,
    SERVICE_STATUS_HANDLE as SERVICE_STATUS_HANDLE,
    SOCKET as SOCKET,
)

_native_win32: _Any = _import_module("dynwinrt.dynwinrt")._win32


async def _await_overlapped(future: _Future[int], retired: _Future[None]) -> int:
    import asyncio

    try:
        return await future
    except asyncio.CancelledError:
        # Cancelling the result requests CancelIoEx and prevents late copy-back.
        # A result already delivered by the relay has released its lease.
        if future.cancelled():
            while not retired.done():
                try:
                    await asyncio.shield(retired)
                except asyncio.CancelledError:
                    continue
        raise


class Win32Subsystem(_StrEnum):
    """Supported safe optional Win32 subsystem identifiers."""

    WINSOCK = "winsock"
    GDI_PLUS = "gdiplus"
    MEDIA_FOUNDATION = "mediaFoundation"


DynWin32 = _native_win32.DynWin32
DynWin32Resource = _native_win32.DynWin32Resource
DynWin32NativeStruct = _native_win32.DynWin32NativeStruct
DynWin32SubsystemContext = _native_win32.DynWin32SubsystemContext
DynWin32OverlappedOperation = _native_win32.DynWin32OverlappedOperation
DynWin32CallError = _native_win32.DynWin32CallError
DynWin32CleanupFailure = _native_win32.DynWin32CleanupFailure
DynWin32Value = _native_win32.DynWin32Value

init_winsock = _native_win32.init_winsock
init_gdi_plus = _native_win32.init_gdi_plus
init_media_foundation = _native_win32.init_media_foundation
require_subsystem = _native_win32.require_subsystem

__all__ = [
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
]
