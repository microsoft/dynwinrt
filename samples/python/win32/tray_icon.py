# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Show a notification area icon and receive Explorer callbacks with asyncio."""

from __future__ import annotations

import argparse
import asyncio
from datetime import datetime, timezone

from dynwinrt.win32 import (
    DynWin32MessageWindow,
    DynWin32Resource,
    HICON,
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

CALLBACK = WM_APP + 1
UPDATE_TOOLTIP = 1
EXIT = 2
EVENTS = {
    NIN_SELECT: "NIN_SELECT",
    NIN_SELECT | NINF_KEY: "NIN_KEYSELECT",
    WM_CONTEXTMENU: "WM_CONTEXTMENU",
    WM_LBUTTONDBLCLK: "WM_LBUTTONDBLCLK",
    WM_LBUTTONUP: "WM_LBUTTONUP",
    WM_RBUTTONUP: "WM_RBUTTONUP",
    NIN_BALLOONSHOW: "NIN_BALLOONSHOW",
    NIN_BALLOONHIDE: "NIN_BALLOONHIDE",
    NIN_BALLOONTIMEOUT: "NIN_BALLOONTIMEOUT",
    NIN_BALLOONUSERCLICK: "NIN_BALLOONUSERCLICK",
}


def load_icon(path: str | None) -> DynWin32Resource[HICON]:
    if path is not None:
        return load_icon_from_file(path)
    stock = load_icon_w(None, f"#{IDI_INFORMATION}")
    if not stock.result:
        raise OSError(f"LoadIconW failed with error {stock.last_error}")
    copied = copy_icon(stock.result)
    if copied.result is None:
        raise OSError(f"CopyIcon failed with error {copied.last_error}")
    return copied.result


async def run(seconds: int, path: str | None) -> None:
    popup = create_popup_menu()
    if popup.result is None:
        raise OSError(f"CreatePopupMenu failed with error {popup.last_error}")
    with popup.result as menu, load_icon(path) as icon, DynWin32MessageWindow() as win:
        for command, label in ((UPDATE_TOOLTIP, "Update tooltip"), (EXIT, "Exit")):
            item = append_menu_w(menu, MENU_ITEM_FLAGS.MF_STRING, command, label)
            if not item.result:
                raise OSError(f"AppendMenuW failed with error {item.last_error}")

        taskbar_created = win.register_window_message("TaskbarCreated")
        win.subscribe(CALLBACK)
        win.subscribe(taskbar_created)
        icon_id = 1
        identity = create_notify_icon_data_w(h_wnd=win.hwnd, u_id=icon_id)
        version = create_notify_icon_data_w(
            h_wnd=win.hwnd, u_id=icon_id, u_version=NOTIFYICON_VERSION_4
        )
        tip = "dynwinrt Python tray sample"

        def add_icon() -> bool:
            data = create_notify_icon_data_w(
                h_wnd=win.hwnd,
                u_id=icon_id,
                u_flags=NIF.NIF_MESSAGE | NIF.NIF_ICON | NIF.NIF_TIP | NIF.NIF_INFO | NIF.NIF_SHOWTIP,
                u_callback_message=CALLBACK,
                h_icon=icon,
                sz_tip=tip,
                sz_info_title="dynwinrt",
                sz_info="Right-click the tray icon to update the tooltip or exit.",
                dw_info_flags=NIIF.NIIF_INFO,
            )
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
                        continue
                    if event.message != CALLBACK or hiword(event.lparam) != icon_id:
                        continue
                    code = loword(event.lparam)
                    x, y = signed_loword(event.wparam), signed_hiword(event.wparam)
                    if code in EVENTS:
                        print(f"{EVENTS[code]} ({x}, {y})")
                    if code == WM_CONTEXTMENU:
                        command = await win.track_popup_menu_async(menu, x, y)
                        if command == EXIT:
                            return
                        if command == UPDATE_TOOLTIP:
                            tip = f"dynwinrt updated at {datetime.now(timezone.utc).isoformat()}"
                            update = create_notify_icon_data_w(
                                h_wnd=win.hwnd, u_id=icon_id, u_flags=NIF.NIF_TIP, sz_tip=tip
                            )
                            if not shell_notify_icon_w(NIM.NIM_MODIFY, update):
                                raise OSError("NIM_MODIFY failed")
                            print("Tooltip updated.")
        except TimeoutError:
            pass
        finally:
            deleted = shell_notify_icon_w(NIM.NIM_DELETE, identity)
            print(f"NIM_DELETE: {deleted}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--seconds", type=int, default=10, help="Display time (0 for a smoke check)")
    parser.add_argument("--icon", help="Path to a private .ico file")
    args = parser.parse_args()
    if args.seconds < 0:
        parser.error("--seconds must be non-negative")
    try:
        asyncio.run(run(args.seconds, args.icon))
    except KeyboardInterrupt:
        pass
