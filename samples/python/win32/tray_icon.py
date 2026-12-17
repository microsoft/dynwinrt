# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Show a notification area icon and receive Explorer callbacks with asyncio."""

import argparse
import asyncio

from dynwinrt.win32 import DynWin32MessageWindow
from generated.win32.windows.win32.ui.shell import (
    NIN_BALLOONHIDE,
    NIN_BALLOONSHOW,
    NIN_BALLOONTIMEOUT,
    NIN_BALLOONUSERCLICK,
    NIN_SELECT,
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
    destroy_menu,
    load_icon_w,
)

CALLBACK = WM_APP + 1
NIF_MESSAGE, NIF_ICON, NIF_TIP, NIF_INFO, NIF_SHOWTIP = 1, 2, 4, 0x10, 0x80
NIIF_INFO = 1
EVENTS = {
    NIN_SELECT: "NIN_SELECT",
    NIN_SELECT | 1: "NIN_KEYSELECT",
    WM_CONTEXTMENU: "WM_CONTEXTMENU",
    WM_LBUTTONDBLCLK: "WM_LBUTTONDBLCLK",
    WM_LBUTTONUP: "WM_LBUTTONUP",
    WM_RBUTTONUP: "WM_RBUTTONUP",
    NIN_BALLOONSHOW: "NIN_BALLOONSHOW",
    NIN_BALLOONHIDE: "NIN_BALLOONHIDE",
    NIN_BALLOONTIMEOUT: "NIN_BALLOONTIMEOUT",
    NIN_BALLOONUSERCLICK: "NIN_BALLOONUSERCLICK",
}


def demo_popup_menu() -> None:
    # TrackPopupMenu needs an owner window on the calling thread, not the helper's HWND.
    menu = create_popup_menu()
    if menu.result is None:
        raise OSError(f"CreatePopupMenu failed with error {menu.last_error}")
    try:
        item = append_menu_w(menu.result, MENU_ITEM_FLAGS.MF_STRING, 1, "Exit")
        if not item.result:
            raise OSError(f"AppendMenuW failed with error {item.last_error}")
    finally:
        destroyed = destroy_menu(menu.result)
        if not destroyed.result:
            raise OSError(f"DestroyMenu failed with error {destroyed.last_error}")


def signed_word(value: int) -> int:
    return ((value + 0x8000) & 0xFFFF) - 0x8000


async def run(seconds: int) -> None:
    with DynWin32MessageWindow() as win:
        taskbar_created = win.register_window_message("TaskbarCreated")
        win.subscribe(CALLBACK)
        win.subscribe(taskbar_created)
        demo_popup_menu()
        stock = load_icon_w(None, f"#{IDI_INFORMATION}")
        if not stock.result:
            raise OSError(f"LoadIconW failed with error {stock.last_error}")
        copied = copy_icon(stock.result)
        if copied.result is None:
            raise OSError(f"CopyIcon failed with error {copied.last_error}")
        with copied.result as icon:
            identity = dict(h_wnd=win.hwnd, u_id=1)
            data = create_notify_icon_data_w(
                **identity,
                u_flags=NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_INFO | NIF_SHOWTIP,
                u_callback_message=CALLBACK,
                h_icon=icon,
                sz_tip="dynwinrt Python tray sample",
                sz_info_title="dynwinrt",
                sz_info="Click the tray icon to see events in the console.",
                dw_info_flags=NIIF_INFO,
            )
            version = create_notify_icon_data_w(**identity, u_version=NOTIFYICON_VERSION_4)

            def add_icon() -> bool:
                if not shell_notify_icon_w(NIM.NIM_ADD, data):
                    print("NIM_ADD failed. An interactive Explorer taskbar may be unavailable.")
                    return False
                if not shell_notify_icon_w(NIM.NIM_SETVERSION, version):
                    raise OSError("NIM_SETVERSION failed")
                print("Tray icon added (version 4).")
                return True

            try:
                if not add_icon() or seconds == 0:
                    return
                async with asyncio.timeout(seconds):
                    while True:
                        event = await win.next_message()
                        if event.message == taskbar_created:
                            print("TaskbarCreated: restoring tray icon.")
                            if not add_icon():
                                return
                        elif event.message == CALLBACK:
                            # Version 4 packs the event and icon ID in lParam.
                            name = EVENTS.get(event.lparam & 0xFFFF)
                            icon_id = (event.lparam >> 16) & 0xFFFF
                            if name and icon_id == identity["u_id"]:
                                x = signed_word(event.wparam)
                                y = signed_word(event.wparam >> 16)
                                print(f"{name} ({x}, {y})")
            except TimeoutError:
                pass
            finally:
                deleted = shell_notify_icon_w(NIM.NIM_DELETE, create_notify_icon_data_w(**identity))
                print(f"NIM_DELETE: {deleted}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--seconds", type=int, default=10, help="Display time (0 for a smoke check)")
    args = parser.parse_args()
    if args.seconds < 0:
        parser.error("--seconds must be non-negative")
    try:
        asyncio.run(run(args.seconds))
    except KeyboardInterrupt:
        pass
