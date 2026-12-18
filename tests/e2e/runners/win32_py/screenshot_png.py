# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Exercise scoped GDI selection, top-down BGRA and two live PNG round trips."""

from contextlib import ExitStack
from pathlib import Path
import subprocess
from uuid import UUID, uuid4

from _helpers import setup_generated_imports

generated = setup_generated_imports()

from dynwinrt.win32 import read_bitmap_bgra, select_bitmap
from win32.windows.win32.graphics import gdi, gdi_plus as plus

PNG_ENCODER = UUID("557cf406-1a04-11d3-9a73-0000f81ef32e").bytes_le


def ok(call):
    assert call.status == 0, call.status
    return call


def rejects(operation, reason):
    try:
        operation()
    except (TypeError, ValueError, RuntimeError, OSError) as error:
        assert reason in str(error), error
    else:
        raise AssertionError(f"Expected rejection: {reason}")


def round_trip(ctx, image, colors):
    path = generated / f"{uuid4()}.png"
    try:
        ok(plus.gdip_save_image_to_file(ctx, image, str(path), PNG_ENCODER))
        assert path.read_bytes()[:8] == b"\x89PNG\r\n\x1a\n"
        with ok(plus.gdip_load_image_from_file(ctx, str(path))).image as loaded:
            assert ok(plus.gdip_get_image_width(ctx, loaded, 0)).width == 2
            assert ok(plus.gdip_get_image_height(ctx, loaded, 0)).height == 2
            for i, color in enumerate(colors):
                pixel = ok(plus.gdip_bitmap_get_pixel(ctx, loaded, i % 2, i // 2, 0))
                assert pixel.color == color, f"PNG pixel {i} changed"
    finally:
        path.unlink(missing_ok=True)


def run(screen):
    with ExitStack() as stack:
        ctx = stack.enter_context(plus.init_gdi_plus())
        dc = stack.enter_context(gdi.create_compatible_dc(screen))
        src = stack.enter_context(gdi.create_compatible_dc(screen))
        bitmap = stack.enter_context(gdi.create_compatible_bitmap(screen, 2, 2))
        source = stack.enter_context(gdi.create_compatible_bitmap(screen, 2, 2))
        region = stack.enter_context(gdi.create_rect_rgn(0, 0, 2, 2))
        rejects(lambda: select_bitmap(screen, bitmap), "DynWin32Resource")
        rejects(lambda: select_bitmap(dc, region), "OBJ_BITMAP")
        rejects(lambda: plus.gdip_create_bitmap_from_hbitmap(ctx, region), "OBJ_BITMAP")
        level = gdi.save_dc(dc)
        assert level > 0
        with select_bitmap(dc, bitmap) as selection:
            assert not selection.restored
            for operation in (
                lambda: gdi.save_dc(dc),
                lambda: gdi.restore_dc(dc, level),
                dc.close,
                bitmap.close,
                lambda: gdi.delete_dc(dc),
                lambda: gdi.delete_object(bitmap),
                lambda: select_bitmap(src, bitmap),
                lambda: select_bitmap(dc, source),
                lambda: read_bitmap_bgra(screen, bitmap),
                lambda: plus.gdip_create_bitmap_from_hbitmap(ctx, bitmap),
            ):
                rejects(operation, "in use")
            with select_bitmap(src, source):
                # COLORREF: red/green above blue/white, distinguishing row and channel order.
                for i, color in enumerate((0xFF, 0xFF00, 0xFF0000, 0xFFFFFF)):
                    assert gdi.set_pixel_v(src, i % 2, i // 2, color)
                assert gdi.bit_blt(dc, 0, 0, 2, 2, src, 0, 0, gdi.ROP_CODE.SRCCOPY).result
        selection.restore()
        assert selection.restored
        assert gdi.restore_dc(dc, level)
        rejects(lambda: plus.gdip_create_bitmap_from_hbitmap(ctx, bitmap), "never selected")
        drawn = read_bitmap_bgra(dc, bitmap)
        assert (drawn.width, drawn.height, drawn.stride) == (2, 2, 8)
        assert drawn.pixels == bytes.fromhex("0000ff00 00ff0000 ff000000 ffffff00")

        with select_bitmap(dc, bitmap):
            desktop = gdi.bit_blt(dc, 0, 0, 2, 2, screen, 0, 0, gdi.ROP_CODE.SRCCOPY)
        if not desktop.result:
            assert desktop.last_error == 6, desktop.last_error
            probe = Path(__file__).resolve().parents[1] / "probe-desktop.ps1"
            subprocess.run(["powershell.exe", "-NoProfile", "-NonInteractive", "-File", probe],
                           check=True, timeout=30)
            print("SKIP desktop capture: native BitBlt also returned ERROR_INVALID_HANDLE; exporting offscreen pixels")
        capture = read_bitmap_bgra(screen, bitmap) if desktop.result else drawn
        assert (capture.width, capture.height, capture.stride, len(capture.pixels)) == (2, 2, 8, 16)
        colors = [
            0xFF000000 | int.from_bytes(capture.pixels[i:i + 3], "little")
            for i in range(0, 16, 4)
        ]
        # FromHBITMAP requires a never-selected bitmap. Copy the capture into a fresh 32-bit DDB.
        with gdi.create_bitmap(2, 2, 1, 32) as fresh:
            assert gdi.set_bitmap_bits(fresh, capture.pixels) == len(capture.pixels)
            with ok(plus.gdip_create_bitmap_from_hbitmap(ctx, fresh)).bitmap as image:
                rejects(fresh.close, "dependent resources")
                rejects(lambda: gdi.delete_object(fresh), "dependent resources")
                rejects(lambda: select_bitmap(dc, fresh), "in use")
                assert not fresh.closed
                round_trip(ctx, image, colors)
        assert fresh.closed

        with ok(plus.gdip_create_bitmap_from_scan0(ctx, 2, 2, 8, 0x0026200A)).bitmap as canvas:
            with ok(plus.gdip_get_image_graphics_context(ctx, canvas)).graphics as graphics:
                ok(plus.gdip_graphics_clear(ctx, graphics, 0xFF123456))
            round_trip(ctx, canvas, [0xFF123456] * 4)


screen = gdi.get_dc(None)
assert screen
try:
    run(screen)
finally:
    assert gdi.release_dc(None, screen)
print("PASS scoped GDI selection, top-down BGRA and PNG round trips")
