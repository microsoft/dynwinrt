# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Sample-local notification area icon and popup menu for asyncio."""

from __future__ import annotations

import asyncio
from collections.abc import Awaitable, Callable, Iterator, Sequence
from contextlib import contextmanager
from dataclasses import dataclass
from os import PathLike

from dynwinrt.win32 import (
    DynWin32MessageWindow,
    DynWin32Resource,
    DynWin32WindowMessage,
    HICON,
    HMENU,
    HWND,
    hiword,
    load_icon_from_file,
    loword,
    signed_hiword,
    signed_loword,
)
from generated.win32.windows.win32.ui.shell import (
    NIN_BALLOONHIDE,
    NIN_BALLOONSHOW,
    NIN_BALLOONTIMEOUT,
    NIN_BALLOONUSERCLICK,
    NIN_SELECT,
    NINF_KEY,
    NOTIFY_ICON_DATA_FLAGS as NIF,
    NOTIFY_ICON_INFOTIP_FLAGS as NIIF,
    NOTIFY_ICON_MESSAGE as NIM,
    NOTIFYICON_VERSION_4,
    create_notify_icon_data_w,
    shell_notify_icon_w,
)
from generated.win32.windows.win32.ui.windows_and_messaging import (
    IDI_INFORMATION,
    MENU_ITEM_FLAGS,
    WM_APP,
    WM_CONTEXTMENU,
    WM_LBUTTONDBLCLK,
    WM_LBUTTONUP,
    WM_RBUTTONUP,
    append_menu_w,
    copy_icon,
    create_popup_menu,
    load_icon_w,
)

__all__ = ["MenuItem", "TrayIcon"]

CALLBACK = WM_APP + 1
ICON_ID = 1
NIN_KEYSELECT = NIN_SELECT | NINF_KEY
EVENTS = {
    NIN_SELECT: "NIN_SELECT",
    NIN_KEYSELECT: "NIN_KEYSELECT",
    WM_CONTEXTMENU: "WM_CONTEXTMENU",
    WM_LBUTTONDBLCLK: "WM_LBUTTONDBLCLK",
    WM_LBUTTONUP: "WM_LBUTTONUP",
    WM_RBUTTONUP: "WM_RBUTTONUP",
    NIN_BALLOONSHOW: "NIN_BALLOONSHOW",
    NIN_BALLOONHIDE: "NIN_BALLOONHIDE",
    NIN_BALLOONTIMEOUT: "NIN_BALLOONTIMEOUT",
    NIN_BALLOONUSERCLICK: "NIN_BALLOONUSERCLICK",
}


def _load_icon(path: str | PathLike[str] | None) -> DynWin32Resource[HICON]:
    if path is not None:
        return load_icon_from_file(path)
    stock = load_icon_w(None, f"#{IDI_INFORMATION}")
    if not stock.result:
        raise OSError(f"LoadIconW failed with error {stock.last_error}")
    copied = copy_icon(stock.result)
    if copied.result is None:
        raise OSError(f"CopyIcon failed with error {copied.last_error}")
    return copied.result


@dataclass(frozen=True)
class MenuItem:
    label: str
    on_click: Callable[[], Awaitable[None] | None]


@contextmanager
def _create_menu(items: Sequence[MenuItem]) -> Iterator[DynWin32Resource[HMENU]]:
    popup = create_popup_menu()
    if popup.result is None:
        raise OSError(f"CreatePopupMenu failed with error {popup.last_error}")
    with popup.result as menu:
        for command, item in enumerate(items, start=1):
            added = append_menu_w(menu, MENU_ITEM_FLAGS.MF_STRING, command, item.label)
            if not added.result:
                raise OSError(f"AppendMenuW failed with error {added.last_error}")
        yield menu


class TrayIcon:
    def __init__(
        self,
        tooltip: str,
        *,
        icon: str | PathLike[str] | None = None,
        on_click: Callable[[int, int], Awaitable[None] | None] | None = None,
        menu: Sequence[MenuItem] = (),
    ) -> None:
        self._tooltip = tooltip
        self._icon = icon
        self._on_click = on_click
        self._items = tuple(menu)
        self._hwnd: HWND | None = None
        self._stop: asyncio.Future[None] | None = None

    def close(self) -> None:
        if self._stop is not None and not self._stop.done():
            self._stop.set_result(None)

    def set_tooltip(self, tooltip: str) -> None:
        if self._hwnd is not None:
            update = create_notify_icon_data_w(
                h_wnd=self._hwnd, u_id=ICON_ID, u_flags=NIF.NIF_TIP, sz_tip=tooltip
            )
            if not shell_notify_icon_w(NIM.NIM_MODIFY, update):
                raise OSError("NIM_MODIFY failed")
            print("Tooltip updated.")
        self._tooltip = tooltip

    def _add_icon(self, hwnd: HWND, icon: DynWin32Resource[HICON]) -> bool:
        data = create_notify_icon_data_w(
            h_wnd=hwnd,
            u_id=ICON_ID,
            u_flags=NIF.NIF_MESSAGE | NIF.NIF_ICON | NIF.NIF_TIP | NIF.NIF_INFO | NIF.NIF_SHOWTIP,
            u_callback_message=CALLBACK,
            h_icon=icon,
            sz_tip=self._tooltip,
            sz_info_title="dynwinrt",
            sz_info=self._tooltip,
            dw_info_flags=NIIF.NIIF_INFO,
        )
        if not shell_notify_icon_w(NIM.NIM_ADD, data):
            print("NIM_ADD failed. An interactive Explorer taskbar may be unavailable.")
            return False
        version = create_notify_icon_data_w(
            h_wnd=hwnd, u_id=ICON_ID, u_version=NOTIFYICON_VERSION_4
        )
        if not shell_notify_icon_w(NIM.NIM_SETVERSION, version):
            raise OSError("NIM_SETVERSION failed")
        print("Tray icon added (version 4).")
        return True

    async def show(self) -> None:
        if self._stop is not None:
            raise RuntimeError("Tray icon is already showing")
        with (
            _load_icon(self._icon) as icon,
            _create_menu(self._items) as menu,
            DynWin32MessageWindow() as win,
        ):
            taskbar_created = win.register_window_message("TaskbarCreated")
            win.subscribe(CALLBACK)
            win.subscribe(taskbar_created)
            identity = create_notify_icon_data_w(h_wnd=win.hwnd, u_id=ICON_ID)
            self._stop = asyncio.get_running_loop().create_future()
            self._hwnd = win.hwnd
            try:
                if self._add_icon(win.hwnd, icon):
                    await self._listen(win, menu, icon, taskbar_created, self._stop)
            finally:
                self._hwnd = None
                self._stop = None
                deleted = shell_notify_icon_w(NIM.NIM_DELETE, identity)
                print(f"NIM_DELETE: {deleted}")

    async def _listen(
        self,
        win: DynWin32MessageWindow,
        menu: DynWin32Resource[HMENU],
        icon: DynWin32Resource[HICON],
        taskbar_created: int,
        stop: asyncio.Future[None],
    ) -> None:
        message = asyncio.create_task(win.next_message())
        popup: asyncio.Task[int] | None = None
        callbacks: set[asyncio.Future[None]] = set()

        def dispatch(result: Awaitable[None] | None) -> None:
            if result is not None:
                callbacks.add(asyncio.ensure_future(result))

        def active() -> list[
            asyncio.Task[DynWin32WindowMessage] | asyncio.Task[int] | asyncio.Future[None]
        ]:
            return [message, *callbacks] if popup is None else [message, popup, *callbacks]

        # Keep receiving shell broadcasts while a menu or async handler is active.
        try:
            while not stop.done():
                done, _ = await asyncio.wait([stop, *active()], return_when=asyncio.FIRST_COMPLETED)
                for callback in callbacks.intersection(done):
                    callbacks.remove(callback)
                    callback.result()
                if stop.done():
                    break
                if message in done:
                    event = message.result()
                    message = asyncio.create_task(win.next_message())
                    if event.message == taskbar_created:
                        print("TaskbarCreated: restoring tray icon.")
                        if not self._add_icon(win.hwnd, icon):
                            return
                    elif event.message == CALLBACK and hiword(event.lparam) == ICON_ID:
                        code = loword(event.lparam)
                        x, y = signed_loword(event.wparam), signed_hiword(event.wparam)
                        if code in EVENTS:
                            print(f"{EVENTS[code]} ({x}, {y})")
                        # WM_LBUTTONUP can accompany NIN_SELECT for the same click.
                        if code in (NIN_SELECT, NIN_KEYSELECT) and self._on_click is not None:
                            dispatch(self._on_click(x, y))
                        if code == WM_CONTEXTMENU and self._items and popup is None:
                            popup = asyncio.create_task(win.track_popup_menu_async(menu, x, y))
                if popup is not None and popup in done and not stop.done():
                    command = popup.result()
                    popup = None
                    if command:
                        dispatch(self._items[command - 1].on_click())
        finally:
            # Cancellation retires the native popup lease before the menu closes.
            tasks = active()
            for task in tasks:
                task.cancel()
            await asyncio.gather(*tasks, return_exceptions=True)
