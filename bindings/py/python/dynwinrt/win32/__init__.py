# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Safe user-facing Flat Win32 runtime surface for ``dynwinrt``.

Safe byte-buffer helpers accept only exact built-in ``bytes``, ``bytearray``,
or nested ``memoryview`` chains backed by exact ``bytes``/``bytearray``.
Writable outputs are staged into owned 8-byte-aligned native buffers during
GIL-released Win32 calls and copied back inside the root ``bytearray`` critical
section. Concurrent Python mutations through sibling ``memoryview`` aliases on
the same ``bytearray`` while a Win32 call is in flight are unsynchronized in
CPython itself (standard CPython ``bytearray``/``memoryview`` semantics) and
must be avoided by callers.
"""

from __future__ import annotations

import os as _os
from enum import IntEnum as _IntEnum, StrEnum as _StrEnum
from importlib import import_module as _import_module
from typing import TYPE_CHECKING as _TYPE_CHECKING, Any as _Any, NamedTuple as _NamedTuple

if _TYPE_CHECKING:
    from asyncio import Future as _Future

from .._handles import (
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

_native_win32: _Any = _import_module("dynwinrt.dynwinrt")._win32


def _message_int(value: int) -> int:
    if isinstance(value, bool) or not isinstance(value, int):
        raise TypeError("expected a non-boolean integer")
    return int.__index__(value)


def loword(value: int) -> int:
    return _message_int(value) & 0xFFFF


def hiword(value: int) -> int:
    return (_message_int(value) >> 16) & 0xFFFF


def signed_loword(value: int) -> int:
    return (loword(value) ^ 0x8000) - 0x8000


def signed_hiword(value: int) -> int:
    return (hiword(value) ^ 0x8000) - 0x8000


def load_icon_from_file(
    path: str | _os.PathLike[str], width: int = 0, height: int = 0
) -> DynWin32Resource[HICON]:
    """Load a private icon from an .ico file; close it with a context manager."""
    filename = _os.fspath(path)
    if not isinstance(filename, str):
        raise TypeError("expected a text path")
    return _native_win32.load_icon_from_file(filename, width, height)


async def _await_overlapped(future: _Future[int], retired: _Future[None], retirement: _Any) -> int:
    import asyncio

    try:
        return await future
    except asyncio.CancelledError:
        # Cancelling the result requests CancelIoEx and prevents late copy-back.
        # A result already delivered by the relay has released its lease.
        if future.cancelled():
            while not retirement.is_retired():
                try:
                    if retired.done():
                        # Shutdown disabled Python delivery. Only the native
                        # relay can confirm release of this operation's lease.
                        await asyncio.sleep(0.005)
                    else:
                        await asyncio.shield(retired)
                except asyncio.CancelledError:
                    continue
        raise


class DynWin32WindowMessage(_NamedTuple):
    hwnd: HWND
    message: int
    wparam: int
    lparam: int


class DynWin32MessageWindow:
    """Hidden top-level window. The HWND is borrowed until close."""

    def __init__(self) -> None:
        self._window = _native_win32.MessageWindow()

    @property
    def hwnd(self) -> HWND:
        return HWND(self._window.hwnd)

    @property
    def closed(self) -> bool:
        return self._window.closed

    def subscribe(self, message_id: int) -> None:
        self._window.subscribe(message_id)

    def unsubscribe(self, message_id: int) -> None:
        self._window.unsubscribe(message_id)

    def register_window_message(self, name: str) -> int:
        return self._window.register_window_message(name)

    def register_hot_key(self, hotkey_id: int, modifiers: int, vk: int) -> None:
        self._window.register_hot_key(hotkey_id, modifiers, vk)

    def unregister_hot_key(self, hotkey_id: int) -> None:
        self._window.unregister_hot_key(hotkey_id)

    def post_message(self, message_id: int, wparam: int = 0, lparam: int = 0) -> None:
        self._window.post_message(message_id, wparam, lparam)

    def track_popup_menu(
        self, menu: DynWin32Resource[HMENU], x: int, y: int, flags: int = 0
    ) -> int:
        """Wait without the GIL for a command ID, or zero on dismissal."""
        return self._window.track_popup_menu(menu, x, y, flags).wait()

    async def track_popup_menu_async(
        self, menu: DynWin32Resource[HMENU], x: int, y: int, flags: int = 0
    ) -> int:
        """Track a menu at screen coordinates, releasing its lease before cancellation returns."""
        import asyncio

        request = self._window.track_popup_menu(menu, x, y, flags)
        try:
            while (command := request.try_wait()) is None:
                await asyncio.sleep(0.01)
            return command
        except asyncio.CancelledError:
            request.cancel()
            # Only the pump's reply or disconnect confirms lease retirement,
            # even if the host cancels the task again during shutdown.
            try:
                while request.try_wait() is None:
                    try:
                        await asyncio.sleep(0.01)
                    except asyncio.CancelledError:
                        continue
            except ValueError:
                pass  # The pump disconnected before replying.
            raise

    def receive(self, timeout_ms: int = 0) -> DynWin32WindowMessage | None:
        """Wait up to timeout_ms without the GIL, returning None on timeout."""
        record = self._window.receive(timeout_ms)
        return None if record is None else DynWin32WindowMessage(*record)

    async def next_message(self) -> DynWin32WindowMessage:
        """Wait without leaving a consuming worker behind on cancellation."""
        import asyncio

        while (record := self.receive()) is None:
            await asyncio.sleep(0.01)
        return record

    def close(self) -> None:
        self._window.close()

    def __enter__(self) -> DynWin32MessageWindow:
        if self.closed:
            raise ValueError("message window is closed")
        return self

    def __exit__(self, exc_type: object, exc_value: object, traceback: object) -> None:
        self.close()


class DpapiScope(_IntEnum):
    CURRENT_USER = 0
    LOCAL_MACHINE = 4


def protect_data(
    data: bytes | bytearray | memoryview,
    *,
    entropy: bytes | bytearray | memoryview | None = None,
    description: str | None = None,
    scope: DpapiScope = DpapiScope.CURRENT_USER,
) -> bytes:
    if not isinstance(scope, DpapiScope):
        raise TypeError("scope must be a DpapiScope")
    return _native_win32.protect_data(data, scope is DpapiScope.LOCAL_MACHINE, entropy, description)


def unprotect_data(
    data: bytes | bytearray | memoryview,
    *,
    entropy: bytes | bytearray | memoryview | None = None,
) -> tuple[bytes, str | None]:
    return _native_win32.unprotect_data(data, entropy)


class Win32Subsystem(_StrEnum):
    """Supported safe optional Win32 subsystem identifiers."""

    WINSOCK = "winsock"
    GDI_PLUS = "gdiplus"
    MEDIA_FOUNDATION = "mediaFoundation"


DynWin32 = _native_win32.DynWin32
DynWin32Resource = _native_win32.DynWin32Resource
DynWin32SelectedBitmap = _native_win32.DynWin32SelectedBitmap
DynWin32BitmapBgra = _native_win32.DynWin32BitmapBgra
DynWin32NativeStruct = _native_win32.DynWin32NativeStruct
DynWin32SubsystemContext = _native_win32.DynWin32SubsystemContext
DynWin32OverlappedOperation = _native_win32.DynWin32OverlappedOperation
DynWin32CallError = _native_win32.DynWin32CallError
DynWin32CleanupFailure = _native_win32.DynWin32CleanupFailure
DynWin32Value = _native_win32.DynWin32Value

read_clipboard_text = _native_win32.read_clipboard_text
select_bitmap = DynWin32.select_bitmap
read_bitmap_bgra = DynWin32.read_bitmap_bgra
write_clipboard_text = _native_win32.write_clipboard_text
clear_clipboard = _native_win32.clear_clipboard
init_winsock = _native_win32.init_winsock
init_gdi_plus = _native_win32.init_gdi_plus
init_media_foundation = _native_win32.init_media_foundation
require_subsystem = _native_win32.require_subsystem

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
