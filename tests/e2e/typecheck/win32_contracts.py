# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Strict mypy + pyright consumer verification for generated Python Flat Win32 bindings."""

from __future__ import annotations

from typing import assert_type

from com import IShellItem, IStream, SIGDN
from dynwinrt import DynWinRTValue
from dynwinrt.com import project_as
from dynwinrt.com.abi import DynComValue
from dynwinrt.win32 import (
    DynWin32,
    DynWin32MessageWindow,
    DynWin32Resource,
    DynWin32SelectedBitmap,
    DynWin32SubsystemContext,
    HANDLE,
    HICON,
    HMENU,
    HKEY,
    HDC,
    HRGN,
    HWND,
    HMONITOR,
    SOCKET,
    read_bitmap_bgra,
    select_bitmap,
)
from win32.windows.win32.graphics.direct2_d import D2D1_FACTORY_OPTIONS, d2_d1_create_factory
from win32.windows.win32.graphics.direct_write import d_write_create_factory
from win32.windows.win32.graphics.gdi import (
    DEVMODEA,
    DEVMODEW,
    MONITORINFO,
    POINT,
    RECT,
    RECT_ALIGNMENT,
    RECT_SIZE,
    ROP_CODE,
    bit_blt,
    create_bitmap,
    create_compatible_bitmap,
    create_compatible_dc,
    create_devmodea,
    create_devmodew,
    create_monitorinfo,
    create_point,
    create_rect,
    enum_display_monitors,
    get_monitor_info_w,
    pt_in_rect,
    set_bitmap_bits,
)
import win32.windows.win32.graphics.gdi_plus as drawing
from win32.windows.win32.graphics.gdi_plus import (
    GpBitmap,
    GpPath,
    gdip_create_bitmap_from_scan0,
    gdip_create_path,
    gdip_delete_path,
    gdip_dispose_image,
    gdip_get_image_width,
    init_gdi_plus,
)
from win32.windows.win32.networking.win_sock import (
    WINSOCK_SOCKET_TYPE,
    closesocket,
    init_winsock,
    socket,
)
from win32.windows.win32.security.authorization import convert_sid_to_string_sid_w
from win32.windows.win32.security.cryptography import (
    create_crypt_integer_blob,
    crypt_protect_data,
    crypt_unprotect_data,
    take_crypt_integer_blob_data,
)
from win32.windows.win32.storage.file_system import (
    WIN32_FIND_DATAW,
    find_close,
    find_first_file_w,
    read_directory_changes_w_async,
    read_file_async,
    write_file_async,
)
from win32.windows.win32.media.media_foundation import (
    init_media_foundation,
    mf_create_media_type,
    mf_create_sample,
)
from win32.windows.win32.system.com import (
    co_is_handler_connected,
    create_anti_moniker,
    create_bind_ctx,
    create_file_moniker,
    create_item_moniker,
    string_from_clsid,
)
from win32.windows.win32.system.diagnostics.tool_help import (
    PROCESSENTRY32W,
    create_toolhelp32_snapshot,
    process32_first_w,
    process32_next_w,
)
from win32.windows.win32.system.pipes import (
    connect_named_pipe_async,
    create_named_pipe_w,
    disconnect_named_pipe,
)
from win32.windows.win32.system.registry import (
    HKEY_LOCAL_MACHINE,
    REG_SAM_FLAGS,
    reg_close_key,
    reg_open_key_ex,
    reg_open_key_ex_w,
    reg_query_value_ex_w,
)
from win32.windows.win32.system.system_information import (
    SYSTEMTIME,
    SYSTEMTIME_SIZE,
    create_systemtime,
    get_system_time,
    get_tick_count,
    get_tick_count64,
)
from win32.windows.win32.system.threading import (
    TOKEN_ACCESS_MASK,
    create_process_information,
    create_startup_info_w,
    get_current_process,
    get_current_thread,
    get_current_thread_id,
    get_priority_class,
    get_thread_description,
    open_process_token,
    set_thread_description,
    take_process_information_process,
)
from win32.windows.win32.ui.shell import (
    sh_create_item_from_parsing_name,
    sh_create_stream_on_file_ex,
    sh_create_stream_on_file_w,
    NOTIFY_ICON_DATA_FLAGS as NIF,
    NOTIFY_ICON_INFOTIP_FLAGS as NIIF,
    NOTIFY_ICON_STATE as NIS,
    create_notify_icon_data_w,
    shell_notify_icon_w,
    create_shell_execute_info_w,
    sh_get_known_folder_path,
    shell_execute_ex_w,
    take_shell_execute_info_w_process,
)
from win32.windows.win32.ui.windows_and_messaging import (
    RECT as WindowRect,
    enum_windows,
    enum_child_windows,
    enum_thread_windows,
    get_window_text_w,
    get_window_rect,
    copy_icon,
    create_popup_menu,
    create_window_ex_w,
    destroy_icon,
    destroy_menu,
    is_menu,
    load_icon_w,
    set_menu,
)


def check_com_factories(path: str) -> None:
    mf = init_media_foundation()
    opened = sh_create_stream_on_file_w(path, 0x10)
    shell = sh_create_item_from_parsing_name(path, None)
    d2d = d2_d1_create_factory(0, D2D1_FACTORY_OPTIONS(debug_level=0))
    write = d_write_create_factory(0)
    assert_type(shell.status, int)
    assert_type(shell.shell_item, DynComValue | None)
    assert_type(sh_create_item_from_parsing_name(path, create_bind_ctx().bind_ctx).shell_item, DynComValue | None)
    assert_type(d2d.status, int)
    assert_type(d2d.factory, DynComValue | None)
    assert_type(d2_d1_create_factory(0, None).factory, DynComValue | None)
    assert_type(write.status, int)
    assert_type(write.factory, DynComValue | None)
    if shell.shell_item is not None:
        with project_as(shell.shell_item, IShellItem) as item:
            assert_type(item.get_display_name(SIGDN.SIGDN_FILESYSPATH), str)
    assert_type(opened.status, int)
    assert_type(opened.stream, DynComValue | None)
    assert_type(sh_create_stream_on_file_ex(path, 0x1012, 0x80, True).stream, DynComValue | None)
    assert_type(create_bind_ctx().bind_ctx, DynComValue | None)
    assert_type(create_file_moniker(path).moniker, DynComValue | None)
    assert_type(create_item_moniker("!", "item").moniker, DynComValue | None)
    assert_type(create_anti_moniker().moniker, DynComValue | None)
    assert_type(mf_create_sample(mf).sample, DynComValue | None)
    assert_type(mf_create_media_type(mf).media_type, DynComValue | None)
    if opened.stream is not None:
        with opened.stream as stream:
            assert_type(co_is_handler_connected(stream), bool)
            with project_as(stream, IStream) as reader:
                assert_type(reader.read(16), tuple[int, bytes])
    opened.stream.release()  # type: ignore[union-attr]
    shell.shell_item.release()  # type: ignore[union-attr]
    d2d.factory.release()  # type: ignore[union-attr]
    write.factory.release()  # type: ignore[union-attr]
    sh_create_item_from_parsing_name(None, None)  # type: ignore[arg-type]
    sh_create_item_from_parsing_name(path, 1)  # type: ignore[arg-type]
    sh_create_item_from_parsing_name(path)  # type: ignore[call-arg]
    d2_d1_create_factory(0, RECT())  # type: ignore[arg-type]
    d2_d1_create_factory(0)  # type: ignore[call-arg]
    d_write_create_factory(None)  # type: ignore[arg-type]
    # The projection supplies the IID, not the caller.
    sh_create_item_from_parsing_name(path, None, "iid")  # type: ignore[call-arg]
    d2_d1_create_factory(0, None, "iid")  # type: ignore[call-arg]
    d_write_create_factory(0, "iid")  # type: ignore[call-arg]
    sh_create_stream_on_file_w(1, 0)  # type: ignore[arg-type]
    sh_create_stream_on_file_ex(path, 0x10, 0, False, 1)  # type: ignore[call-arg]
    create_bind_ctx(1)  # type: ignore[call-arg]
    create_file_moniker(1)  # type: ignore[arg-type]
    create_item_moniker("!", 1)  # type: ignore[arg-type]
    create_anti_moniker(1)  # type: ignore[call-arg]
    mf_create_sample()  # type: ignore[call-arg]
    mf_create_media_type(opened.stream)  # type: ignore[arg-type]


def check_screenshot(screen: HDC, region: DynWin32Resource[HRGN], encoder: bytes) -> None:
    dc = create_compatible_dc(screen)
    bitmap = create_compatible_bitmap(screen, 2, 2)
    fresh = create_bitmap(2, 2, 1, 32)
    if not dc or not bitmap or not fresh:
        return
    with select_bitmap(dc, bitmap) as selection:
        assert_type(selection, DynWin32SelectedBitmap)
        assert_type(selection.restored, bool)
        assert_type(bit_blt(dc, 0, 0, 2, 2, screen, 0, 0, ROP_CODE.SRCCOPY).result, bool)
    DynWin32.select_bitmap(dc, bitmap).restore()
    capture = read_bitmap_bgra(screen, bitmap)
    assert_type(capture.width, int)
    assert_type(capture.height, int)
    assert_type(capture.stride, int)
    assert_type(capture.pixels, bytes)
    assert_type(DynWin32.read_bitmap_bgra(dc, bitmap).pixels, bytes)
    select_bitmap(screen, bitmap)  # type: ignore[arg-type]
    select_bitmap(dc, region)  # type: ignore[arg-type]
    read_bitmap_bgra(screen, bitmap.value)  # type: ignore[arg-type]
    with init_gdi_plus() as ctx:
        set_bitmap_bits(fresh, capture.pixels)
        image = drawing.gdip_create_bitmap_from_hbitmap(ctx, fresh).bitmap
        drawing.gdip_create_bitmap_from_hbitmap(ctx, fresh, 1)  # type: ignore[call-arg]
        drawing.gdip_create_bitmap_from_hbitmap(ctx, region)  # type: ignore[arg-type]
        drawing.gdip_create_bitmap_from_hbitmap(ctx, fresh.value)  # type: ignore[arg-type]
        if image:
            assert_type(drawing.gdip_save_image_to_file(ctx, image, "test.png", encoder).status, int)
            drawing.gdip_save_image_to_file(ctx, image, "test.png", encoder, b"")  # type: ignore[call-arg]


def check_current_handles() -> None:
    process = assert_type(get_current_process(), HANDLE)
    thread = assert_type(get_current_thread(), HANDLE)
    assert_type(get_priority_class(process).result, int)
    token = open_process_token(process, TOKEN_ACCESS_MASK.TOKEN_QUERY)
    assert_type(token.token_handle, DynWin32Resource[HANDLE] | None)
    description = get_thread_description(thread)
    assert_type(description.status, int)
    assert_type(description.thread_description, str | None)
    if description.thread_description is not None:
        set_thread_description(thread, description.thread_description)
    process.close()  # type: ignore[attr-defined]
    thread.close()  # type: ignore[attr-defined]
    get_thread_description(None)  # type: ignore[arg-type]


def check_enumeration(key: HKEY, dc: HDC, parent: DynWin32Resource[HWND]) -> None:
    hwnd = assert_type(enum_windows()[0], HWND)
    get_window_text_w(hwnd, bytearray(128))
    get_window_rect(enum_child_windows(hwnd)[0], WindowRect())
    assert_type(enum_thread_windows(get_current_thread_id()), list[HWND])
    monitor, rect = enum_display_monitors(None, None)[0]
    get_monitor_info_w(assert_type(monitor, HMONITOR), MONITORINFO(cb_size=MONITORINFO.SIZE))
    enum_display_monitors(dc, assert_type(rect, RECT))
    enum_child_windows(parent)
    managed_dc = create_compatible_dc(None)
    enum_display_monitors(managed_dc, None)
    enum_child_windows(managed_dc)  # type: ignore[arg-type]
    enum_display_monitors(parent, None)  # type: ignore[arg-type]
    enum_child_windows(key)  # type: ignore[arg-type]
    enum_display_monitors(key, None)  # type: ignore[arg-type]
    enum_child_windows(monitor)  # type: ignore[arg-type]
    enum_windows(lambda: True, 0)  # type: ignore[call-arg]


def check_tray(win: DynWin32MessageWindow, raw: HMENU) -> None:
    stock = load_icon_w(None, "#32512").result
    assert_type(stock, HICON)
    icon = copy_icon(stock).result
    menu = create_popup_menu().result
    assert_type(icon, DynWin32Resource[HICON] | None)
    assert_type(menu, DynWin32Resource[HMENU] | None)
    nid = create_notify_icon_data_w(
        h_wnd=win.hwnd, h_icon=icon, h_balloon_icon=stock, u_flags=7, sz_tip="tray"
    )
    assert_type(shell_notify_icon_w(0, nid), bool)
    create_notify_icon_data_w(
        h_wnd=win.hwnd, u_flags=NIF.NIF_MESSAGE | NIF.NIF_TIP,
        dw_state=NIS.NIS_HIDDEN, dw_info_flags=NIIF.NIIF_INFO,
    )
    win.track_popup_menu(raw, 0, 0)  # type: ignore[arg-type]
    create_window_ex_w(0, "STATIC", None, 0, 0, 0, 1, 1, None, None, None)
    create_window_ex_w(0, "STATIC", None, 0, 0, 0, 1, 1, None, raw, None)
    set_menu(win.hwnd, raw)
    set_menu(win.hwnd, None)
    if menu is not None:
        assert_type(is_menu(menu), bool)
        assert_type(win.track_popup_menu(menu, -1, 0), int)
        create_window_ex_w(0, "STATIC", None, 0, 0, 0, 1, 1, None, menu, None)  # type: ignore[arg-type]
        set_menu(win.hwnd, menu)  # type: ignore[arg-type]
        destroy_menu(menu)
    destroy_icon(stock)  # type: ignore[arg-type]
    create_notify_icon_data_w(h_wnd=HKEY_LOCAL_MACHINE)  # type: ignore[arg-type]
    create_notify_icon_data_w(h_wnd=win.hwnd, h_icon=menu)  # type: ignore[arg-type]
    create_notify_icon_data_w()  # type: ignore[call-arg]


def check_scalars_and_pod() -> None:
    ticks = get_tick_count()
    ticks64 = get_tick_count64()
    assert_type(ticks, int)
    assert_type(ticks64, int)

    time = create_systemtime()
    assert_type(time, SYSTEMTIME)
    assert_type(SYSTEMTIME.SIZE, int)
    assert_type(SYSTEMTIME_SIZE, int)
    get_system_time(time)
    assert_type(time.w_year, int)

    rect = RECT(left=0, top=0, right=10, bottom=10)
    rect2 = create_rect(left=0, top=0, right=10, bottom=10)
    point = create_point(x=5, y=5)
    assert_type(rect, RECT)
    assert_type(rect2, RECT)
    assert_type(point, POINT)
    assert_type(RECT.SIZE, int)
    assert_type(RECT_SIZE, int)
    assert_type(RECT_ALIGNMENT, int)
    inside = pt_in_rect(rect, point)
    assert_type(inside, bool)

    mon_info = create_monitorinfo()
    assert_type(mon_info, MONITORINFO)
    mon_info.rc_monitor.left = 42
    assert_type(mon_info.rc_monitor, RECT)

    devmode_w = create_devmodew()
    assert_type(devmode_w, DEVMODEW)
    assert_type(devmode_w.dm_device_name_text, str)
    devmode_w.dm_device_name_text = "DISPLAY1"

    devmode_a = create_devmodea()
    assert_type(devmode_a, DEVMODEA)
    devmode_a.write_ansi_field("dmDeviceName", "VGA0")
    assert_type(devmode_a.read_ansi_field("dmDeviceName"), str)


def check_registry() -> None:
    hklm: HKEY = HKEY_LOCAL_MACHINE
    opened = reg_open_key_ex_w(hklm, "SOFTWARE", 0, REG_SAM_FLAGS.KEY_READ)
    opened_alias = reg_open_key_ex(hklm, "SOFTWARE", 0, REG_SAM_FLAGS.KEY_READ)
    assert_type(opened.status, int)
    assert_type(opened_alias.status, int)
    if isinstance(opened.key, DynWin32Resource):
        key: DynWin32Resource[HKEY] = opened.key
        result = reg_query_value_ex_w(key, None, bytearray(16))
        assert_type(result.data_size, int | None)
        closed = reg_close_key(key)
        assert_type(closed.status, int)


async def check_async_io(file: DynWin32Resource[HANDLE], data: bytearray) -> tuple[int, int]:
    written = await write_file_async(file, data, 0)
    read = await read_file_async(file, data, 0)
    assert_type(written, int)
    assert_type(read, int)
    changes = await read_directory_changes_w_async(file, data, False, 1)
    assert_type(changes, tuple[int, bool])
    await read_directory_changes_w_async(file, b"readonly", False, 1)  # type: ignore[arg-type]
    await read_directory_changes_w_async(HANDLE(1), data, False, 1)  # type: ignore[arg-type]
    await connect_named_pipe_async(HANDLE(1))  # type: ignore[arg-type]
    return written, read


async def check_snapshot_and_pipe() -> None:
    snapshot = create_toolhelp32_snapshot(2, 0)
    assert_type(snapshot.last_error, int)
    assert_type(snapshot.result, DynWin32Resource[HANDLE] | None)
    if snapshot.result is not None:
        entry = PROCESSENTRY32W(dw_size=PROCESSENTRY32W.SIZE)
        assert_type(process32_first_w(snapshot.result, entry).result, bool)
        assert_type(entry.th32_process_id, int)
        assert_type(process32_next_w(snapshot.result, entry).result, bool)
        process32_next_w(snapshot.result, WIN32_FIND_DATAW())  # type: ignore[arg-type]
    pipe = create_named_pipe_w("pipe", 0x40000003, 8, 1, 4096, 4096, 0, None)
    assert_type(pipe, DynWin32Resource[HANDLE] | None)
    if pipe is not None:
        assert_type(disconnect_named_pipe(pipe).result, bool)
        return await connect_named_pipe_async(pipe)


def check_builders_freewith_subsystems_and_com(
    pipe_write: DynWin32Resource[HANDLE],
    winrt_obj: DynWinRTValue,
) -> None:
    si = create_startup_info_w(
        flags=0x100,
        show_window=0,
        title="pipe",
        std_output=pipe_write,
        std_error=pipe_write,
    )
    pi = create_process_information()
    proc = take_process_information_process(pi)
    assert_type(proc, DynWin32Resource[HANDLE] | None)
    _ = si

    plain = create_crypt_integer_blob(data=b"a")
    cipher = create_crypt_integer_blob()
    ok = crypt_protect_data(plain, "d", None, None, 0, cipher).result
    assert_type(ok, bool)
    data = take_crypt_integer_blob_data(cipher)
    assert_type(data, bytes | None)
    unp = crypt_unprotect_data(plain, None, None, 0, cipher)
    assert_type(unp.data_descr, str | None)

    kf = sh_get_known_folder_path(bytes(16), 0, None)
    assert_type(kf.path, str | None)
    clsid_res = string_from_clsid(bytes(16))
    assert_type(clsid_res.value, str | None)
    sid_res = convert_sid_to_string_sid_w(bytes(12))
    assert_type(sid_res.string_sid, str | None)
    assert_type(co_is_handler_connected(winrt_obj), bool)

    sei = create_shell_execute_info_w(verb="open", file="cmd.exe", show=0)
    sei_ok = shell_execute_ex_w(sei).result
    assert_type(sei_ok, bool)
    sei_proc = take_shell_execute_info_w_process(sei)
    assert_type(sei_proc, DynWin32Resource[HANDLE] | None)

    find_data = WIN32_FIND_DATAW()
    found = find_first_file_w("C:\\*", find_data)
    if found.result is not None:
        assert_type(find_close(found.result).result, bool)

    with init_winsock() as ws:
        assert_type(ws, DynWin32SubsystemContext)
        sock_res = socket(ws, 2, WINSOCK_SOCKET_TYPE.SOCK_STREAM, 6)
        if sock_res.result is not None:
            assert_type(sock_res.result, DynWin32Resource[SOCKET])
            assert_type(closesocket(ws, sock_res.result).status, int)

    with init_gdi_plus() as gdip:
        assert_type(gdip, DynWin32SubsystemContext)
        bmp = gdip_create_bitmap_from_scan0(gdip, 8, 8, 32, 0x0026200A)
        if bmp.bitmap is not None:
            assert_type(bmp.bitmap, DynWin32Resource[GpBitmap])
            w = gdip_get_image_width(gdip, bmp.bitmap, 0).width
            assert_type(w, int | None)
            g = drawing.gdip_get_image_graphics_context(gdip, bmp.bitmap).graphics
            pen = drawing.gdip_create_pen1(gdip, 0xFF0000FF, 1, 2).pen
            if g is not None and pen is not None:
                assert_type(g, DynWin32Resource[drawing.GpGraphics])
                drawing.gdip_graphics_clear(gdip, g, 0xFFFF0000)
                drawing.gdip_set_compositing_mode(gdip, g, 0)
                drawing.gdip_set_compositing_quality(gdip, g, 0)
                drawing.gdip_set_smoothing_mode(gdip, g, 3)
                drawing.gdip_set_pixel_offset_mode(gdip, g, 3)
                drawing.gdip_set_interpolation_mode(gdip, g, 5)
                drawing.gdip_draw_line(gdip, g, pen, 0, 0, 4, 4)
                drawing.gdip_draw_line_i(gdip, g, pen, 0, 0, 4, 4)
                drawing.gdip_draw_arc(gdip, g, pen, 0, 0, 4, 4, 0, 90)
                drawing.gdip_draw_arc_i(gdip, g, pen, 0, 0, 4, 4, 0, 90)
                drawing.gdip_draw_bezier(gdip, g, pen, 0, 0, 1, 2, 3, 4, 5, 6)
                drawing.gdip_draw_bezier_i(gdip, g, pen, 0, 0, 1, 2, 3, 4, 5, 6)
                drawing.gdip_draw_rectangle(gdip, g, pen, 0, 0, 4, 4)
                drawing.gdip_draw_rectangle_i(gdip, g, pen, 0, 0, 4, 4)
                drawing.gdip_draw_ellipse(gdip, g, pen, 0, 0, 4, 4)
                drawing.gdip_draw_ellipse_i(gdip, g, pen, 0, 0, 4, 4)
                drawing.gdip_draw_pie(gdip, g, pen, 0, 0, 4, 4, 0, 90)
                drawing.gdip_draw_pie_i(gdip, g, pen, 0, 0, 4, 4, 0, 90)
                drawing.gdip_draw_image(gdip, g, bmp.bitmap, 0, 0)
                drawing.gdip_draw_image_i(gdip, g, bmp.bitmap, 0, 0)
                drawing.gdip_draw_image_rect(gdip, g, bmp.bitmap, 0, 0, 4, 4)
                drawing.gdip_draw_image_rect_i(gdip, g, bmp.bitmap, 0, 0, 4, 4)
                drawing.gdip_draw_image_point_rect(gdip, g, bmp.bitmap, 0, 0, 0, 0, 4, 4, 2)
                drawing.gdip_draw_image_point_rect_i(gdip, g, bmp.bitmap, 0, 0, 0, 0, 4, 4, 2)
                drawing.gdip_graphics_clear(gdip, pen, 0)  # type: ignore[arg-type]
                drawing.gdip_get_image_graphics_context(gdip, pen)  # type: ignore[arg-type]
                drawing.gdip_draw_image_i(gdip, g, pen, 0, 0)  # type: ignore[arg-type]
                g.close()
                pen.close()
            gdip_dispose_image(gdip, bmp.bitmap)
        path_obj = gdip_create_path(gdip, 0)
        if path_obj.path is not None:
            assert_type(path_obj.path, DynWin32Resource[GpPath])
            gdip_delete_path(gdip, path_obj.path)


def check_negative_contracts() -> None:
    rect = RECT(left=0, top=0, right=10, bottom=10)
    point = POINT(x=5, y=5)
    si = create_startup_info_w()
    gdip = init_gdi_plus()
    ws = init_winsock()

    # Raw handles cannot be consumed as managed resources
    reg_close_key(0x80000002)  # type: ignore[arg-type]
    # Branded HKEY constant cannot be consumed as a managed resource
    reg_close_key(HKEY_LOCAL_MACHINE)  # type: ignore[arg-type]
    # Byte storage is not a numeric HKEY value
    reg_open_key_ex_w(bytes(8), None, 0, REG_SAM_FLAGS.KEY_READ)  # type: ignore[arg-type]
    # Unbranded raw int is rejected where branded HKEY is required
    reg_open_key_ex_w(0x80000002, "SOFTWARE", 0, REG_SAM_FLAGS.KEY_READ)  # type: ignore[arg-type]
    # Raw addresses cannot supply writable byte storage
    reg_query_value_ex_w(HKEY_LOCAL_MACHINE, None, 123)  # type: ignore[arg-type]
    # Immutable bytes cannot supply a writable output buffer
    reg_query_value_ex_w(HKEY_LOCAL_MACHINE, None, b"readonly")  # type: ignore[arg-type]
    # POINT must be rejected where RECT is expected
    pt_in_rect(point, point)  # type: ignore[arg-type]
    # RECT must be rejected where POINT is expected
    pt_in_rect(rect, rect)  # type: ignore[arg-type]
    # STARTUPINFOW std_output rejects mismatched HKEY brand
    create_startup_info_w(std_output=HKEY_LOCAL_MACHINE)  # type: ignore[arg-type]
    # PROCESS_INFORMATION extractor rejects STARTUPINFOW layout
    take_process_information_process(si)  # type: ignore[arg-type]
    # CRYPT_INTEGER_BLOB input requires immutable bytes/memoryview, not bytearray
    create_crypt_integer_blob(data=bytearray(b"mutable"))  # type: ignore[arg-type]
    # GdipDeletePath rejects raw int handle
    gdip_delete_path(gdip, 1)  # type: ignore[arg-type]
    # The graphics context must retain a managed owner, not just a branded address.
    drawing.gdip_get_image_graphics_context(gdip, GpBitmap(1))  # type: ignore[arg-type]
    # FindClose rejects branded non-resource HANDLE
    find_close(HANDLE(1))  # type: ignore[arg-type]
    # closesocket rejects branded non-resource SOCKET
    closesocket(ws, SOCKET(1))  # type: ignore[arg-type]
