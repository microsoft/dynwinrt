# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Tier 1 Safe Classic COM runtime surface for ``dynwinrt``."""

from __future__ import annotations

from importlib import import_module as _import_module
from typing import Any as _Any, NewType as _NewType

from ._projection import project_as as project_as

_native_com: _Any = _import_module("dynwinrt.dynwinrt")._com

HANDLE = _NewType("HANDLE", int)
HWND = _NewType("HWND", int)
HACCEL = _NewType("HACCEL", int)
HBITMAP = _NewType("HBITMAP", int)
HBRUSH = _NewType("HBRUSH", int)
HCURSOR = _NewType("HCURSOR", int)
HDC = _NewType("HDC", int)
HDESK = _NewType("HDESK", int)
HDWP = _NewType("HDWP", int)
HENHMETAFILE = _NewType("HENHMETAFILE", int)
HFILE = _NewType("HFILE", int)
HFONT = _NewType("HFONT", int)
HGDIOBJ = _NewType("HGDIOBJ", int)
HGLOBAL = _NewType("HGLOBAL", int)
HHOOK = _NewType("HHOOK", int)
HICON = _NewType("HICON", int)
HIMAGELIST = _NewType("HIMAGELIST", int)
HINSTANCE = _NewType("HINSTANCE", int)
HKEY = _NewType("HKEY", int)
HKL = _NewType("HKL", int)
HLOCAL = _NewType("HLOCAL", int)
HMENU = _NewType("HMENU", int)
HMETAFILE = _NewType("HMETAFILE", int)
HMODULE = _NewType("HMODULE", int)
HMONITOR = _NewType("HMONITOR", int)
HPALETTE = _NewType("HPALETTE", int)
HPEN = _NewType("HPEN", int)
HRAWINPUT = _NewType("HRAWINPUT", int)
HRGN = _NewType("HRGN", int)
HRSRC = _NewType("HRSRC", int)
HTHEME = _NewType("HTHEME", int)
HWINSTA = _NewType("HWINSTA", int)
SC_HANDLE = _NewType("SC_HANDLE", int)
SERVICE_STATUS_HANDLE = _NewType("SERVICE_STATUS_HANDLE", int)
DPI_AWARENESS_CONTEXT = _NewType("DPI_AWARENESS_CONTEXT", int)

COINIT_MULTITHREADED: int = _native_com.COINIT_MULTITHREADED
COINIT_APARTMENTTHREADED: int = _native_com.COINIT_APARTMENTTHREADED
CLSCTX_INPROC_SERVER: int = _native_com.CLSCTX_INPROC_SERVER
CLSCTX_INPROC_HANDLER: int = _native_com.CLSCTX_INPROC_HANDLER
CLSCTX_LOCAL_SERVER: int = _native_com.CLSCTX_LOCAL_SERVER
CLSCTX_REMOTE_SERVER: int = _native_com.CLSCTX_REMOTE_SERVER
CLSCTX_ALL: int = _native_com.CLSCTX_ALL

ComApartment = _native_com.ComApartment
DynComNativeStruct = _native_com.DynComNativeStruct
DynComNativeStructArray = _native_com.DynComNativeStructArray
DynComNativeUnion = _native_com.DynComNativeUnion
DynComOwnedHandle = _native_com.DynComOwnedHandle
DynComAllocation = _native_com.DynComAllocation
DynComVariant = _native_com.DynComVariant
DynComSafeArrayBound = _native_com.DynComSafeArrayBound
DynComSafeArray = _native_com.DynComSafeArray
DynComPropVariant = _native_com.DynComPropVariant
DynComDispatchParams = _native_com.DynComDispatchParams
DynComExcepInfo = _native_com.DynComExcepInfo
DynComDispatchInvokeResult = _native_com.DynComDispatchInvokeResult
DynComStatStg = _native_com.DynComStatStg
DynComFormatEtc = _native_com.DynComFormatEtc
DynComStgMedium = _native_com.DynComStgMedium
DynComAudioFormat = _native_com.DynComAudioFormat
DynComCapturePacketCopy = _native_com.DynComCapturePacketCopy
DynComBitmapCopy = _native_com.DynComBitmapCopy
DynComSinkHandle = _native_com.DynComSinkHandle
initialize_com = _native_com.initialize_com
uninitialize_com = _native_com.uninitialize_com
activate_audio_interface_async = _native_com.activate_audio_interface_async
to_capsule = _native_com.to_capsule
from_capsule = _native_com.from_capsule
from_winrt = _native_com.from_winrt
to_winrt = _native_com.to_winrt
get_error_info = _native_com.get_error_info

__all__ = [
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
    "COINIT_MULTITHREADED",
    "COINIT_APARTMENTTHREADED",
    "CLSCTX_INPROC_SERVER",
    "CLSCTX_INPROC_HANDLER",
    "CLSCTX_LOCAL_SERVER",
    "CLSCTX_REMOTE_SERVER",
    "CLSCTX_ALL",
    "ComApartment",
    "DynComNativeStruct",
    "DynComNativeStructArray",
    "DynComNativeUnion",
    "DynComOwnedHandle",
    "DynComAllocation",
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
    "initialize_com",
    "uninitialize_com",
    "activate_audio_interface_async",
    "project_as",
    "to_capsule",
    "from_capsule",
    "from_winrt",
    "to_winrt",
    "get_error_info",
]
