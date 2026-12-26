# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Tier 1 Safe Classic COM runtime surface for ``dynwinrt``."""

from __future__ import annotations

from importlib import import_module as _import_module
from typing import Any as _Any

from .._handles import (
    DPI_AWARENESS_CONTEXT as DPI_AWARENESS_CONTEXT,
    HACCEL as HACCEL,
    HANDLE as HANDLE,
    HBITMAP as HBITMAP,
    HBRUSH as HBRUSH,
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
)
from ._projection import project_as as project_as

_native_com: _Any = _import_module("dynwinrt.dynwinrt")._com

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
get_running_object_table = _native_com.get_running_object_table
co_get_object = _native_com.co_get_object
set_proxy_impersonation = _native_com.set_proxy_impersonation

from ._dispatch import DynComDispatch as DynComDispatch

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
    "DynComDispatch",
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
    "set_proxy_impersonation",
    "to_capsule",
    "from_capsule",
    "from_winrt",
    "to_winrt",
    "get_error_info",
    "get_running_object_table",
    "co_get_object",
]
