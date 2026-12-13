# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Safe generated-codegen ABI plumbing for Flat Win32 bindings.

Generated Python Win32 bindings import ONLY ``dynwinrt.win32`` and
``dynwinrt.win32.abi`` and never import ``dynwinrt.win32.unsafe``.
"""

from __future__ import annotations

from importlib import import_module as _import_module
from typing import Any as _Any

from .. import (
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
    DynWin32 as DynWin32,
    DynWin32CallError as DynWin32CallError,
    DynWin32CleanupFailure as DynWin32CleanupFailure,
    DynWin32NativeStruct as DynWin32NativeStruct,
    DynWin32OverlappedOperation as DynWin32OverlappedOperation,
    DynWin32Resource as DynWin32Resource,
    DynWin32SubsystemContext as DynWin32SubsystemContext,
    DynWin32Value as DynWin32Value,
    Win32Subsystem as Win32Subsystem,
    init_gdi_plus as init_gdi_plus,
    init_media_foundation as init_media_foundation,
    init_winsock as init_winsock,
    require_subsystem as require_subsystem,
)

_native_win32: _Any = _import_module("dynwinrt.dynwinrt")._win32

DynWin32Function = _native_win32.DynWin32Function
DynWin32CallResult = _native_win32.DynWin32CallResult

bind = _native_win32.bind
assert_native_struct_layout = _native_win32.assert_native_struct_layout
native_struct = _native_win32.native_struct
native_struct_value = _native_win32.native_struct_value
to_native_struct = _native_win32.to_native_struct
validate_aggregate_descriptor = _native_win32.validate_aggregate_descriptor
host_architecture = _native_win32.host_architecture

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
    "DynWin32Function",
    "DynWin32CallResult",
    "bind",
    "assert_native_struct_layout",
    "native_struct",
    "native_struct_value",
    "to_native_struct",
    "validate_aggregate_descriptor",
    "host_architecture",
]
