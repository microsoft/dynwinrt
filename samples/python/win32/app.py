# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Stock-Windows Python Flat Win32 + Classic COM desktop sample.

Demonstrates seven desktop capabilities in one unified generated wheel without
administrator privileges, runtime network access, or Windows App SDK:

1. Registry query with deterministic `with` cleanup
2. Typed POD structs, live nested sub-views, and Python 3.12+ PEP 688 memoryview
3. DPAPI data protection round-trip (immutable `bytes` on counted builders)
4. Piped child process stdout redirection with deterministic handle cleanup
5. `FreeWith`-owned known folder string output (`CoTaskMemFree`)
6. `asyncio` IOCP overlapped file I/O round-trip
7. Classic COM (`IShellLinkW` and `IMalloc`) side-by-side with Flat Win32
"""

from __future__ import annotations

import asyncio
from datetime import datetime, timezone
import os
from pathlib import Path
import struct
import sys
import tempfile
import uuid

import dynwinrt
from dynwinrt.com import COINIT_APARTMENTTHREADED, ComApartment
from dynwinrt.com.abi import co_create_instance, co_get_malloc
from dynwinrt.win32 import DynWin32Resource
import generated.com as generated_com
from generated.com import IMalloc, IShellLinkW
import generated.win32 as generated_win32
from generated.win32.windows.win32.foundation import (
    HANDLE_FLAGS,
    set_handle_information,
)
from generated.win32.windows.win32.graphics.gdi import (
    MONITORINFO,
    POINT,
    RECT,
    pt_in_rect,
)
from generated.win32.windows.win32.security.cryptography import (
    CRYPTPROTECT_UI_FORBIDDEN,
    create_crypt_integer_blob,
    crypt_protect_data,
    crypt_unprotect_data,
    take_crypt_integer_blob_data,
)
from generated.win32.windows.win32.storage.file_system import (
    FILE_CREATION_DISPOSITION,
    FILE_FLAGS_AND_ATTRIBUTES,
    FILE_SHARE_MODE,
    create_file_w,
    read_file_async,
    write_file_async,
)
from generated.win32.windows.win32.system.pipes import (
    create_pipe,
    create_security_attributes,
    peek_named_pipe,
)
from generated.win32.windows.win32.system.registry import (
    HKEY_LOCAL_MACHINE,
    REG_SAM_FLAGS,
    WIN32_ERROR,
    reg_open_key_ex_w,
    reg_query_value_ex_w,
)
from generated.win32.windows.win32.system.system_information import (
    SYSTEMTIME,
    get_system_time,
    get_tick_count64,
)
from generated.win32.windows.win32.system.threading import (
    PROCESS_CREATION_FLAGS,
    WAIT_EVENT,
    create_process_information,
    create_process_w,
    create_startup_info_w,
    get_exit_code_process,
    take_process_information_process,
    take_process_information_thread,
    wait_for_single_object,
)
from generated.win32.windows.win32.ui.shell import sh_get_known_folder_path

STARTF_USESTDHANDLES = 0x100
GENERIC_READ_WRITE = 0xC0000000
FOLDERID_PROFILE = "{5E6C858F-0E22-4760-9AFE-EA3317B67173}"
CLSID_SHELL_LINK = "00021401-0000-0000-C000-000000000046"


def demo_registry() -> None:
    opened = reg_open_key_ex_w(
        HKEY_LOCAL_MACHINE,
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
        0,
        REG_SAM_FLAGS.KEY_READ,
    )
    if opened.status != WIN32_ERROR.ERROR_SUCCESS or not isinstance(
        opened.key, DynWin32Resource
    ):
        raise RuntimeError(f"RegOpenKeyExW failed with status {opened.status}")

    with opened.key as key:
        probe = reg_query_value_ex_w(key, "ProductName", None)
        if probe.status != WIN32_ERROR.ERROR_SUCCESS or probe.data_size is None:
            raise RuntimeError(f"RegQueryValueExW size query failed: {probe.status}")

        buffer = bytearray(probe.data_size)
        result = reg_query_value_ex_w(key, "ProductName", buffer)
        if result.status != WIN32_ERROR.ERROR_SUCCESS or result.data_size is None:
            raise RuntimeError(f"RegQueryValueExW read failed: {result.status}")

        end = result.data_size
        if end >= 2 and buffer[end - 2 : end] == b"\x00\x00":
            end -= 2
        product_name = bytes(buffer[:end]).decode("utf-16-le")

    assert opened.key.closed
    print(f"1. Registry ProductName: {product_name}")


def demo_pod_structs() -> None:
    uptime_ms = get_tick_count64()
    system_time = SYSTEMTIME()
    get_system_time(system_time)
    utc = datetime(
        system_time.w_year,
        system_time.w_month,
        system_time.w_day,
        system_time.w_hour,
        system_time.w_minute,
        system_time.w_second,
        system_time.w_milliseconds * 1000,
        tzinfo=timezone.utc,
    )

    mv_summary = "skipped (<3.12)"
    if sys.version_info >= (3, 12):
        with memoryview(system_time) as view:
            assert view.readonly
            mv_year, mv_month = struct.unpack_from("<HH", view, 0)
            assert mv_year == system_time.w_year and mv_month == system_time.w_month
            mv_summary = f"{len(view)}B read-only memoryview"

    rect = RECT(left=0, top=0, right=20, bottom=20)
    point = POINT(x=10, y=15)
    inside_before = pt_in_rect(rect, point)
    point.x = 25
    inside_after = pt_in_rect(rect, point)
    assert inside_before is True and inside_after is False

    monitor = MONITORINFO()
    monitor.rc_monitor.left = 42
    assert monitor.rc_monitor.left == 42
    assert struct.unpack_from("<i", monitor.to_bytes(), 4)[0] == 42

    print(
        f"2. POD structs: uptime={uptime_ms} ms, utc={utc.isoformat()}, "
        f"PEP 688={mv_summary}, PtInRect=({inside_before}->{inside_after}), "
        f"MONITORINFO.rc_monitor.left={monitor.rc_monitor.left}"
    )


def demo_dpapi() -> None:
    plaintext = b"dynwinrt-win32-py-dpapi-secret"
    entropy = b"dynwinrt-sample-entropy"
    data_in = create_crypt_integer_blob(data=plaintext)
    entropy_blob = create_crypt_integer_blob(data=entropy)
    cipher_out = create_crypt_integer_blob()

    protected = crypt_protect_data(
        data_in,
        "dynwinrt-py-sample",
        entropy_blob,
        None,
        CRYPTPROTECT_UI_FORBIDDEN,
        cipher_out,
    )
    if not protected.result:
        raise RuntimeError(f"CryptProtectData failed: {protected.last_error}")

    ciphertext = take_crypt_integer_blob_data(cipher_out)
    assert isinstance(ciphertext, bytes) and len(ciphertext) > 0
    assert take_crypt_integer_blob_data(cipher_out) is None

    cipher_in = create_crypt_integer_blob(data=ciphertext)
    plain_out = create_crypt_integer_blob()
    unprotected = crypt_unprotect_data(
        cipher_in,
        entropy_blob,
        None,
        CRYPTPROTECT_UI_FORBIDDEN,
        plain_out,
    )
    if not unprotected.result:
        raise RuntimeError(f"CryptUnprotectData failed: {unprotected.last_error}")

    recovered = take_crypt_integer_blob_data(plain_out)
    assert recovered == plaintext
    assert unprotected.data_descr == "dynwinrt-py-sample"
    print(
        f"3. DPAPI round-trip: protected {len(ciphertext)} bytes, "
        f"recovered {recovered.decode('utf-8')!r}"
    )


def demo_piped_child_process() -> None:
    pipe_security = create_security_attributes(
        security_descriptor=None,
        inherit_handle=True,
    )
    stdin_pipe = create_pipe(pipe_security, 0)
    if (
        not stdin_pipe.result
        or stdin_pipe.h_read_pipe is None
        or stdin_pipe.h_write_pipe is None
    ):
        raise RuntimeError(f"CreatePipe(stdin) failed: {stdin_pipe.last_error}")

    with stdin_pipe.h_read_pipe as stdin_read, stdin_pipe.h_write_pipe as stdin_write:
        stdout_pipe = create_pipe(pipe_security, 0)
        if (
            not stdout_pipe.result
            or stdout_pipe.h_read_pipe is None
            or stdout_pipe.h_write_pipe is None
        ):
            raise RuntimeError(f"CreatePipe(stdout) failed: {stdout_pipe.last_error}")

        with (
            stdout_pipe.h_read_pipe as stdout_read,
            stdout_pipe.h_write_pipe as stdout_write,
        ):
            # Keep the parent's pipe ends non-inheritable and close stdin's write end
            # so a child reading standard input immediately receives clean EOF.
            clear_stdout_read = set_handle_information(
                stdout_read,
                HANDLE_FLAGS.HANDLE_FLAG_INHERIT,
                0,
            )
            if not clear_stdout_read.result:
                raise RuntimeError(
                    "SetHandleInformation(stdout read) failed: "
                    f"{clear_stdout_read.last_error}"
                )
            clear_stdin_write = set_handle_information(
                stdin_write,
                HANDLE_FLAGS.HANDLE_FLAG_INHERIT,
                0,
            )
            if not clear_stdin_write.result:
                raise RuntimeError(
                    "SetHandleInformation(stdin write) failed: "
                    f"{clear_stdin_write.last_error}"
                )
            stdin_write.close()

            startup_info = create_startup_info_w(
                flags=STARTF_USESTDHANDLES,
                show_window=0,
                title="dynwinrt-win32-py-pipe",
                std_input=stdin_read,
                std_output=stdout_write,
                std_error=stdout_write,
            )
            process_info = create_process_information()
            comspec = os.environ.get("ComSpec", "cmd.exe")
            command = f'"{comspec}" /d /c echo dynwinrt-win32-py'

            # Note: b_inherit_handles=True inherits every inheritable handle in the
            # process. A production host requiring an explicit handle allowlist would
            # use PROC_THREAD_ATTRIBUTE_HANDLE_LIST with STARTUPINFOEXW.
            spawned = create_process_w(
                None,
                command,
                None,
                None,
                True,
                PROCESS_CREATION_FLAGS.CREATE_NO_WINDOW,
                None,
                startup_info,
                process_info,
            )
            if not spawned.result:
                raise RuntimeError(f"CreateProcessW failed: {spawned.last_error}")

            # Close the parent's copies of the child-inherited pipe ends after spawn.
            stdin_read.close()
            stdout_write.close()

            child_process = take_process_information_process(process_info)
            child_thread = take_process_information_thread(process_info)
            if child_process is None or child_thread is None:
                raise RuntimeError("PROCESS_INFORMATION handles were unexpectedly missing")

            with child_process as proc, child_thread:
                waited = wait_for_single_object(proc, 10_000)
                assert waited.result == WAIT_EVENT.WAIT_OBJECT_0
                exit_status = get_exit_code_process(proc)
                assert exit_status.result is True and exit_status.exit_code == 0

                output = bytearray(256)
                peek = peek_named_pipe(stdout_read, output)
                if not peek.result or peek.bytes_read <= 0:
                    raise RuntimeError(f"PeekNamedPipe failed: {peek.last_error}")
                captured = bytes(output[: peek.bytes_read]).decode("utf-8").strip()
                assert captured == "dynwinrt-win32-py"

    assert stdin_read.closed and stdin_write.closed
    assert stdout_read.closed and stdout_write.closed
    print(f"4. Piped child stdout: {captured}")


def demo_known_folder_path() -> None:
    folder_id = uuid.UUID(FOLDERID_PROFILE).bytes_le
    known = sh_get_known_folder_path(folder_id, 0, None)
    if known.status != 0 or known.path is None:
        raise RuntimeError(
            f"SHGetKnownFolderPath(Profile) failed with HRESULT {known.status}"
        )
    assert Path(known.path).is_dir()
    print(f"5. Known folder (Profile): {known.path}")


async def _run_overlapped_file_io() -> str:
    payload = b"Hello from asyncio OVERLAPPED Win32 I/O"
    with tempfile.TemporaryDirectory(prefix="dynwinrt-win32-py-") as temp_dir:
        file_path = Path(temp_dir) / "overlapped.tmp"
        opened = create_file_w(
            str(file_path),
            GENERIC_READ_WRITE,
            FILE_SHARE_MODE.FILE_SHARE_NONE,
            None,
            FILE_CREATION_DISPOSITION.CREATE_ALWAYS,
            FILE_FLAGS_AND_ATTRIBUTES.FILE_ATTRIBUTE_NORMAL
            | FILE_FLAGS_AND_ATTRIBUTES.FILE_FLAG_OVERLAPPED,
            None,
        )
        if opened.result is None:
            raise RuntimeError(f"CreateFileW failed: {opened.last_error}")

        with opened.result as handle:
            written = await asyncio.wait_for(
                write_file_async(handle, payload, 0),
                timeout=10.0,
            )
            assert written == len(payload)

            received = bytearray(len(payload))
            read_count = await asyncio.wait_for(
                read_file_async(handle, received, 0),
                timeout=10.0,
            )
            assert read_count == len(payload)
            assert bytes(received) == payload
            text = bytes(received).decode("utf-8")
    return text


def demo_overlapped_file_io() -> None:
    text = asyncio.run(_run_overlapped_file_io())
    print(f"6. Asyncio overlapped file I/O: {text}")


def demo_classic_com_interop() -> None:
    # Verify root `dynwinrt` stays WinRT-only and `generated.com` / `generated.win32` stay isolated.
    assert not hasattr(dynwinrt, "DynWin32")
    assert not hasattr(generated_com, "reg_open_key_ex_w")
    assert not hasattr(generated_win32, "IShellLinkW")

    with ComApartment(COINIT_APARTMENTTHREADED):
        with co_create_instance(CLSID_SHELL_LINK, IShellLinkW.IID) as raw_link:
            with IShellLinkW.from_value(raw_link) as link:
                link.set_description("DynWinRT Python COM + Win32 Sample")
                link.set_arguments("--sample=win32-com")
                description = link.get_description()
                arguments = link.get_arguments()
                assert description == "DynWinRT Python COM + Win32 Sample"
                assert arguments == "--sample=win32-com"

        with co_get_malloc() as raw_malloc:
            with IMalloc.from_value(raw_malloc) as malloc:
                block = malloc.alloc(32)
                assert block is not None
                block.write_bytes(b"dynwinrt-imalloc", offset=0)
                resized = malloc.realloc(block, 64)
                assert resized is not None and block.is_released
                content = resized.read_bytes(16)
                assert content == b"dynwinrt-imalloc"
                malloc.free(resized)
                assert resized.is_released

    print(
        f"7. Classic COM interop: IShellLinkW=({description!r}, {arguments!r}), "
        f"IMalloc={content.decode('utf-8')!r}"
    )


def main() -> None:
    demo_registry()
    demo_pod_structs()
    demo_dpapi()
    demo_piped_child_process()
    demo_known_folder_path()
    demo_overlapped_file_io()
    demo_classic_com_interop()
    print("python-win32-com-ok")


if __name__ == "__main__":
    main()
