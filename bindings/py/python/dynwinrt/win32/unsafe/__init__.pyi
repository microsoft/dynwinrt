# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

import sys
from collections.abc import Mapping
from typing import Any, SupportsIndex, TypeAlias, final

from dynwinrt.win32.abi import (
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

if sys.version_info >= (3, 12):
    from collections.abc import Buffer as _Buffer
else:
    _Buffer: TypeAlias = Any

_DescriptorLike: TypeAlias = str | Mapping[str, Any]
_FunctionSpecLike: TypeAlias = Mapping[str, Any]

__all__ = [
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


@final
class DynWin32Unsafe:
    @staticmethod
    def bind_unsafe(spec: _FunctionSpecLike) -> DynWin32Function: ...
    @staticmethod
    def raw_pointer(value: SupportsIndex | _Buffer | None) -> DynWin32Value: ...
    @staticmethod
    def pointer_address(value: DynWin32Value) -> int: ...
    @staticmethod
    def mark_legacy(
        value: DynWin32NativeStruct[Any],
        descriptor: _DescriptorLike,
        succeeded: bool,
    ) -> None: ...
    @staticmethod
    def initialize_mapi_utilities() -> DynWin32SubsystemContext: ...
