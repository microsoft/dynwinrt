# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Low-level dynamic Classic COM ABI & codegen plumbing for ``dynwinrt``."""

from __future__ import annotations

from importlib import import_module as _import_module
from typing import Any as _Any

from .._projection import (
    projection_iid as projection_iid,
    register_projection as register_projection,
)

_native_com: _Any = _import_module("dynwinrt.dynwinrt")._com

DynComType = _native_com.DynComType
DynComMethodSig = _native_com.DynComMethodSig
DynComInterface = _native_com.DynComInterface
DynComMethodHandle = _native_com.DynComMethodHandle
DynComValue = _native_com.DynComValue
DynComBorrowedCopyPlan = _native_com.DynComBorrowedCopyPlan
DynComAsync = _native_com.DynComAsync

co_create_instance = _native_com.co_create_instance
co_get_class_object = _native_com.co_get_class_object
co_get_malloc = _native_com.co_get_malloc
create_error_info = _native_com.create_error_info
get_error_info = _native_com.get_error_info
get_running_object_table = _native_com.get_running_object_table
co_get_object = _native_com.co_get_object
set_error_info = _native_com.set_error_info
malloc_alloc = _native_com.malloc_alloc
malloc_get_size = _native_com.malloc_get_size
malloc_realloc = _native_com.malloc_realloc
create_sink_handle = _native_com.create_sink_handle
create_object_handle = _native_com.create_object_handle
copy_callback_wide_string = _native_com.copy_callback_wide_string
copy_callback_ansi_string = _native_com.copy_callback_ansi_string
copy_callback_guid = _native_com.copy_callback_guid
copy_callback_bstr = _native_com.copy_callback_bstr

__all__ = [
    "DynComType",
    "DynComMethodSig",
    "DynComInterface",
    "DynComMethodHandle",
    "DynComValue",
    "DynComBorrowedCopyPlan",
    "DynComAsync",
    "co_create_instance",
    "co_get_class_object",
    "co_get_malloc",
    "create_error_info",
    "get_error_info",
    "get_running_object_table",
    "co_get_object",
    "set_error_info",
    "malloc_alloc",
    "malloc_get_size",
    "malloc_realloc",
    "create_sink_handle",
    "create_object_handle",
    "copy_callback_wide_string",
    "copy_callback_ansi_string",
    "copy_callback_guid",
    "copy_callback_bstr",
    "register_projection",
    "projection_iid",
]
