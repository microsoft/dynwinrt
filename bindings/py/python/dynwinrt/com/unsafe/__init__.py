# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Tier 2a Semantic Unsafe Classic COM runtime surface for ``dynwinrt``."""

from __future__ import annotations

from importlib import import_module as _import_module
from typing import Any as _Any

from .. import (
    CLSCTX_ALL as CLSCTX_ALL,
    CLSCTX_INPROC_HANDLER as CLSCTX_INPROC_HANDLER,
    CLSCTX_INPROC_SERVER as CLSCTX_INPROC_SERVER,
    CLSCTX_LOCAL_SERVER as CLSCTX_LOCAL_SERVER,
    CLSCTX_REMOTE_SERVER as CLSCTX_REMOTE_SERVER,
    COINIT_APARTMENTTHREADED as COINIT_APARTMENTTHREADED,
    COINIT_MULTITHREADED as COINIT_MULTITHREADED,
    ComApartment as ComApartment,
    DynComAllocation as DynComAllocation,
    DynComAudioFormat as DynComAudioFormat,
    DynComBitmapCopy as DynComBitmapCopy,
    DynComCapturePacketCopy as DynComCapturePacketCopy,
    DynComDispatchInvokeResult as DynComDispatchInvokeResult,
    DynComDispatchParams as DynComDispatchParams,
    DynComExcepInfo as DynComExcepInfo,
    DynComFormatEtc as DynComFormatEtc,
    DynComNativeStruct as DynComNativeStruct,
    DynComNativeStructArray as DynComNativeStructArray,
    DynComNativeUnion as DynComNativeUnion,
    DynComOwnedHandle as DynComOwnedHandle,
    DynComPropVariant as DynComPropVariant,
    DynComSafeArray as DynComSafeArray,
    DynComSafeArrayBound as DynComSafeArrayBound,
    DynComSinkHandle as DynComSinkHandle,
    DynComStatStg as DynComStatStg,
    DynComStgMedium as DynComStgMedium,
    DynComVariant as DynComVariant,
    activate_audio_interface_async as activate_audio_interface_async,
    from_capsule as from_capsule,
    from_winrt as from_winrt,
    initialize_com as initialize_com,
    project_as as project_as,
    to_capsule as to_capsule,
    to_winrt as to_winrt,
    uninitialize_com as uninitialize_com,
)
from .._projection import (
    projection_iid as projection_iid,
    register_projection as register_projection,
)

_native_com: _Any = _import_module("dynwinrt.dynwinrt")._com

co_create_instance = _native_com.co_create_instance
co_get_class_object = _native_com.co_get_class_object
co_get_malloc = _native_com.co_get_malloc
create_error_info = _native_com.create_error_info
get_error_info = _native_com.get_error_info
set_error_info = _native_com.set_error_info
adopt_owned_handle = _native_com.adopt_owned_handle
malloc_alloc = _native_com.malloc_alloc
malloc_get_size = _native_com.malloc_get_size
malloc_realloc = _native_com.malloc_realloc
create_sink_handle = _native_com.create_sink_handle
create_object_handle = _native_com.create_object_handle
copy_callback_wide_string = _native_com.copy_callback_wide_string
copy_callback_ansi_string = _native_com.copy_callback_ansi_string
copy_callback_guid = _native_com.copy_callback_guid
copy_callback_bstr = _native_com.copy_callback_bstr

DynComType = _native_com.DynComType
DynComMethodSig = _native_com.DynComMethodSig
DynComInterface = _native_com.DynComInterface
DynComMethodHandle = _native_com.DynComMethodHandle
DynComValue = _native_com.DynComValue
DynComBorrowedCopyPlan = _native_com.DynComBorrowedCopyPlan
DynComAsync = _native_com.DynComAsync

__all__ = [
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
    "co_create_instance",
    "co_get_class_object",
    "co_get_malloc",
    "create_error_info",
    "get_error_info",
    "set_error_info",
    "adopt_owned_handle",
    "malloc_alloc",
    "malloc_get_size",
    "malloc_realloc",
    "create_sink_handle",
    "create_object_handle",
    "copy_callback_wide_string",
    "copy_callback_ansi_string",
    "copy_callback_guid",
    "copy_callback_bstr",
    "DynComType",
    "DynComMethodSig",
    "DynComInterface",
    "DynComMethodHandle",
    "DynComValue",
    "DynComBorrowedCopyPlan",
    "DynComAsync",
    "register_projection",
    "projection_iid",
    "project_as",
    "to_capsule",
    "from_capsule",
    "from_winrt",
    "to_winrt",
]
