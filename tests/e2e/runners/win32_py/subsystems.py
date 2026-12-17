# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""E2E: Flat Win32 Python lazy subsystem DLL loading, Winsock/GDI+/MediaFoundation lifecycle, and retention."""

from __future__ import annotations

import os
from pathlib import Path
import subprocess
import sys

from _helpers import setup_generated_imports


def check_lazy_dll_loading_in_fresh_subprocess(generated_root: Path) -> None:
    """Importing Winsock, GDI+, and MediaFoundation generated modules must load ZERO subsystem DLLs,
    trigger ZERO subsystem startup calls, bind ZERO Win32 plans, and avoid eager importlib.metadata/_socket imports."""
    probe = r"""
import ctypes
from ctypes import wintypes
import sys

kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
kernel32.GetModuleHandleW.argtypes = [wintypes.LPCWSTR]
kernel32.GetModuleHandleW.restype = wintypes.HMODULE

dlls = ("ws2_32.dll", "gdiplus.dll", "mfplat.dll")
before = {dll: bool(kernel32.GetModuleHandleW(dll)) for dll in dlls}
assert not before["gdiplus.dll"], f"Fresh Python unexpectedly preloaded gdiplus.dll: {before}"
assert not before["mfplat.dll"], f"Fresh Python unexpectedly preloaded mfplat.dll: {before}"
assert "importlib.metadata" not in sys.modules, "Fresh Python unexpectedly preloaded importlib.metadata"
assert "_socket" not in sys.modules, "Fresh Python unexpectedly preloaded _socket"

def assert_winsock_uninitialized(stage: str) -> None:
    # CPython's python3X.dll statically links ws2_32.dll on Windows, so check
    # that WSAStartup has NOT been invoked (socket() fails with WSANOTINITIALISED=10093).
    if kernel32.GetModuleHandleW("ws2_32.dll"):
        ws = ctypes.WinDLL("ws2_32")
        ws.socket.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_int]
        ws.socket.restype = ctypes.c_size_t
        ws.closesocket.argtypes = [ctypes.c_size_t]
        ws.closesocket.restype = ctypes.c_int
        ws.WSAGetLastError.argtypes = []
        ws.WSAGetLastError.restype = ctypes.c_int
        invalid_socket = ctypes.c_size_t(-1).value
        sock = ws.socket(2, 1, 6)
        err = ws.WSAGetLastError()
        if sock != invalid_socket:
            ws.closesocket(sock)
            raise AssertionError(
                f"Winsock unexpectedly initialized at {stage}: socket={sock}, err={err}"
            )
        assert err == 10093, (
            f"Winsock unexpectedly initialized at {stage}: socket={sock}, err={err}"
        )

assert_winsock_uninitialized("before import")

import dynwinrt
import dynwinrt.com
import dynwinrt.win32 as win32_mod
import dynwinrt.win32.abi as win32_abi

# Guard plan binding and subsystem startup before importing generated modules
# (mirrors tests/e2e/runners/win32/subsystems.mjs).
orig_bind = win32_abi.bind
orig_fn = win32_abi.DynWin32Function
orig_win32 = win32_mod.DynWin32
importing = True
bind_calls = 0
init_calls = 0
subsystem_initializers = frozenset({
    "initialize_winsock",
    "initialize_gdi_plus",
    "initialize_media_foundation",
})

def guarded_bind(*args, **kwargs):
    global bind_calls
    bind_calls += 1
    assert not importing, "Namespace import must not call dynwinrt.win32.abi.bind"
    return orig_bind(*args, **kwargs)

class _GuardedFnMeta(type):
    def __getattr__(cls, name):
        return getattr(orig_fn, name)

class GuardedDynWin32Function(metaclass=_GuardedFnMeta):
    @staticmethod
    def bind(*args, **kwargs):
        global bind_calls
        bind_calls += 1
        assert not importing, "Namespace import must not call DynWin32Function.bind"
        return orig_fn.bind(*args, **kwargs)

class _GuardedWin32Meta(type):
    def __getattr__(cls, name):
        target = getattr(orig_win32, name)
        if name in subsystem_initializers:
            def _wrapped(*args, **kwargs):
                global init_calls
                init_calls += 1
                assert not importing, f"Namespace import must not call DynWin32.{name}"
                return target(*args, **kwargs)
            return _wrapped
        return target

class GuardedDynWin32(metaclass=_GuardedWin32Meta):
    pass

win32_abi.bind = guarded_bind
win32_abi.DynWin32Function = GuardedDynWin32Function
win32_mod.DynWin32 = GuardedDynWin32
try:
    import win32.windows.win32.networking.win_sock as win_sock
    import win32.windows.win32.graphics.gdi_plus as gdi_plus
    import win32.windows.win32.media.media_foundation as media_foundation

    # Access exported symbols (triggering PEP 562 lazy module load) without calling init_*
    _ = (
        win_sock.init_winsock,
        win_sock.socket,
        gdi_plus.init_gdi_plus,
        gdi_plus.gdip_create_bitmap_from_scan0,
        media_foundation.init_media_foundation,
        media_foundation.mf_get_timer_periodicity,
    )
finally:
    importing = False
    win32_abi.bind = orig_bind
    win32_abi.DynWin32Function = orig_fn
    win32_mod.DynWin32 = orig_win32

assert bind_calls == 0, f"Namespace import unexpectedly bound {bind_calls} Win32 plans"
assert init_calls == 0, f"Namespace import unexpectedly called {init_calls} subsystem initializers"
assert "importlib.metadata" not in sys.modules, (
    "Importing dynwinrt / Win32 modules eagerly imported importlib.metadata"
)
assert "_socket" not in sys.modules, (
    "Importing dynwinrt / Win32 modules eagerly imported _socket"
)

after = {dll: bool(kernel32.GetModuleHandleW(dll)) for dll in dlls}
assert not after["gdiplus.dll"], f"Importing Win32 namespaces eagerly loaded gdiplus.dll: {after}"
assert not after["mfplat.dll"], f"Importing Win32 namespaces eagerly loaded mfplat.dll: {after}"
assert after["ws2_32.dll"] == before["ws2_32.dll"], (
    f"Importing Win32 namespaces changed ws2_32.dll load state: before={before}, after={after}"
)
assert_winsock_uninitialized("after import")
print("LAZY_IMPORT_OK")
"""
    env = os.environ.copy()
    existing = env.get("PYTHONPATH", "")
    env["PYTHONPATH"] = (
        f"{generated_root}{os.pathsep}{existing}" if existing else str(generated_root)
    )
    res = subprocess.run(
        [sys.executable, "-c", probe],
        env=env,
        capture_output=True,
        text=True,
        check=False,
        timeout=30,
    )
    assert res.returncode == 0, f"Lazy DLL subprocess failed:\n{res.stdout}\n{res.stderr}"
    assert "LAZY_IMPORT_OK" in res.stdout


def main() -> None:
    generated_root = setup_generated_imports()

    # 1. Fresh-subprocess zero-eager-DLL verification
    check_lazy_dll_loading_in_fresh_subprocess(generated_root)
    print("[win32-py] fresh-subprocess zero-eager-DLL check passed")

    from dynwinrt.win32 import DynWin32Resource
    from win32.windows.win32.graphics.gdi_plus import (
        gdip_add_path_line,
        gdip_create_bitmap_from_scan0,
        gdip_create_font_family_from_name,
        gdip_create_matrix,
        gdip_create_path,
        gdip_create_pen1,
        gdip_create_solid_fill,
        gdip_delete_brush,
        gdip_delete_path,
        gdip_get_image_decoders_size,
        gdip_get_image_height,
        gdip_get_image_width,
        gdip_get_point_count,
        gdip_get_solid_fill_color,
        gdip_is_matrix_identity,
        init_gdi_plus,
    )
    from win32.windows.win32.media.media_foundation import (
        init_media_foundation,
        mf_get_timer_periodicity,
    )
    from win32.windows.win32.networking.win_sock import (
        WINSOCK_SOCKET_TYPE,
        closesocket,
        init_winsock,
        socket,
        wsa_get_last_error,
        wsa_set_last_error,
    )

    # 2. Winsock: wsa_set/get_last_error, socket/closesocket, closed-context rejection & retention
    ws = init_winsock()
    assert ws.subsystem == "winsock"
    assert ws.closed is False
    wsa_set_last_error(ws, 12345)
    assert int(wsa_get_last_error().result) == 12345

    sock_call = socket(ws, 2, WINSOCK_SOCKET_TYPE.SOCK_STREAM, 6)  # AF_INET, SOCK_STREAM, IPPROTO_TCP
    assert isinstance(sock_call.result, DynWin32Resource)
    assert closesocket(ws, sock_call.result).status == 0
    assert sock_call.result.closed is True

    # Subsystem retention: keep a second SOCKET alive across ws.close(), then close it cleanly.
    retained_sock = socket(ws, 2, WINSOCK_SOCKET_TYPE.SOCK_STREAM, 6).result
    assert isinstance(retained_sock, DynWin32Resource)
    ws.close()
    assert ws.closed is True
    try:
        wsa_set_last_error(ws, 0)
        raise AssertionError("Expected closed Winsock context to reject call")
    except (RuntimeError, ValueError, OSError) as exc:
        assert "closed" in str(exc).lower()
    retained_sock.close()
    assert retained_sock.closed is True
    print("[win32-py] Winsock socket/closesocket, retention, and closed-context check passed")

    # 3. GDI+: Matrix, Path, SolidFill, self-contained Bitmap/Pen/FontFamily + subsystem retention
    gdiplus = init_gdi_plus()
    assert gdiplus.subsystem == "gdiplus"
    decoders = gdip_get_image_decoders_size(gdiplus)
    assert decoders.status == 0
    assert decoders.num_decoders is not None and decoders.num_decoders > 0
    assert decoders.size is not None and decoders.size > 0

    matrix_call = gdip_create_matrix(gdiplus)
    assert matrix_call.status == 0 and matrix_call.matrix is not None
    with matrix_call.matrix as matrix:
        is_id = gdip_is_matrix_identity(gdiplus, matrix, False)
        assert is_id.status == 0 and is_id.value is True
    assert matrix_call.matrix.closed is True

    path_call = gdip_create_path(gdiplus, 0)
    assert path_call.status == 0 and path_call.path is not None
    assert gdip_add_path_line(gdiplus, path_call.path, 0.0, 0.0, 10.0, 20.0).status == 0
    pts = gdip_get_point_count(gdiplus, path_call.path, 0)
    assert pts.status == 0 and pts.count == 2
    assert gdip_delete_path(gdiplus, path_call.path).status == 0
    assert path_call.path.closed is True

    fill_call = gdip_create_solid_fill(gdiplus, 0xFF112233)
    assert fill_call.status == 0 and fill_call.brush is not None
    fill_color = gdip_get_solid_fill_color(gdiplus, fill_call.brush, 0)
    assert fill_color.status == 0 and fill_color.color == 0xFF112233
    assert gdip_delete_brush(gdiplus, fill_call.brush).status == 0
    assert fill_call.brush.closed is True

    import win32.windows.win32.graphics.gdi_plus as api

    bitmap = gdip_create_bitmap_from_scan0(gdiplus, 32, 32, 128, 0x0026200A).bitmap
    src = gdip_create_bitmap_from_scan0(gdiplus, 4, 4, 16, 0x0026200A).bitmap
    pen = gdip_create_pen1(gdiplus, 0xFF0000FF, 1, 2).pen
    assert bitmap is not None and src is not None and pen is not None
    for y in range(4):
        for x in range(4):
            assert api.gdip_bitmap_set_pixel(gdiplus, src, x, y, 0xFF00FF00).status == 0
    g = api.gdip_get_image_graphics_context(gdiplus, bitmap).graphics
    assert g is not None
    for dispose in (bitmap.close, lambda: api.gdip_dispose_image(gdiplus, bitmap)):
        try:
            dispose()
            raise AssertionError("Disposal with live graphics must fail")
        except (RuntimeError, ValueError, OSError) as exc:
            assert "dependent resources" in str(exc)
    assert not bitmap.closed and gdip_get_image_width(gdiplus, bitmap, 0).width == 32
    assert api.gdip_set_compositing_mode(gdiplus, g, 0).status == 0
    assert api.gdip_set_compositing_quality(gdiplus, g, 0).status == 0
    assert api.gdip_set_smoothing_mode(gdiplus, g, 3).status == 0
    assert api.gdip_set_pixel_offset_mode(gdiplus, g, 3).status == 0
    assert api.gdip_set_interpolation_mode(gdiplus, g, 5).status == 0
    assert api.gdip_graphics_clear(gdiplus, g, 0xFFFF0000).status == 0
    for suffix, x in (("", 2), ("_i", 16)):
        def draw(name, *args):
            assert getattr(api, f"gdip_draw_{name}{suffix}")(gdiplus, g, *args).status == 0

        draw("line", pen, x, 2, x + 10, 2)
        draw("rectangle", pen, x, 5, 10, 4)
        draw("ellipse", pen, x, 11, 4, 4)
        draw("arc", pen, x + 6, 11, 4, 4, 0, 180)
        draw("bezier", pen, x, 18, x, 20, x + 4, 20, x + 4, 18)
        draw("pie", pen, x + 6, 18, 4, 4, 0, 90)
        draw("image", src, x, 25)
        draw("image_rect", src, x + 5, 25, 4, 4)
        draw("image_point_rect", src, x + 10, 25, 0, 0, 4, 4, 2)
    src.close()
    pen.close()
    g.close()
    for x, y, expected in (
        (31, 31, 0xFFFF0000), (21, 2, 0xFF0000FF), (7, 5, 0xFF0000FF),
        (3, 26, 0xFF00FF00), (22, 26, 0xFF00FF00), (27, 26, 0xFF00FF00),
    ):
        pixel = api.gdip_bitmap_get_pixel(gdiplus, bitmap, x, y, 0)
        assert pixel.status == 0 and pixel.color == expected, (x, y, pixel)
    bitmap.close()
    try:
        api.gdip_get_image_graphics_context(gdiplus, bitmap)
        raise AssertionError("Closed image must be rejected")
    except (RuntimeError, ValueError, OSError) as exc:
        assert "closed" in str(exc).lower()
    print("PASS offscreen drawing, exact ARGB pixels and parent retention")

    # Subsystem retention: close gdiplus context while Bitmap, Pen, and FontFamily remain live.
    bitmap_call = gdip_create_bitmap_from_scan0(gdiplus, 16, 8, 64, 0x0026200A)
    assert bitmap_call.status == 0 and bitmap_call.bitmap is not None
    assert gdip_get_image_width(gdiplus, bitmap_call.bitmap, 0).width == 16
    assert gdip_get_image_height(gdiplus, bitmap_call.bitmap, 0).height == 8
    pen_call = gdip_create_pen1(gdiplus, 0xFF336699, 2.0, 2)
    assert pen_call.status == 0 and pen_call.pen is not None
    font_call = gdip_create_font_family_from_name(gdiplus, "Segoe UI")
    assert font_call.status == 0 and font_call.font_family is not None

    retained = api.gdip_get_image_graphics_context(gdiplus, bitmap_call.bitmap).graphics
    assert retained is not None
    gdiplus.close()
    retained.close()
    assert gdiplus.closed is True
    try:
        gdip_get_image_decoders_size(gdiplus)
        raise AssertionError("Expected closed GDI+ context to reject call")
    except (RuntimeError, ValueError, OSError) as exc:
        assert "closed" in str(exc).lower()

    font_call.font_family.close()
    assert font_call.font_family.closed is True
    pen_call.pen.close()
    assert pen_call.pen.closed is True
    bitmap_call.bitmap.close()
    assert bitmap_call.bitmap.closed is True
    print("[win32-py] GDI+ handles, dimensions, retention, and closed-context check passed")

    # 4. Media Foundation: mf_get_timer_periodicity + closed-context rejection
    media_foundation = None
    try:
        media_foundation = init_media_foundation()
    except OSError as exc:
        if exc.winerror not in (-2147024770, -2147024769):  # MOD_NOT_FOUND / PROC_NOT_FOUND
            raise
        print(f"[win32-py] SKIP optional Media Foundation calls: {exc}")

    if media_foundation is not None:
        try:
            assert media_foundation.subsystem == "mediaFoundation"
            timer = mf_get_timer_periodicity(media_foundation)
            assert timer.status == 0
            assert timer.periodicity > 0
        finally:
            media_foundation.close()
        assert media_foundation.closed is True
        try:
            mf_get_timer_periodicity(media_foundation)
            raise AssertionError("Expected closed Media Foundation context to reject call")
        except (RuntimeError, ValueError, OSError) as exc:
            assert "closed" in str(exc).lower()
        print("[win32-py] Media Foundation periodicity and closed-context check passed")

    print("PASS win32-py subsystems")


if __name__ == "__main__":
    main()
