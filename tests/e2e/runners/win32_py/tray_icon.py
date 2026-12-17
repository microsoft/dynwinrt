# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Exercise the notification area without requiring an interactive desktop."""

import asyncio
import ctypes
from ctypes import wintypes
from pathlib import Path
from tempfile import TemporaryDirectory
from time import monotonic
from uuid import UUID

from _helpers import setup_generated_imports

setup_generated_imports()

from dynwinrt.win32 import (
    DynWin32CallError, DynWin32MessageWindow, hiword, load_icon_from_file, loword,
    signed_hiword, signed_loword,
)
from win32.windows.win32.ui.shell import (
    NOTIFY_ICON_DATA_FLAGS as NIF,
    NOTIFY_ICON_INFOTIP_FLAGS as NIIF,
    NOTIFY_ICON_STATE as NIS,
    NOTIFY_ICON_MESSAGE as NIM,
    NOTIFYICON_VERSION_4,
    create_notify_icon_data_w,
    shell_notify_icon_w,
)
from win32.windows.win32.ui.windows_and_messaging import (
    IDI_APPLICATION,
    append_menu_w,
    copy_icon,
    create_popup_menu,
    create_window_ex_w,
    destroy_menu,
    destroy_window,
    find_window_w,
    is_menu,
    load_icon_w,
    set_menu,
)


class NotifyIconDataW(ctypes.Structure):
    _fields_ = [
        ("cbSize", wintypes.DWORD),
        ("hWnd", wintypes.HWND),
        ("uID", wintypes.UINT),
        ("uFlags", wintypes.UINT),
        ("uCallbackMessage", wintypes.UINT),
        ("hIcon", wintypes.HICON),
        ("szTip", wintypes.WCHAR * 128),
        ("dwState", wintypes.DWORD),
        ("dwStateMask", wintypes.DWORD),
        ("szInfo", wintypes.WCHAR * 256),
        ("uVersion", wintypes.UINT),
        ("szInfoTitle", wintypes.WCHAR * 64),
        ("dwInfoFlags", wintypes.DWORD),
        ("guidItem", wintypes.DWORD * 4),
        ("hBalloonIcon", wintypes.HICON),
    ]


def probe_tray(hwnd):
    # Check Explorer independently of the generated layout and dispatch path.
    notify = ctypes.WinDLL("shell32", use_last_error=True).Shell_NotifyIconW
    notify.argtypes = [wintypes.DWORD, ctypes.POINTER(NotifyIconDataW)]
    notify.restype = wintypes.BOOL
    size = ctypes.sizeof(NotifyIconDataW)
    assert size == (976 if ctypes.sizeof(ctypes.c_void_p) == 8 else 956)
    data = NotifyIconDataW(cbSize=size, hWnd=hwnd, uID=2, uFlags=4, szTip="probe")
    ctypes.set_last_error(0)
    probe_ok = bool(notify(0, ctypes.byref(data)))
    error = ctypes.get_last_error()
    if probe_ok and not notify(2, ctypes.byref(data)):
        raise ctypes.WinError(ctypes.get_last_error())
    print(f"[win32-py] native probe_ok={probe_ok} last_error={error} cbSize={size}", flush=True)
    return probe_ok


def rejected(**fields):
    try:
        create_notify_icon_data_w(**fields)
    except ValueError:
        return
    raise AssertionError(f"Accepted invalid fields: {fields}")


def rejects_managed_menu(function, *args):
    try:
        function(*args)
    except DynWin32CallError as error:
        assert "resource cleanup kind" in str(error)
    else:
        raise AssertionError("Dispatched with a managed menu in a raw-only slot")


async def close_during_popup(window, menu):
    command = asyncio.create_task(window.track_popup_menu_async(menu, 10, 10))
    try:
        await asyncio.sleep(0.1)
        assert menu.busy
    finally:
        window.close()
    assert await command == 0
    assert not menu.busy


callback = 0x8001
with DynWin32MessageWindow() as win:
    win.subscribe(callback)
    win.subscribe(win.register_window_message("TaskbarCreated"))
    stock = load_icon_w(None, f"#{IDI_APPLICATION}").result
    assert stock
    with copy_icon(stock).result as duplicate:
        assert not duplicate.closed
    with TemporaryDirectory() as directory:
        path = Path(directory) / "test.ico"
        # ICONDIR, one entry, a 1x1 BGRA DIB and its padded AND mask.
        path.write_bytes(bytes.fromhex(
            "00000100010001010000010020003000000016000000"
            "280000000100000002000000010020000000000004000000000000000000000000000000000000000080ffff00000000"
        ))
        loaded = load_icon_from_file(path)
    with loaded as icon, create_popup_menu().result as menu:
        window_args = (0, "STATIC", None, 0, 0, 0, 1, 1, None)
        rejects_managed_menu(create_window_ex_w, *window_args, menu, None)
        hwnd = create_window_ex_w(*window_args, None, None).result
        assert hwnd
        try:
            rejects_managed_menu(set_menu, hwnd, menu)
            assert set_menu(hwnd, None).result
            child = create_window_ex_w(0, "STATIC", None, 0x40000000, 0, 0, 1, 1, hwnd, 42, None)
            assert child.result
        finally:
            assert destroy_window(hwnd).result
        assert is_menu(menu)
        assert append_menu_w(menu, 0, 1, "Exit").result
        identity = dict(h_wnd=win.hwnd, u_id=1)
        rejected(h_wnd=None)
        rejected(**identity, u_flags=0x100)
        rejected(**identity, h_icon=menu)
        for key, native, capacity in (
            ("sz_tip", "szTip", 128),
            ("sz_info", "szInfo", 256),
            ("sz_info_title", "szInfoTitle", 64),
        ):
            text = "x" * (capacity - 1)
            assert create_notify_icon_data_w(**identity, **{key: text}).read_utf16_field(native) == text
            rejected(**identity, **{key: text[1:] + "\U0001f600"})
            rejected(**identity, **{key: "a\0b"})
        guid = UUID("12345678-1234-5678-9abc-def012345678")
        probe = create_notify_icon_data_w(
            **identity, u_flags=0xff, h_icon=None, h_balloon_icon=stock, guid_item=guid, u_version=4
        )
        assert probe.get_field("cbSize") == probe.byte_size
        assert probe.get_field("Anonymous") == 4
        assert str(guid) in str(probe.get_field("guidItem")).lower()
        nid = create_notify_icon_data_w(
            **identity, u_flags=NIF.NIF_MESSAGE | NIF.NIF_ICON | NIF.NIF_TIP,
            dw_state_mask=NIS.NIS_HIDDEN, dw_info_flags=NIIF.NIIF_INFO,
            u_callback_message=callback, h_icon=icon, sz_tip="dynwinrt tray test"
        )
        desktop = bool(find_window_w("Shell_TrayWnd", None).result)
        probe_ok = desktop and probe_tray(win.hwnd)
        print(f"[win32-py] projected byte_size={nid.byte_size} cbSize={nid.get_field('cbSize')}", flush=True)
        added = False
        try:
            added = shell_notify_icon_w(NIM.NIM_ADD, nid)
            modified = shell_notify_icon_w(
                NIM.NIM_MODIFY, create_notify_icon_data_w(**identity, u_flags=4, sz_tip="dynwinrt updated")
            )
            versioned = shell_notify_icon_w(
                NIM.NIM_SETVERSION, create_notify_icon_data_w(**identity, u_version=NOTIFYICON_VERSION_4)
            )
            print(f"[win32-py] added={added} modified={modified} versioned={versioned}", flush=True)
            if probe_ok:
                assert added and modified and versioned
            win.post_message(callback, 42, -7)
            deadline = monotonic() + 5
            while monotonic() < deadline:
                event = win.receive(100)
                if event == (win.hwnd, callback, 42, -7):
                    assert (loword(event[2]), hiword(event[2])) == (42, 0)
                    assert (signed_loword(event[3]), signed_hiword(event[3])) == (-7, -1)
                    break
            else:
                raise AssertionError("Timed out waiting for posted tray callback")
        finally:
            deleted = shell_notify_icon_w(NIM.NIM_DELETE, nid)
            if probe_ok and added:
                assert deleted
        assert is_menu(menu)
        asyncio.run(close_during_popup(win, menu))
        assert destroy_menu(menu).result
        assert menu.closed
    assert icon.closed
    try:
        shell_notify_icon_w(NIM.NIM_MODIFY, nid)
    except DynWin32CallError as error:
        assert "closed" in str(error).lower()
    else:
        raise AssertionError("Dispatched with a closed icon")
    print(f"[win32-py] tray lifecycle passed (Explorer tray: {desktop})")
