# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

import asyncio
import os
import sys
from collections.abc import Generator, Mapping, Sequence
from enum import IntEnum, StrEnum
from types import TracebackType
from typing import Any, Generic, Literal, NamedTuple, SupportsIndex, TypeAlias, final
from typing_extensions import TypeVar as _DefaultTypeVar
from uuid import UUID

from dynwinrt import DynWinRTValue, WinGUID
from dynwinrt._handles import (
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
from dynwinrt.com.abi import DynComValue

if sys.version_info >= (3, 12):
    from collections.abc import Buffer as _Buffer
else:
    _Buffer: TypeAlias = Any

_HandleT_co = _DefaultTypeVar("_HandleT_co", bound=int, covariant=True, default=int)
_LayoutT_co = _DefaultTypeVar("_LayoutT_co", bound=str, covariant=True, default=str)
_ImmutableBuffer: TypeAlias = bytes | memoryview
_WritableBuffer: TypeAlias = bytearray | memoryview
_GuidLike: TypeAlias = WinGUID | UUID | str
_DescriptorLike: TypeAlias = str | Mapping[str, Any]
_FieldKey: TypeAlias = str | SupportsIndex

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
    "DynWin32MessageWindow",
    "DynWin32WindowMessage",
    "loword",
    "hiword",
    "signed_loword",
    "signed_hiword",
    "load_icon_from_file",
    "read_clipboard_text",
    "DpapiScope",
    "protect_data",
    "unprotect_data",
    "write_clipboard_text",
    "clear_clipboard",
    "DynWin32Resource",
    "DynWin32SelectedBitmap",
    "DynWin32BitmapBgra",
    "select_bitmap",
    "read_bitmap_bgra",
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


class DpapiScope(IntEnum):
    CURRENT_USER = 0
    LOCAL_MACHINE = 4

def protect_data(
    data: bytes | bytearray | memoryview,
    *,
    entropy: bytes | bytearray | memoryview | None = None,
    description: str | None = None,
    scope: DpapiScope = DpapiScope.CURRENT_USER,
) -> bytes: ...
def unprotect_data(
    data: bytes | bytearray | memoryview,
    *,
    entropy: bytes | bytearray | memoryview | None = None,
) -> tuple[bytes, str | None]: ...

class Win32Subsystem(StrEnum):
    WINSOCK = "winsock"
    GDI_PLUS = "gdiplus"
    MEDIA_FOUNDATION = "mediaFoundation"


@final
class DynWin32Resource(Generic[_HandleT_co]):
    @property
    def value(self) -> _HandleT_co: ...
    @property
    def closed(self) -> bool: ...
    @property
    def busy(self) -> bool: ...
    @property
    def active(self) -> bool: ...
    @property
    def cleanup(self) -> str: ...
    def close(self) -> None: ...
    def __bool__(self) -> bool: ...
    def __enter__(self) -> DynWin32Resource[_HandleT_co]: ...
    def __exit__(
        self,
        _exc_type: type[BaseException] | None,
        exc_value: BaseException | None,
        _traceback: TracebackType | None,
    ) -> bool: ...
    def __repr__(self) -> str: ...


@final
class DynWin32SelectedBitmap:
    @property
    def restored(self) -> bool: ...
    def restore(self) -> None: ...
    def close(self) -> None: ...
    def __enter__(self) -> DynWin32SelectedBitmap: ...
    def __exit__(
        self,
        _exc_type: type[BaseException] | None,
        exc_value: BaseException | None,
        _traceback: TracebackType | None,
    ) -> bool: ...


@final
class DynWin32BitmapBgra:
    @property
    def width(self) -> int: ...
    @property
    def height(self) -> int: ...
    @property
    def stride(self) -> int: ...
    @property
    def pixels(self) -> bytes: ...


@final
class DynWin32NativeStruct(Generic[_LayoutT_co]):
    def __new__(
        cls,
        descriptor: _DescriptorLike,
        data: _Buffer | None = ...,
    ) -> DynWin32NativeStruct[Any]: ...
    @property
    def name(self) -> str: ...
    @property
    def descriptor(self) -> str: ...
    @property
    def byte_size(self) -> int: ...
    @property
    def alignment(self) -> int: ...
    @property
    def contains_pointers(self) -> bool: ...
    @property
    def active_buffer_exports(self) -> int: ...
    @property
    def field_names(self) -> tuple[str, ...]: ...
    def field_index(self, name: str) -> int: ...
    def get_field(self, field: _FieldKey) -> Any: ...
    def get_nested_view(self, field: _FieldKey) -> DynWin32NativeStruct[Any]: ...
    def set_field(self, field: _FieldKey, value: Any) -> None: ...
    def set_bool32_field(self, field: _FieldKey, value: bool) -> None: ...
    def set_pointer_field(
        self,
        field: _FieldKey,
        pointer: DynWin32Value | None,
    ) -> None: ...
    def set_handle_field(
        self,
        field: _FieldKey,
        value: SupportsIndex | DynWin32Resource[Any] | None,
        cleanup: str | None = ...,
        nullable: bool = ...,
    ) -> None: ...
    def set_counted_buffer_field(
        self,
        pointer_field: _FieldKey,
        length_field: _FieldKey,
        data: _ImmutableBuffer | None,
        nullable: bool = ...,
    ) -> None: ...
    def get_result_u32(self, field: _FieldKey) -> int: ...
    def take_result_resource(
        self,
        field: _FieldKey,
        cleanup: str,
    ) -> DynWin32Resource[Any] | None: ...
    def take_result_bytes(
        self,
        pointer_field: _FieldKey,
        length_field: _FieldKey,
        cleanup: str,
    ) -> bytes | None: ...
    def prepare_call(self) -> None: ...
    def read_utf16_field(self, field: _FieldKey) -> str: ...
    def write_utf16_field(self, field: _FieldKey, text: str) -> None: ...
    def read_ansi_field(self, field: _FieldKey) -> str: ...
    def write_ansi_field(self, field: _FieldKey, text: str) -> None: ...
    def to_bytes(self) -> bytes: ...
    def clone(self) -> DynWin32NativeStruct[_LayoutT_co]: ...
    def __getitem__(self, field: _FieldKey, /) -> Any: ...
    def __setitem__(self, field: _FieldKey, value: Any, /) -> None: ...
    def __len__(self) -> int: ...
    def __enter__(self) -> DynWin32NativeStruct[_LayoutT_co]: ...
    def __exit__(
        self,
        _exc_type: type[BaseException] | None,
        exc_value: BaseException | None,
        _traceback: TracebackType | None,
    ) -> bool: ...
    if sys.version_info >= (3, 12):
        def __buffer__(self, flags: int, /) -> memoryview: ...
        def __release_buffer__(self, buffer: memoryview, /) -> None: ...
    def __repr__(self) -> str: ...


def loword(value: int) -> int: ...
def hiword(value: int) -> int: ...
def signed_loword(value: int) -> int: ...
def signed_hiword(value: int) -> int: ...
def read_clipboard_text(owner_hwnd: HWND | DynWin32Resource[HWND] | None = None) -> str | None: ...
def write_clipboard_text(text: str, owner_hwnd: HWND | DynWin32Resource[HWND] | None = None) -> None: ...
def clear_clipboard(owner_hwnd: HWND | DynWin32Resource[HWND] | None = None) -> None: ...
def load_icon_from_file(
    path: str | os.PathLike[str], width: int = 0, height: int = 0
) -> DynWin32Resource[HICON]: ...

class DynWin32WindowMessage(NamedTuple):
    hwnd: HWND
    message: int
    wparam: int
    lparam: int

class DynWin32MessageWindow:
    def __init__(self) -> None: ...
    @property
    def hwnd(self) -> HWND: ...
    @property
    def closed(self) -> bool: ...
    def subscribe(self, message_id: int) -> None: ...
    def unsubscribe(self, message_id: int) -> None: ...
    def register_window_message(self, name: str) -> int: ...
    def register_hot_key(self, hotkey_id: int, modifiers: int, vk: int) -> None: ...
    def unregister_hot_key(self, hotkey_id: int) -> None: ...
    def post_message(self, message_id: int, wparam: int = 0, lparam: int = 0) -> None: ...
    def track_popup_menu(
        self, menu: DynWin32Resource[HMENU], x: int, y: int, flags: int = 0
    ) -> int: ...
    async def track_popup_menu_async(
        self, menu: DynWin32Resource[HMENU], x: int, y: int, flags: int = 0
    ) -> int: ...
    def receive(self, timeout_ms: int = 0) -> DynWin32WindowMessage | None: ...
    async def next_message(self) -> DynWin32WindowMessage: ...
    def close(self) -> None: ...
    def __enter__(self) -> DynWin32MessageWindow: ...
    def __exit__(self, exc_type: object, exc_value: object, traceback: object) -> None: ...

@final
class DynWin32SubsystemContext:
    @property
    def subsystem(self) -> str: ...
    @property
    def closed(self) -> bool: ...
    def close(self) -> None: ...
    def __enter__(self) -> DynWin32SubsystemContext: ...
    def __exit__(
        self,
        _exc_type: type[BaseException] | None,
        exc_value: BaseException | None,
        _traceback: TracebackType | None,
    ) -> bool: ...
    def __repr__(self) -> str: ...


@final
class DynWin32OverlappedOperation:
    @property
    def kind(self) -> Literal["read", "write", "connectNamedPipe", "readDirectoryChanges"]: ...
    @property
    def started(self) -> bool: ...
    def cancel(self) -> None: ...
    def wait(self) -> int: ...
    def to_future(
        self,
        *,
        loop: asyncio.AbstractEventLoop | None = ...,
    ) -> asyncio.Future[int]: ...
    def __await__(self) -> Generator[Any, None, int]: ...
    def __repr__(self) -> str: ...


@final
class DynWin32CleanupFailure:
    @property
    def target_kind(self) -> Literal["return", "parameter", "aggregate-field"]: ...
    @property
    def parameter_index(self) -> int | None: ...
    @property
    def field_index(self) -> int | None: ...
    @property
    def error_code(self) -> int: ...
    @property
    def message(self) -> str: ...
    @property
    def resource(self) -> DynWin32Resource: ...
    def __repr__(self) -> str: ...


class DynWin32CallError(OSError):
    def __new__(
        cls,
        message: str = ...,
        *,
        winerror: int | None = ...,
    ) -> DynWin32CallError: ...
    def __init__(
        self,
        message: str = ...,
        *,
        winerror: int | None = ...,
    ) -> None: ...
    @property
    def cleanup_failures(self) -> tuple[DynWin32CleanupFailure, ...]: ...
    def retry_cleanup(self) -> None: ...


@final
class DynWin32Value:
    @property
    def byte_length(self) -> int | None: ...
    def __repr__(self) -> str: ...


@final
class DynWin32:
    @staticmethod
    def select_bitmap(
        dc: DynWin32Resource[HDC], bitmap: DynWin32Resource[HBITMAP]
    ) -> DynWin32SelectedBitmap: ...
    @staticmethod
    def read_bitmap_bgra(
        dc: HDC | DynWin32Resource[HDC], bitmap: DynWin32Resource[HBITMAP]
    ) -> DynWin32BitmapBgra: ...
    @staticmethod
    def enum_windows() -> list[HWND]: ...
    @staticmethod
    def enum_child_windows(parent: HWND | DynWin32Resource[HWND] | None) -> list[HWND]: ...
    @staticmethod
    def enum_thread_windows(thread_id: int) -> list[HWND]: ...
    @staticmethod
    def enum_display_monitors(
        hdc: HDC | DynWin32Resource[HDC] | None, clip: tuple[int, int, int, int] | None
    ) -> list[tuple[HMONITOR, tuple[int, int, int, int]]]: ...
    @staticmethod
    def initialize_winsock() -> DynWin32SubsystemContext: ...
    @staticmethod
    def initialize_gdi_plus() -> DynWin32SubsystemContext: ...
    @staticmethod
    def initialize_media_foundation() -> DynWin32SubsystemContext: ...
    @staticmethod
    def require_subsystem(
        context: DynWin32SubsystemContext,
        subsystem: str,
    ) -> None: ...
    @staticmethod
    def bool8(value: bool) -> DynWin32Value: ...
    @staticmethod
    def bool32(value: bool) -> DynWin32Value: ...
    @staticmethod
    def i8(value: SupportsIndex) -> DynWin32Value: ...
    @staticmethod
    def u8(value: SupportsIndex) -> DynWin32Value: ...
    @staticmethod
    def i16(value: SupportsIndex) -> DynWin32Value: ...
    @staticmethod
    def u16(value: SupportsIndex) -> DynWin32Value: ...
    @staticmethod
    def i32(value: SupportsIndex) -> DynWin32Value: ...
    @staticmethod
    def u32(value: SupportsIndex) -> DynWin32Value: ...
    @staticmethod
    def i64(value: SupportsIndex) -> DynWin32Value: ...
    @staticmethod
    def u64(value: SupportsIndex) -> DynWin32Value: ...
    @staticmethod
    def isize(value: SupportsIndex) -> DynWin32Value: ...
    @staticmethod
    def usize(value: SupportsIndex) -> DynWin32Value: ...
    @staticmethod
    def f32(value: float | int) -> DynWin32Value: ...
    @staticmethod
    def f64(value: float | int) -> DynWin32Value: ...
    @staticmethod
    def handle(
        value: SupportsIndex | DynWin32Resource[Any] | None,
        nullable: bool = ...,
    ) -> DynWin32Value: ...
    @staticmethod
    def resource(
        value: DynWin32Resource[Any],
        cleanup: str,
    ) -> DynWin32Value: ...
    @staticmethod
    def com_object(
        value: DynWinRTValue | DynComValue | None,
        iid: _GuidLike,
        nullable: bool = ...,
        allow_subsystem: bool = ...,
    ) -> DynWin32Value: ...
    @staticmethod
    def null_pointer() -> DynWin32Value: ...
    @staticmethod
    def data_pointer(
        value: _Buffer | None,
        nullable: bool = ...,
        expected_length: SupportsIndex | None = ...,
    ) -> DynWin32Value: ...
    @staticmethod
    def writable_data_pointer(
        value: _WritableBuffer | None,
        nullable: bool = ...,
        expected_length: SupportsIndex | None = ...,
    ) -> DynWin32Value: ...
    @staticmethod
    def aligned_data_pointer(
        value: _Buffer | None,
        alignment: SupportsIndex,
        nullable: bool = ...,
        expected_length: SupportsIndex | None = ...,
    ) -> DynWin32Value: ...
    @staticmethod
    def aligned_writable_data_pointer(
        value: _WritableBuffer | None,
        alignment: SupportsIndex,
        nullable: bool = ...,
        expected_length: SupportsIndex | None = ...,
    ) -> DynWin32Value: ...
    @staticmethod
    def buffer_length(value: _Buffer) -> int: ...
    @staticmethod
    def allocate_buffer(length: SupportsIndex) -> bytearray: ...
    @staticmethod
    def copy_buffer(
        value: _Buffer,
        actual_length: SupportsIndex | None = ...,
    ) -> bytes: ...
    @staticmethod
    def wide_string(
        value: str | _Buffer | None,
        nullable: bool = ...,
    ) -> DynWin32Value: ...
    @staticmethod
    def ansi_string(
        value: str | _Buffer | None,
        nullable: bool = ...,
    ) -> DynWin32Value: ...
    @staticmethod
    def wide_multi_string(
        value: str | Sequence[str] | _Buffer | None,
        nullable: bool = ...,
    ) -> DynWin32Value: ...
    @staticmethod
    def ansi_multi_string(
        value: str | Sequence[str] | _Buffer | None,
        nullable: bool = ...,
    ) -> DynWin32Value: ...
    @staticmethod
    def wide_string_pointer_pointer(
        value: str | _Buffer | None,
        nullable: bool = ...,
    ) -> DynWin32Value: ...
    @staticmethod
    def ansi_string_pointer_pointer(
        value: str | _Buffer | None,
        nullable: bool = ...,
    ) -> DynWin32Value: ...
    @staticmethod
    def begin_connect_named_pipe(
        pipe: DynWin32Resource[Any],
    ) -> DynWin32OverlappedOperation: ...
    @staticmethod
    def begin_read_directory_changes(
        directory: DynWin32Resource[Any],
        buffer: _WritableBuffer,
        watch_subtree: bool,
        notify_filter: SupportsIndex,
    ) -> DynWin32OverlappedOperation: ...
    @staticmethod
    def begin_read_file(
        file: DynWin32Resource[Any],
        buffer: _WritableBuffer,
        offset: SupportsIndex | None = ...,
    ) -> DynWin32OverlappedOperation: ...
    @staticmethod
    def begin_write_file(
        file: DynWin32Resource[Any],
        buffer: _Buffer,
        offset: SupportsIndex | None = ...,
    ) -> DynWin32OverlappedOperation: ...
    @staticmethod
    def to_int(value: DynWin32Value) -> int: ...
    @staticmethod
    def to_float(value: DynWin32Value) -> float: ...
    @staticmethod
    def to_bool(value: DynWin32Value) -> bool: ...
    @staticmethod
    def to_string_value(value: DynWin32Value) -> str | None: ...
    @staticmethod
    def to_com_object(value: DynWin32Value) -> DynComValue | None: ...
    @staticmethod
    def to_resource(value: DynWin32Value) -> DynWin32Resource[Any] | None: ...
    @staticmethod
    def to_resource_or_handle(
        value: DynWin32Value,
    ) -> DynWin32Resource[Any] | int | None: ...
    @staticmethod
    def is_unavailable(value: DynWin32Value) -> bool: ...


select_bitmap = DynWin32.select_bitmap
read_bitmap_bgra = DynWin32.read_bitmap_bgra

def init_winsock() -> DynWin32SubsystemContext: ...
def init_gdi_plus() -> DynWin32SubsystemContext: ...
def init_media_foundation() -> DynWin32SubsystemContext: ...
def require_subsystem(
    context: DynWin32SubsystemContext,
    subsystem: str,
) -> None: ...
