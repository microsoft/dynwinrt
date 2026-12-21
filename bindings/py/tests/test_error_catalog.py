# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.
# pyright: strict, reportUnnecessaryTypeIgnoreComment=true

import asyncio
from typing import TYPE_CHECKING, Literal, assert_type

from dynwinrt import DynErrorInfo, inspect_error
from dynwinrt.win32 import DynWin32CallError


def test_os_error_uses_numbers_not_message() -> None:
    localized = "\u62d2\u7edd\u8bbf\u95ee"
    signed = OSError(0, localized, None, -2147024891)
    result = inspect_error(signed)
    assert isinstance(result, DynErrorInfo)
    assert result == inspect_error(OSError(0, "different", None, 5))
    assert result.code == "ERR_ACCESS_DENIED"
    assert result.surface == "unknown"
    assert result.hresult == signed.winerror == -2147024891
    assert result.hresult_hex == "0x80070005"
    assert result.win32_error == 5
    assert result.remediation and not result.retryable
    assert inspect_error(OSError(0, localized, None, 170)).retryable
    assert inspect_error(OSError(0, localized, None, 12345)).code == "ERR_WIN32_LAST_ERROR"
    assert inspect_error(OSError(0, localized, None, -1)).code == "ERR_WINDOWS_HRESULT"


def test_call_error_and_unmarked_cancellation() -> None:
    exc = DynWin32CallError("busy", winerror=1400)
    info = inspect_error(exc)
    assert not exc.cleanup_failures
    assert info.surface == "win32"
    assert info.code == "ERR_INVALID_WINDOW_HANDLE"
    assert info.hresult_hex == "0x80070578" and info.win32_error == exc.winerror
    cancelled = inspect_error(asyncio.CancelledError())
    assert cancelled.surface == "unknown"
    assert cancelled.code == "ERR_WINRT_CANCELED"
    assert not cancelled.retryable


def test_unknown_error_ignores_unrelated_attributes_and_message() -> None:
    expected = DynErrorInfo("ERR_UNKNOWN", "unknown", None, None, None, None, None, False)
    assert inspect_error(ValueError("0x80070005")) == expected
    assert inspect_error(BufferError("memory in use")) == expected
    assert inspect_error(OSError(5, "errno is not winerror")) == expected


if TYPE_CHECKING:
    details = assert_type(inspect_error(BaseException()), DynErrorInfo)
    assert_type(details.surface, Literal["winrt", "com", "win32", "unknown"])
    assert_type(details.hresult, int | None)
    assert_type(details.retryable, bool)
    inspect_error("message")  # type: ignore[arg-type]
    details.code = "other"  # type: ignore[misc]
