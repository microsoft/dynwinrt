# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""E2E: Flat Win32 Python POD structs, builders, DPAPI, FreeWith strings, asyncio overlapped I/O, FindFirstFileW, and COM interop."""

from __future__ import annotations

import asyncio
import gc
import os
from pathlib import Path
import struct
import sys
import time
import uuid

from _helpers import setup_generated_imports, temp_directory


def guid_to_bytes(guid_str: str) -> bytes:
    return uuid.UUID(guid_str).bytes_le


def main() -> None:
    setup_generated_imports()

    from dynwinrt import DynWinRTValue, RO_INIT_MULTITHREADED, RoApartment, get_runtime_diagnostics
    from dynwinrt.win32 import DynWin32Resource
    from win32.windows.win32.graphics.gdi import (
        DEVMODEA,
        DEVMODEW,
        MONITORINFO,
        POINT,
        RECT,
        RECT_ALIGNMENT,
        RECT_SIZE,
        create_devmodea,
        create_devmodew,
        create_monitorinfo,
        create_point,
        create_rect,
        pt_in_rect,
    )
    from win32.windows.win32.network_management.ip_helper import get_adapters_addresses
    from win32.windows.win32.networking.ldap import ldap_get_last_error
    from win32.windows.win32.security.authorization import convert_sid_to_string_sid_w
    from win32.windows.win32.security.cryptography import (
        create_crypt_integer_blob,
        crypt_protect_data,
        crypt_unprotect_data,
        take_crypt_integer_blob_data,
    )
    from win32.windows.win32.storage.file_system import (
        WIN32_FIND_DATAW,
        create_file_w,
        find_close,
        find_first_file_w,
        read_file_async,
        write_file_async,
    )
    from win32.windows.win32.system.com import co_is_handler_connected, string_from_clsid
    from win32.windows.win32.system.library_loader import (
        get_module_handle_w,
        get_proc_address,
        load_library_w,
    )
    from win32.windows.win32.system.pipes import (
        create_named_pipe_w,
        create_pipe,
        create_security_attributes,
        peek_named_pipe,
    )
    from win32.windows.win32.system.system_information import (
        SYSTEMTIME,
        create_systemtime,
        get_system_time,
        get_tick_count64,
    )
    from win32.windows.win32.system.threading import (
        TOKEN_ACCESS_MASK,
        create_process_information,
        create_process_w,
        create_startup_info_w,
        get_current_process,
        get_current_thread,
        get_exit_code_process,
        get_priority_class,
        get_process_handle_count,
        get_process_information_process_id,
        get_process_information_thread_id,
        get_thread_description,
        open_process,
        open_process_token,
        set_thread_description,
        take_process_information_process,
        take_process_information_thread,
        wait_for_single_object,
    )
    from win32.windows.win32.ui.shell import (
        create_shell_execute_info_a,
        create_shell_execute_info_w,
        sh_get_known_folder_path,
    )

    # 1. Scalars, module loading, cdecl, and counted adapter buffers
    first = get_tick_count64()
    time.sleep(0.015)
    second = get_tick_count64()
    assert isinstance(first, int) and second >= first

    missing = get_module_handle_w("dynwinrt-module-that-is-not-loaded.dll")
    assert missing.result == 0
    assert missing.last_error == 126

    kernel = get_module_handle_w("kernel32.dll").result
    assert kernel != 0
    proc_addr = get_proc_address(kernel, b"GetTickCount64\0").result
    assert isinstance(proc_addr, int) and proc_addr != 0

    loaded = load_library_w("kernel32.dll").result
    assert isinstance(loaded, DynWin32Resource)
    with loaded:
        assert loaded.closed is False
        assert get_proc_address(loaded, b"GetTickCount64\0").result != 0
    assert loaded.closed is True

    assert isinstance(ldap_get_last_error(), int)

    adapters = get_adapters_addresses(0, 0, None)
    assert adapters.result == 111
    assert adapters.size_pointer > 0
    adapter_buf = bytearray(adapters.size_pointer)
    adapters = get_adapters_addresses(0, 0, adapter_buf)
    if adapters.result == 111:
        adapter_buf = bytearray(adapters.size_pointer)
        adapters = get_adapters_addresses(0, 0, adapter_buf)
    assert adapters.result == 0
    print("[win32-py] scalar, module, cdecl, and adapter buffer queries passed")

    # 2. POD structs: SYSTEMTIME + PEP 688 memoryview, RECT/POINT, nested MONITORINFO, UTF-16 & ANSI text, layout mismatch
    system_time = create_systemtime()
    assert isinstance(system_time, SYSTEMTIME)
    get_system_time(system_time)
    raw_bytes = system_time.to_bytes()
    year, month = struct.unpack_from("<HH", raw_bytes, 0)
    assert year >= 2020
    assert 1 <= month <= 12
    assert system_time.w_year == year
    assert system_time.w_month == month
    if sys.version_info >= (3, 12):
        with memoryview(system_time) as mv:
            assert mv.readonly is True
            assert len(mv) == SYSTEMTIME.SIZE == 16
            mv_year, mv_month = struct.unpack_from("<HH", mv, 0)
            assert mv_year == year and mv_month == month

    rect_bytes = struct.pack("<iiii", 0, 0, 10, 10)
    point_bytes = struct.pack("<ii", 5, 5)
    assert pt_in_rect(create_rect(rect_bytes), create_point(point_bytes)) is True
    assert RECT.SIZE == 16 and RECT.ALIGNMENT == 4
    assert RECT_SIZE == 16 and RECT_ALIGNMENT == 4

    typed_rect = RECT(left=0, top=0, right=20, bottom=20)
    typed_point = POINT(x=10, y=15)
    assert pt_in_rect(typed_rect, typed_point) is True
    typed_point.x = 25
    assert pt_in_rect(typed_rect, typed_point) is False

    try:
        RECT.from_native(typed_point.native)
        raise AssertionError("Expected RECT.from_native(POINT.native) to reject layout mismatch")
    except TypeError as exc:
        assert "layout mismatch" in str(exc).lower()

    mon_info = create_monitorinfo()
    assert isinstance(mon_info, MONITORINFO)
    mon_info.rc_monitor.left = 42
    assert mon_info.rc_monitor.left == 42
    assert struct.unpack_from("<i", mon_info.to_bytes(), 4)[0] == 42

    devmode_w = create_devmodew()
    assert isinstance(devmode_w, DEVMODEW)
    devmode_w.dm_device_name_text = "DISPLAY1"
    assert devmode_w.dm_device_name_text == "DISPLAY1"

    devmode_a = create_devmodea()
    assert isinstance(devmode_a, DEVMODEA)
    devmode_a.write_ansi_field("dmDeviceName", "VGA0")
    assert devmode_a.read_ansi_field("dmDeviceName") == "VGA0"
    print("[win32-py] POD fields, PEP 688 memoryview, nested sub-views, UTF-16/ANSI, and mismatch checks passed")

    # 3. OpenProcess, CreatePipe, CreateProcessW piped stdout redirection, closed borrowed-handle rejection & zero handle leak
    proc_self = open_process(0x1000, False, os.getpid()).result
    assert isinstance(proc_self, DynWin32Resource)
    with proc_self:
        assert proc_self.closed is False
    assert proc_self.closed is True

    before = get_runtime_diagnostics().win32
    current_process = get_current_process()
    thread = get_current_thread()
    assert current_process == 2 * sys.maxsize + 1
    assert thread == 2 * sys.maxsize
    assert get_priority_class(current_process).result != 0
    opened = open_process_token(current_process, TOKEN_ACCESS_MASK.TOKEN_QUERY)
    assert opened.result and opened.token_handle is not None
    with opened.token_handle as token:
        assert not token.closed
    assert opened.token_handle.closed
    previous = get_thread_description(thread)
    assert previous.status >= 0 and isinstance(previous.thread_description, str)
    try:
        for text in ("", "dynwinrt \u7ebf\u7a0b \U0001F680"):
            written = set_thread_description(thread, text)
            assert written.status >= 0
            read = get_thread_description(thread)
            assert read.status >= 0 and read.thread_description == text
            assert get_runtime_diagnostics().win32 == before
        failed = get_thread_description(current_process)
        assert failed.status < 0 and failed.thread_description is None
    finally:
        restored = set_thread_description(thread, previous.thread_description)
        assert restored.status >= 0
    assert get_runtime_diagnostics().win32 == before

    def current_handle_count() -> int:
        res = get_process_handle_count(current_process)
        assert res.result is True
        return res.handle_count

    comspec = os.environ["ComSpec"]
    cmd = f'"{comspec}" /d /c echo dynwinrt-win32-py-stdout'

    def run_redirected_process_once(*, check_closed_and_failure: bool) -> None:
        pipe_sec = create_security_attributes(security_descriptor=None, inherit_handle=True)
        stdio_pipe = create_pipe(pipe_sec, 0)
        assert stdio_pipe.result is True
        assert stdio_pipe.h_read_pipe is not None and stdio_pipe.h_write_pipe is not None
        try:
            redirected_si = create_startup_info_w(
                flags=0x100,  # STARTF_USESTDHANDLES
                show_window=0,
                title="dynwinrt-win32-py-pipe",
                std_output=stdio_pipe.h_write_pipe,
                std_error=stdio_pipe.h_write_pipe,
            )
            redirected_pi = create_process_information()
            spawned = create_process_w(
                None, cmd, None, None, True, 0x08000000, None, redirected_si, redirected_pi
            )
            assert spawned.result is True, f"Redirected CreateProcessW failed: {spawned.last_error}"
            assert get_process_information_process_id(redirected_pi) > 0
            assert get_process_information_thread_id(redirected_pi) > 0
            child_proc = take_process_information_process(redirected_pi)
            child_thread = take_process_information_thread(redirected_pi)
            assert child_proc is not None and child_thread is not None
            assert take_process_information_process(redirected_pi) is None
            assert take_process_information_thread(redirected_pi) is None
            try:
                wait_res = wait_for_single_object(child_proc, 10000)
                assert int(wait_res.result) == 0
                exit_res = get_exit_code_process(child_proc)
                assert exit_res.result is True and exit_res.exit_code == 0

                out_buf = bytearray(256)
                peek = peek_named_pipe(stdio_pipe.h_read_pipe, out_buf)
                assert peek.result is True and peek.bytes_read > 0
                captured = bytes(out_buf[: peek.bytes_read]).decode("utf-8", errors="replace")
                assert "dynwinrt-win32-py-stdout" in captured, f"Unexpected stdout: {captured!r}"
            finally:
                child_thread.close()
                child_proc.close()

            if check_closed_and_failure:
                # Closing a borrowed handle retained by STARTUPINFOW must fail closed before dispatch.
                stdio_pipe.h_write_pipe.close()
                after_close_pi = create_process_information()
                try:
                    create_process_w(
                        None, cmd, None, None, True, 0x08000000, None, redirected_si, after_close_pi
                    )
                    raise AssertionError("Expected closed borrowed handle in STARTUPINFOW to fail")
                except (RuntimeError, ValueError, OSError) as exc:
                    assert "closed" in str(exc).lower(), f"Unexpected error: {exc}"

                # Failed CreateProcessW keeps output fields unavailable.
                failed_pi = create_process_information()
                failed_call = create_process_w(
                    None,
                    "dynwinrt-definitely-missing-executable.exe",
                    None,
                    None,
                    False,
                    0x08000000,
                    None,
                    create_startup_info_w(),
                    failed_pi,
                )
                assert failed_call.result is False
                for reader in (get_process_information_process_id, take_process_information_process):
                    try:
                        reader(failed_pi)
                        raise AssertionError("Expected failed PROCESS_INFORMATION access to fail")
                    except (RuntimeError, ValueError, OSError) as exc:
                        assert "failed" in str(exc).lower(), f"Unexpected error: {exc}"
        finally:
            if not stdio_pipe.h_write_pipe.closed:
                stdio_pipe.h_write_pipe.close()
            stdio_pipe.h_read_pipe.close()

    # Warm up one-time OS / CSRSS lazy handles before measuring leak delta.
    run_redirected_process_once(check_closed_and_failure=True)
    gc.collect()
    handles_before = current_handle_count()
    for _ in range(3):
        run_redirected_process_once(check_closed_and_failure=True)
    gc.collect()
    handles_after = current_handle_count()
    assert handles_after == handles_before, (
        f"CreateProcessW leaked {handles_after - handles_before} handles across 3 runs "
        f"(before={handles_before}, after={handles_after})"
    )
    print("[win32-py] CreateProcessW stdio redirection, closed-handle check, and 0 handle leak passed")

    # 4. DPAPI CryptProtectData / CryptUnprotectData with repeated reuse of the SAME input blob
    plaintext = b"dynwinrt-dpapi-secret-payload-win32-py"
    entropy = b"dynwinrt-entropy-salt-py"
    data_in = create_crypt_integer_blob(data=plaintext)
    entropy_blob = create_crypt_integer_blob(data=entropy)

    for iteration in range(2):
        cipher_out = create_crypt_integer_blob()
        protected = crypt_protect_data(
            data_in,
            f"dynwinrt-dpapi-py-{iteration}",
            entropy_blob,
            None,
            0x1,  # CRYPTPROTECT_UI_FORBIDDEN
            cipher_out,
        )
        assert protected.result is True, f"CryptProtectData failed: {protected.last_error}"
        ciphertext = take_crypt_integer_blob_data(cipher_out)
        assert isinstance(ciphertext, bytes) and len(ciphertext) > 0
        assert take_crypt_integer_blob_data(cipher_out) is None

        cipher_in = create_crypt_integer_blob(data=ciphertext)
        plain_out = create_crypt_integer_blob()
        unprotected = crypt_unprotect_data(cipher_in, entropy_blob, None, 0x1, plain_out)
        assert unprotected.result is True, f"CryptUnprotectData failed: {unprotected.last_error}"
        assert unprotected.data_descr == f"dynwinrt-dpapi-py-{iteration}"
        recovered = take_crypt_integer_blob_data(plain_out)
        assert recovered == plaintext
        assert take_crypt_integer_blob_data(plain_out) is None
    print("[win32-py] DPAPI round-trip with repeated input CRYPT_INTEGER_BLOB reuse passed")

    # 5. FreeWith owned double-pointer string outputs: SHGetKnownFolderPath, StringFromCLSID, ConvertSidToStringSidW
    folder_id_windows = guid_to_bytes("{F38BF404-1D43-42F2-9305-67DE0B28FC23}")
    folder_id_system = guid_to_bytes("{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}")
    win_folder = sh_get_known_folder_path(folder_id_windows, 0, None)
    assert win_folder.status == 0 and isinstance(win_folder.path, str)
    assert Path(win_folder.path).is_dir()
    if os.environ.get("SystemRoot"):
        assert win_folder.path.lower() == os.environ["SystemRoot"].lower()

    sys_folder = sh_get_known_folder_path(folder_id_system, 0, None)
    assert sys_folder.status == 0 and isinstance(sys_folder.path, str)
    assert Path(sys_folder.path).is_dir()

    clsid_res = string_from_clsid(folder_id_windows)
    assert clsid_res.status == 0
    assert clsid_res.value == "{F38BF404-1D43-42F2-9305-67DE0B28FC23}"

    everyone_sid = bytes(
        [0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00]
    )
    sid_res = convert_sid_to_string_sid_w(everyone_sid)
    assert sid_res.result is True
    assert sid_res.string_sid == "S-1-1-0"
    print("[win32-py] FreeWith SHGetKnownFolderPath, StringFromCLSID, and ConvertSidToStringSidW passed")

    # 6. SHELLEXECUTEINFOW/A allowed_bits + bool + evil int-subclass rejection before dispatch
    assert create_shell_execute_info_w(
        mask=0x40 | 0x400 | 0x4000, verb="open", file="cmd.exe", show=0
    )
    assert create_shell_execute_info_a(
        mask=0x40 | 0x400, verb="open", file="cmd.exe", show=0
    )
    try:
        create_shell_execute_info_a(mask=0x4000)  # SEE_MASK_UNICODE disallowed on ANSI
        raise AssertionError("Expected SEE_MASK_UNICODE to fail on ANSI")
    except ValueError:
        pass

    for bad_mask in (
        0x00000001,  # SEE_MASK_CLASSNAME
        0x00000003,  # SEE_MASK_CLASSKEY
        0x00000004,  # SEE_MASK_IDLIST
        0x0000000C,  # SEE_MASK_INVOKEIDLIST
        0x00000010,  # SEE_MASK_ICON
        0x00000020,  # SEE_MASK_HOTKEY
        0x00200000,  # SEE_MASK_HMONITOR
        0x08000000,  # SEE_MASK_FLAG_HINST_IS_SITE
        0x80000000,
        -1,
    ):
        try:
            create_shell_execute_info_w(mask=bad_mask)
            raise AssertionError(f"Expected bad mask {bad_mask:#x} to raise ValueError")
        except ValueError:
            pass

    for bad_bool in (True, False):
        try:
            create_shell_execute_info_w(mask=bad_bool)
            raise AssertionError(f"Expected bool mask {bad_bool!r} to raise TypeError")
        except TypeError:
            pass

    class EvilMaskInt(int):
        def __and__(self, other: int) -> int:
            return 0

        def __lt__(self, other: int) -> bool:
            return False

        def __gt__(self, other: int) -> bool:
            return False

        def __int__(self) -> int:
            return 0

    try:
        create_shell_execute_info_w(mask=EvilMaskInt(0x00000004))
        raise AssertionError("Expected evil int subclass with disallowed bit to fail")
    except ValueError:
        pass
    print("[win32-py] SHELLEXECUTEINFOW/A allowed_bits, bool, and evil int-subclass checks passed")

    # 7. CreateFileW + asyncio.run overlapped write_file_async / read_file_async (EOF + Task cancellation)
    with temp_directory("dynwinrt_win32_io_") as tmp:
        async_path = tmp / "overlapped.tmp"

        async def run_async_io() -> None:
            file_call = create_file_w(
                str(async_path),
                0xC0000000,  # GENERIC_READ | GENERIC_WRITE
                0,
                None,
                2,  # CREATE_ALWAYS
                0x40000080,  # FILE_FLAG_OVERLAPPED | FILE_ATTRIBUTE_NORMAL
                None,
            )
            assert file_call.result is not None, f"CreateFileW failed: {file_call.last_error}"
            payload = b"dynwinrt-win32-py-overlapped-payload"
            with file_call.result as async_file:
                written = await asyncio.wait_for(
                    write_file_async(async_file, payload, 0), timeout=10.0
                )
                assert written == len(payload)

                received = bytearray(len(payload))
                nread = await asyncio.wait_for(
                    read_file_async(async_file, received, 0), timeout=10.0
                )
                assert nread == len(payload)
                assert bytes(received) == payload

                eof = await asyncio.wait_for(
                    read_file_async(async_file, bytearray(1), len(payload)), timeout=10.0
                )
                assert eof == 0

            # Closed handle fails cleanly.
            try:
                await read_file_async(file_call.result, bytearray(1), 0)
                raise AssertionError("Expected closed file read_file_async to fail")
            except (RuntimeError, ValueError, OSError) as exc:
                assert "closed" in str(exc).lower()

            # Pending overlapped named-pipe read + asyncio Task cancellation.
            pipe_name = rf"\\.\pipe\dynwinrt-win32-py-cancel-{os.getpid()}-{uuid.uuid4().hex}"
            server = create_named_pipe_w(
                pipe_name,
                0x00000003 | 0x40000000,  # PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED
                0,  # PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT
                1,
                4096,
                4096,
                0,
                None,
            )
            assert server is not None
            try:
                client_call = create_file_w(
                    pipe_name,
                    0xC0000000,  # GENERIC_READ | GENERIC_WRITE
                    0,
                    None,
                    3,  # OPEN_EXISTING
                    0x40000000,  # FILE_FLAG_OVERLAPPED
                    None,
                )
                assert client_call.result is not None, (
                    f"CreateFileW named pipe failed: {client_call.last_error}"
                )
                with client_call.result as client:
                    pending = asyncio.create_task(read_file_async(client, bytearray(16), 0))
                    deadline = time.monotonic() + 5.0
                    while not client.active and time.monotonic() < deadline:
                        await asyncio.sleep(0.01)
                    assert client.active is True, "Named-pipe read did not enter ERROR_IO_PENDING"
                    assert client.busy is True
                    try:
                        client.close()
                        raise AssertionError("Expected close() while async I/O pending to fail")
                    except (RuntimeError, ValueError, OSError):
                        pass

                    pending.cancel()
                    try:
                        await asyncio.wait_for(pending, timeout=10.0)
                        raise AssertionError("Expected CancelledError after task.cancel()")
                    except asyncio.CancelledError:
                        pass

                    assert client.active is False
                    assert client.busy is False
                    try:
                        await asyncio.wait_for(read_file_async(client, bytearray(16), 0), 0.05)
                    except TimeoutError:
                        pass
                    else:
                        raise AssertionError("Expected pending read to time out")
                assert client.closed
            finally:
                server.close()

        asyncio.run(run_async_io())

        # 8. FindFirstFileW + FindClose sentinel cleanup
        probe_file = tmp / "find_probe.txt"
        probe_file.write_text("hello", encoding="utf-8")

        find_data = WIN32_FIND_DATAW()
        missing_find = find_first_file_w(str(tmp / "definitely_missing_*.xyz"), find_data)
        assert missing_find.result is None
        assert missing_find.last_error in (2, 3)

        found = find_first_file_w(str(probe_file), find_data)
        assert isinstance(found.result, DynWin32Resource)
        assert find_data.c_file_name_text == "find_probe.txt"
        closed_find = find_close(found.result)
        assert closed_find.result is True
        assert found.result.closed is True

        found_ctx = find_first_file_w(str(probe_file), find_data)
        assert isinstance(found_ctx.result, DynWin32Resource)
        with found_ctx.result as handle:
            assert handle.closed is False
        assert found_ctx.result.closed is True
    print("[win32-py] asyncio overlapped I/O (EOF + cancellation) and FindFirstFileW/FindClose passed")

    # 9. Borrowed COM interop via CoIsHandlerConnected
    with RoApartment(RO_INIT_MULTITHREADED):
        factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
        try:
            connected = co_is_handler_connected(factory)
            assert isinstance(connected, bool)
        finally:
            factory.release()
    print("[win32-py] CoIsHandlerConnected borrowed COM interop passed")
    print("PASS win32-py returns")


if __name__ == "__main__":
    main()
