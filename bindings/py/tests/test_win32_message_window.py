# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

import asyncio
import ctypes
import os
import struct
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from threading import Event

import pytest

from dynwinrt.win32 import (
    DynWin32,
    DynWin32MessageWindow,
    DynWin32WindowMessage,
    clear_clipboard,
    hiword,
    load_icon_from_file,
    loword,
    read_clipboard_text,
    signed_hiword,
    signed_loword,
    write_clipboard_text,
)
from dynwinrt.win32.abi import bind


def test_message_words_ignore_upper_bits_and_sign_extend_each_half():
    for value in (0x12345678FFFF8000, -32768):
        assert (loword(value), hiword(value)) == (32768, 65535)
        assert (signed_loword(value), signed_hiword(value)) == (-32768, -1)
    assert (signed_loword(0x7FFF0000), signed_hiword(0x7FFF0000)) == (0, 32767)
    assert (signed_loword(-65537), signed_hiword(-65537)) == (-1, -2)
    for extract in (loword, hiword, signed_loword, signed_hiword):
        assert extract(0) == 0
        for invalid in (False, True, 1.0, "1", None):
            with pytest.raises(TypeError):
                extract(invalid)


def test_global_hotkeys_follow_window_ownership_and_deliver_wm_hotkey():
    with DynWin32MessageWindow() as first, DynWin32MessageWindow() as second:
        first.subscribe(0x0312)
        flags = 0x4007
        for vk in range(0x87, 0x7B, -1):
            try:
                first.register_hot_key(hotkey_id=42, modifiers=flags, vk=vk)
                break
            except OSError as error:
                if error.winerror & 0xFFFF != 1409:
                    raise
        else:
            pytest.fail("no free hotkey from F13 to F24")
        with pytest.raises(OSError) as conflict:
            second.register_hot_key(1, flags, vk)
        assert conflict.value.winerror & 0xFFFF == 1409
        first.post_message(0x0312, 42, (vk << 16) | 7)
        event = first.receive(5000)
        assert (event.hwnd, event.message, event.wparam) == (first.hwnd, 0x0312, 42)
        assert (loword(event.lparam), hiword(event.lparam)) == (7, vk)
        first.unregister_hot_key(hotkey_id=42)
        second.register_hot_key(1, flags, vk)
        second.close()
        first.register_hot_key(42, flags, vk)
        with pytest.raises(ValueError, match="closed"):
            second.register_hot_key(1, flags, vk)
        with pytest.raises(ValueError, match="closed"):
            second.unregister_hot_key(1)


def test_hotkey_validation():
    with DynWin32MessageWindow() as window:
        invalid = (TypeError, ValueError, OverflowError)
        for bad in (-1, 2**32 + 1, True, "1", 1.5, float("nan")):
            with pytest.raises(invalid):
                window.register_hot_key(bad, 7, 0x87)
            with pytest.raises(invalid):
                window.unregister_hot_key(bad)
            with pytest.raises(invalid):
                window.register_hot_key(1, bad, 0x87)
            with pytest.raises(invalid):
                window.register_hot_key(1, 7, bad)
        for args in [(0xC000, 7, 1), (1, 0x10, 1), (1, 0x8000, 1), (1, 7, 0), (1, 7, 255)]:
            with pytest.raises(ValueError):
                window.register_hot_key(*args)
        with pytest.raises(ValueError):
            window.unregister_hot_key(0xC000)
        with pytest.raises(OSError) as missing:
            window.unregister_hot_key(1)
        assert missing.value.winerror & 0xFFFF == 1419
        with pytest.raises(ValueError):
            window.subscribe(0x7401)
        with pytest.raises(ValueError):
            window.post_message(0x7401)


def test_private_icon_from_unicode_path(tmp_path):
    path = tmp_path / "小图标.ico"
    path.write_bytes(b"corrupt")
    with pytest.raises(OSError) as error:
        load_icon_from_file(path)
    assert "completed successfully" not in str(error.value).lower()
    # One 1x1 BGRA DIB followed by the padded monochrome AND mask.
    dib = struct.pack("<IiiHH6I", 40, 1, 2, 1, 32, 0, 4, 0, 0, 0, 0)
    image = dib + b"\x11\x22\x33\xff" + bytes(4)
    path.write_bytes(struct.pack("<HHHBBBBHHII", 0, 1, 1, 1, 1, 0, 0, 1, 32, len(image), 22) + image)
    with load_icon_from_file(path) as icon, load_icon_from_file(str(path), 16, 16) as small:
        assert icon.value and small.value and icon.value != small.value
        assert icon.cleanup == small.cleanup == "destroyIcon"
        with pytest.raises(ValueError, match="cleanup"):
            read_clipboard_text(icon)
        with DynWin32MessageWindow() as window, pytest.raises(ValueError, match="cleanup"):
            window.track_popup_menu(icon, 0, 0)
    assert icon.closed and small.closed
    with pytest.raises(OSError):
        load_icon_from_file(tmp_path / "missing.ico")
    with pytest.raises(TypeError):
        load_icon_from_file(b"bad.ico")
    with pytest.raises(ValueError):
        load_icon_from_file(str(path) + "\0suffix")
    with pytest.raises(ValueError):
        load_icon_from_file("")
    for invalid in (-1, 2**31, False, 0.5):
        with pytest.raises((ValueError, TypeError, OverflowError)):
            load_icon_from_file(path, invalid)
        with pytest.raises((ValueError, TypeError, OverflowError)):
            load_icon_from_file(path, 0, invalid)


@pytest.fixture
def popup_menu():
    create = bind({
        "dll": "user32.dll",
        "entry_point": "CreatePopupMenu",
        "parameters": [],
        "return_type": "handle",
        "return_cleanup": "destroyMenu",
        "success_rule": "returnNonNull",
        "capture_last_error": True,
    })

    with DynWin32.to_resource(create.invoke([]).return_value) as menu:
        user = ctypes.WinDLL("user32", use_last_error=True)
        assert user.AppendMenuW(ctypes.c_void_p(menu.value), 0, 1, "Cancel")
        yield menu


def test_clipboard_rejects_invalid_text_and_owners(popup_menu):
    with pytest.raises(ValueError, match="NUL"):
        write_clipboard_text("bad\0text")
    with pytest.raises(UnicodeError):
        write_clipboard_text("\ud800")
    with pytest.raises(ValueError, match="64 MiB"):
        write_clipboard_text("x" * (32 * 1024 * 1024), owner_hwnd=0)
    with pytest.raises(TypeError):
        write_clipboard_text(b"bytes")
    with pytest.raises(ValueError, match="cleanup"):
        read_clipboard_text(popup_menu)
    for bad in (False, "1", 1.5, object()):
        with pytest.raises(TypeError):
            read_clipboard_text(bad)


@pytest.fixture
def clipboard_owner():
    create = bind({
        "dll": "user32.dll",
        "entry_point": "CreateWindowExW",
        "parameters": [
            {"type": kind, "direction": "in"}
            for kind in ("u32", "pointer", "pointer", "u32", "i32", "i32", "i32", "i32")
        ] + [{"type": "pointer", "direction": "in", "nullable": True}] * 4,
        "return_type": "handle",
        "return_cleanup": "destroyWindow",
        "success_rule": "returnNonNull",
    })
    result = create.invoke([
        DynWin32.u32(0), DynWin32.wide_string("STATIC"), DynWin32.wide_string(""),
        DynWin32.u32(0), DynWin32.i32(0), DynWin32.i32(0), DynWin32.i32(1), DynWin32.i32(1),
        *[DynWin32.null_pointer() for _ in range(4)],
    ])
    with DynWin32.to_resource(result.return_value) as owner:
        assert owner.cleanup == "destroyWindow"
        yield owner


def test_clipboard_rejects_closed_hwnd(clipboard_owner):
    clipboard_owner.close()
    with pytest.raises(ValueError, match="closed"):
        read_clipboard_text(clipboard_owner)


@pytest.mark.skipif(
    os.getenv("DYNWINRT_TEST_CLIPBOARD") != "1" and os.getenv("GITHUB_ACTIONS") != "true",
    reason="requires a disposable clipboard",
)
def test_live_clipboard_listener_round_trip(clipboard_owner):
    user = ctypes.WinDLL("user32", use_last_error=True)
    with DynWin32MessageWindow() as window:
        hwnd = ctypes.c_void_p(window.hwnd)
        window.subscribe(0x031D)
        saved = read_clipboard_text()
        assert user.AddClipboardFormatListener(hwnd)
        try:
            write_clipboard_text("中文 🌍", window.hwnd)
            assert window.receive(5000).message == 0x031D
            assert read_clipboard_text() == "中文 🌍"
            with ThreadPoolExecutor(max_workers=1) as pool:
                assert user.OpenClipboard(hwnd)
                try:
                    with pytest.raises(OSError):
                        pool.submit(write_clipboard_text, "contended", clipboard_owner).result(timeout=5)
                finally:
                    assert user.CloseClipboard()
            assert read_clipboard_text(clipboard_owner) == "中文 🌍"
            for text in ("ASCII", ""):
                write_clipboard_text(text)
                assert read_clipboard_text(window.hwnd) == text
            clear_clipboard(window.hwnd)
            assert read_clipboard_text() is None
        finally:
            try:
                assert user.RemoveClipboardFormatListener(hwnd)
            finally:
                if saved is None:
                    clear_clipboard()
                else:
                    write_clipboard_text(saved, window.hwnd)


def test_async_popup_cancellation_retires_menu_lease(popup_menu):
    menu = popup_menu

    async def run():
        with DynWin32MessageWindow() as window:
            with pytest.raises(TypeError):
                window.track_popup_menu(menu.value, 0, 0)
            with pytest.raises(ValueError, match="flags"):
                window.track_popup_menu(menu, 0, 0, flags=0x80000000)
            task = asyncio.create_task(window.track_popup_menu_async(menu, -1, -1))
            await asyncio.sleep(0.1)
            assert menu.busy
            with pytest.raises(ValueError, match="busy"):
                window.track_popup_menu(menu, 0, 0)
            task.cancel()
            asyncio.get_running_loop().call_soon(task.cancel)
            with pytest.raises(asyncio.CancelledError):
                await task
            assert not menu.busy
            menu.close()
            with pytest.raises(ValueError):
                window.track_popup_menu(menu, 0, 0)

    asyncio.run(run())


def test_popup_cancellation_does_not_depend_on_default_executor(popup_menu):
    async def run():
        loop = asyncio.get_running_loop()
        release = Event()
        with ThreadPoolExecutor(max_workers=1) as pool, DynWin32MessageWindow() as window:
            loop.set_default_executor(pool)
            worker = pool.submit(release.wait, 5)
            try:
                task = asyncio.create_task(window.track_popup_menu_async(popup_menu, 10, 10))
                await asyncio.sleep(0.1)
                assert popup_menu.busy
                task.cancel()
                pool.shutdown(wait=False, cancel_futures=True)
                done, _ = await asyncio.wait({task}, timeout=1)
                assert task in done
                with pytest.raises(asyncio.CancelledError):
                    await task
                assert not popup_menu.busy
                popup_menu.close()
                assert popup_menu.closed
                assert not worker.done()
            finally:
                release.set()

    asyncio.run(run())


def test_hidden_window_receives_native_posts_and_owns_clipboard_listener():
    user = ctypes.WinDLL("user32", use_last_error=True)
    with DynWin32MessageWindow() as window:
        hwnd = ctypes.c_void_p(window.hwnd)
        assert user.IsWindow(hwnd)
        assert not user.IsWindowVisible(hwnd)
        assert user.AddClipboardFormatListener(hwnd)
        try:
            message = window.register_window_message("dynwinrt-test-msg")
            window.subscribe(message)
            window.subscribe(0x8001)
            window.unsubscribe(0x8001)
            window.post_message(0x8001)
            assert user.PostMessageW(hwnd, message, ctypes.c_size_t(-1), ctypes.c_ssize_t(-7))
            assert window.receive(5000) == DynWin32WindowMessage(
                window.hwnd, message, ctypes.c_size_t(-1).value, -7
            )
        finally:
            assert user.RemoveClipboardFormatListener(hwnd)
    assert window.closed and not user.IsWindow(hwnd)
    window.close()
    with pytest.raises(ValueError, match="closed"):
        window.subscribe(message)


def test_async_wait_cancellation_and_gil_free_receive():
    async def run() -> None:
        with DynWin32MessageWindow() as window:
            window.subscribe(0x8001)
            with pytest.raises(TimeoutError):
                await asyncio.wait_for(window.next_message(), 0.02)
            asyncio.get_running_loop().call_soon(window.post_message, 0x8001, 42, -7)
            assert await asyncio.wait_for(window.next_message(), 5) == (
                window.hwnd, 0x8001, 42, -7
            )
            with ThreadPoolExecutor(1) as pool:
                pending = pool.submit(window.receive, 5000)
                await asyncio.sleep(0.02)
                window.post_message(0x8001)
                assert pending.result(timeout=2) is not None

    asyncio.run(run())


def test_unclosed_window_does_not_hold_interpreter_open():
    subprocess.run(
        [sys.executable, "-c", "from dynwinrt.win32 import DynWin32MessageWindow; w = DynWin32MessageWindow()"],
        check=True,
        timeout=15,
    )
