# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

import asyncio
import ctypes
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor

import pytest

from dynwinrt.win32 import DynWin32MessageWindow, DynWin32WindowMessage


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
