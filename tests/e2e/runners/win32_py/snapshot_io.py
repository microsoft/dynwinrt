# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Exercise generated ToolHelp, named-pipe and directory notification APIs."""

import asyncio
from contextlib import asynccontextmanager
import os
from pathlib import Path
import struct
from uuid import uuid4

from _helpers import setup_generated_imports, temp_directory

setup_generated_imports()

from win32.windows.win32.storage.file_system import create_file_w, read_directory_changes_w_async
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


def owned(call):
    assert call.result is not None, f"Expected a managed handle, LastError={call.last_error}"
    return call.result


def check_snapshot() -> None:
    # Unknown flag bits alone can be ignored. Also request modules for an invalid PID.
    invalid = create_toolhelp32_snapshot(0xFFFFFFFF, 0xFFFFFFFF)
    assert invalid.result is None and invalid.last_error == 87  # ERROR_INVALID_PARAMETER
    with owned(create_toolhelp32_snapshot(2, 0)) as snapshot:  # TH32CS_SNAPPROCESS
        entry = PROCESSENTRY32W(dw_size=PROCESSENTRY32W.SIZE)
        assert process32_first_w(snapshot, entry).result
        found = False
        while True:
            if entry.th32_process_id == os.getpid():
                found = True
            following = process32_next_w(snapshot, entry)
            if not following.result:
                assert following.last_error == 18  # ERROR_NO_MORE_FILES
                break
        assert found, "Current process missing from snapshot"
    snapshot.close()
    assert snapshot.closed


@asynccontextmanager
async def pending_operation(handle, operation):
    task = asyncio.create_task(operation)
    try:
        async with asyncio.timeout(5):
            while not handle.active:
                if task.done():
                    await task
                    raise AssertionError("Operation completed before entering pending state")
                await asyncio.sleep(0.01)
        assert handle.busy
        yield task
    finally:
        if not task.done():
            task.cancel()
            await asyncio.gather(task, return_exceptions=True)
        assert not handle.active and not handle.busy


async def check_cancellation(handle, task, mode: str) -> None:
    try:
        handle.close()
    except (RuntimeError, ValueError, OSError):
        assert not handle.closed
    else:
        raise AssertionError("Close while I/O was pending unexpectedly succeeded")
    if mode == "timeout":
        try:
            await asyncio.wait_for(task, 0.05)
        except TimeoutError:
            assert task.cancelled()
            return
        raise AssertionError("Pending operation unexpectedly succeeded")
    task.cancel()
    try:
        await task
    except asyncio.CancelledError:
        assert task.cancelled()
    else:
        raise AssertionError("Cancelled operation unexpectedly succeeded")


async def check_pipe(mode: str) -> None:
    name = rf"\\.\pipe\dynwinrt-{uuid4()}"

    def open_client():
        return owned(create_file_w(name, 0xC0000000, 0, None, 3, 0, None))

    # PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED, PIPE_REJECT_REMOTE_CLIENTS
    def open_server():
        server = create_named_pipe_w(name, 0x40000003, 8, 1, 4096, 4096, 0, None)
        assert server is not None
        return server

    with open_server() as pipe:
        if mode == "early":
            with open_client():
                assert await connect_named_pipe_async(pipe) is None
                assert disconnect_named_pipe(pipe).result
        else:
            async with pending_operation(pipe, connect_named_pipe_async(pipe)) as task:
                if mode in ("cancel", "timeout"):
                    await check_cancellation(pipe, task, mode)
                else:
                    with open_client():
                        assert await task is None
                        assert disconnect_named_pipe(pipe).result
    assert pipe.closed
    if mode in ("cancel", "timeout"):
        open_server().close()  # Only one instance of this name is allowed.


async def watch(file: Path, notify_filter: int, action: int | str) -> None:
    # FILE_LIST_DIRECTORY, all sharing, OPEN_EXISTING, OVERLAPPED | BACKUP_SEMANTICS
    with owned(create_file_w(str(file.parent), 1, 7, None, 3, 0x42000000, None)) as directory:
        buffer = bytearray(b"\xa5" * 4096)
        operation = read_directory_changes_w_async(directory, buffer, False, notify_filter)
        async with pending_operation(directory, operation) as task:
            if isinstance(action, str):
                await check_cancellation(directory, task, action)
                assert buffer == b"\xa5" * len(buffer)
            else:
                with file.open("ab") as stream:
                    stream.write(b"change")
                size, overflow = await task
                assert overflow is False and 12 <= size <= len(buffer)
                assert buffer[size:] == b"\xa5" * (len(buffer) - size)
                _, actual_action, length = struct.unpack_from("<III", buffer)
                assert actual_action == action
                assert 12 + length <= size
                assert buffer[12 : 12 + length].decode("utf-16-le") == file.name
    assert directory.closed


async def main() -> None:
    check_snapshot()
    loop = asyncio.get_running_loop()
    errors = []
    loop.set_exception_handler(lambda _, context: errors.append(context))
    for mode in ("early", "pending", "cancel", "timeout"):
        await asyncio.wait_for(check_pipe(mode), timeout=10)
    with temp_directory("dynwinrt-watch-") as directory:
        file = directory / "change-Ω.txt"
        await asyncio.wait_for(watch(file, 1, 1), timeout=10)  # FILE_ACTION_ADDED
        await asyncio.wait_for(watch(file, 0x10, 3), timeout=10)  # FILE_ACTION_MODIFIED
        for mode in ("cancel", "timeout"):
            await asyncio.wait_for(watch(file, 1, mode), timeout=10)
    await asyncio.sleep(0)
    assert not errors, f"Unexpected asyncio errors (duplicate settlement?): {errors}"
    print("PASS win32-py snapshot enumeration, named pipes and directory notifications")


if __name__ == "__main__":
    asyncio.run(main())
