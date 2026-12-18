# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

from _helpers import setup_generated_imports

setup_generated_imports()

from win32.windows.win32.graphics import gdi
from win32.windows.win32.system.threading import get_current_thread_id
from win32.windows.win32.ui import windows_and_messaging as ui

title = "dynwinrt snapshot"
parent = ui.create_window_ex_w(0, "STATIC", title, 0, 0, 0, 16, 16, None, None, None).result
assert parent
try:
    child = ui.create_window_ex_w(0, "STATIC", None, 0x40000000, 0, 0, 4, 4, parent, 42, None).result
    assert child
    hwnd = next(h for h in ui.enum_windows() if h == parent)
    text = bytearray(256)
    length = ui.get_window_text_w(hwnd, text).result
    assert text[:length * 2].decode("utf-16-le") == title
    length = ui.get_class_name_w(hwnd, text).result
    assert text[:length * 2].decode("utf-16-le").upper() == "STATIC"
    assert ui.get_window_rect(hwnd, ui.RECT()).result
    assert hwnd in ui.enum_child_windows(None)
    assert child in ui.enum_child_windows(hwnd)
    assert ui.enum_child_windows(child) == []
    assert hwnd in ui.enum_thread_windows(get_current_thread_id())
finally:
    assert ui.destroy_window(parent).result


def bounds(rect):
    return rect.left, rect.top, rect.right, rect.bottom


monitors = gdi.enum_display_monitors(None, None)
assert monitors
for monitor, rect in monitors:
    assert isinstance(rect, gdi.RECT) and rect.right > rect.left and rect.bottom > rect.top
    info = gdi.MONITORINFO(cb_size=gdi.MONITORINFO.SIZE)
    assert gdi.get_monitor_info_w(monitor, info)
    assert bounds(rect) == bounds(info.rc_monitor)
    assert any(m == monitor for m, _ in gdi.enum_display_monitors(None, rect))
assert gdi.enum_display_monitors(None, gdi.RECT()) == []
dc = gdi.get_dc(None)
assert dc
try:
    assert gdi.enum_display_monitors(dc, None)
finally:
    assert gdi.release_dc(None, dc)
