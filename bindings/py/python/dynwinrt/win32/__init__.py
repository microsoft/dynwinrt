# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Safe user-facing Flat Win32 runtime surface for ``dynwinrt``."""

from __future__ import annotations

from enum import StrEnum as _StrEnum
from importlib import import_module as _import_module
from typing import Any as _Any

_native_win32: _Any = _import_module("dynwinrt.dynwinrt")._win32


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
