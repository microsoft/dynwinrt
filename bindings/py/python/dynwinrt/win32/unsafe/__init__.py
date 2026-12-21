# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Strictly manual unsafe Flat Win32 escape hatch for ``dynwinrt``.

``dynwinrt.win32.unsafe`` isolates operations whose safety relies on
caller-verified native invariants (arbitrary numeric pointers, pointer address
inspection, manual legacy aggregate field adoption, arbitrary unsafe function
binding, and MAPI utility initialization). Safe generated Win32 bindings and
``dynwinrt.win32`` never import this package.
"""

from __future__ import annotations

from importlib import import_module as _import_module
from typing import Any as _Any

from ..abi import (
    DynWin32 as DynWin32,
    DynWin32CallError as DynWin32CallError,
    DynWin32CallResult as DynWin32CallResult,
    DynWin32CleanupFailure as DynWin32CleanupFailure,
    DynWin32Function as DynWin32Function,
    DynWin32NativeStruct as DynWin32NativeStruct,
    DynWin32OverlappedOperation as DynWin32OverlappedOperation,
    DynWin32Resource as DynWin32Resource,
    DynWin32SubsystemContext as DynWin32SubsystemContext,
    DynWin32Value as DynWin32Value,
    Win32Subsystem as Win32Subsystem,
    host_architecture as host_architecture,
    native_struct as native_struct,
    native_struct_value as native_struct_value,
    to_native_struct as to_native_struct,
    validate_aggregate_descriptor as validate_aggregate_descriptor,
)

_native_win32: _Any = _import_module("dynwinrt.dynwinrt")._win32

DynWin32Unsafe = _native_win32.DynWin32Unsafe
DynWin32Callback = _native_win32.DynWin32Callback


def create_callback(parameters, return_type, callback, *, fallback=0):
    """Keep the result alive until all native callers have unregistered and drained."""
    return _native_win32.create_callback(parameters, return_type, callback, fallback)


__all__ = [
    "DynWin32Callback",
    "create_callback",
    "DynWin32Unsafe",
    "Win32Subsystem",
    "DynWin32",
    "DynWin32Function",
    "DynWin32CallResult",
    "DynWin32Resource",
    "DynWin32NativeStruct",
    "DynWin32SubsystemContext",
    "DynWin32OverlappedOperation",
    "DynWin32CallError",
    "DynWin32CleanupFailure",
    "DynWin32Value",
    "native_struct",
    "native_struct_value",
    "to_native_struct",
    "validate_aggregate_descriptor",
    "host_architecture",
]
