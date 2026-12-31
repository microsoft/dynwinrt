# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

from collections.abc import Mapping, Sequence
from typing import Any, Literal, TypeAlias, final

from dynwinrt.win32 import (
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

_DescriptorLike: TypeAlias = str | Mapping[str, Any]
_FunctionSpecLike: TypeAlias = Mapping[str, Any]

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


@final
class DynWin32CallResult:
    @property
    def return_value(self) -> DynWin32Value | None: ...
    @property
    def outputs(self) -> tuple[DynWin32Value, ...]: ...
    @property
    def last_error(self) -> int | None: ...
    @property
    def succeeded(self) -> bool: ...
    def __repr__(self) -> str: ...


@final
class DynWin32Function:
    @staticmethod
    def bind(spec: _FunctionSpecLike) -> DynWin32Function: ...
    @property
    def dll(self) -> str: ...
    @property
    def entry_point(self) -> str: ...
    def invoke(
        self,
        args: Sequence[DynWin32Value] | None = ...,
    ) -> DynWin32CallResult: ...
    def invoke_u32(
        self,
        args: Sequence[DynWin32Value] | None = ...,
    ) -> int: ...
    def invoke_i32(
        self,
        args: Sequence[DynWin32Value] | None = ...,
    ) -> int: ...
    def invoke_wide_int(
        self,
        args: Sequence[DynWin32Value] | None = ...,
    ) -> int: ...
    def invoke_bool32(
        self,
        args: Sequence[DynWin32Value] | None = ...,
    ) -> bool: ...
    def invoke_void(
        self,
        args: Sequence[DynWin32Value] | None = ...,
    ) -> None: ...
    def invoke_with_subsystem(
        self,
        context: DynWin32SubsystemContext,
        subsystem: str,
        args: Sequence[DynWin32Value] | None = ...,
    ) -> DynWin32CallResult: ...
    def __repr__(self) -> str: ...


def bind(spec: _FunctionSpecLike) -> DynWin32Function: ...
def assert_native_struct_layout(
    value: object,
    descriptor: _DescriptorLike,
) -> None: ...
def native_struct(
    value: DynWin32NativeStruct[Any] | None,
    descriptor: _DescriptorLike,
    nullable: bool = ...,
) -> DynWin32Value: ...
def native_struct_value(
    value: DynWin32NativeStruct[Any],
    descriptor: _DescriptorLike,
) -> DynWin32Value: ...
def to_native_struct(
    value: DynWin32Value,
    descriptor: _DescriptorLike,
) -> DynWin32NativeStruct[Any]: ...
def validate_aggregate_descriptor(descriptor: _DescriptorLike) -> str: ...
def host_architecture() -> Literal["x86", "x64", "arm64"]: ...
