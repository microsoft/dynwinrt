# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Time stock Windows COM calls using the E2E suite's native object factories."""

import os
import subprocess
import sys
from pathlib import Path
from statistics import median
from tempfile import TemporaryDirectory
from time import perf_counter_ns

from bench_generated import resolve_codegen
from dynwinrt.com import COINIT_APARTMENTTHREADED, ComApartment, from_capsule, project_as
from dynwinrt.com.abi import co_create_instance, co_get_malloc


def measure(name, call, expected=None):
    samples = []
    for _ in range(5):
        for _ in range(500):
            call()
        actual = call()
        if actual != expected:
            raise AssertionError(f"{name}: expected {expected!r}, got {actual!r}")
        start = perf_counter_ns()
        for _ in range(10_000):
            call()
        samples.append((perf_counter_ns() - start) / 10_000)
    print(f"{name}: {median(samples):.1f} ns")


def run(output):
    codegen, _ = resolve_codegen(None)
    subprocess.run([
        *codegen, "generate", "--lang", "py",
        "--winmd", os.environ["DYNWINRT_WIN32_WINMD"], "--output", output,
        "--class-name", "Windows.Win32.System.Com.IStream,Windows.Win32.System.Com.IMalloc,"
        "Windows.Win32.UI.Shell.IShellLinkW,Windows.Win32.UI.Shell.TaskbarList,"
        "Windows.Win32.UI.Shell.ITaskbarList3,Windows.Win32.UI.Shell.PropertiesSystem.IPropertyStore",
    ], check=True)
    sys.path[:0] = [output, str(Path("tests/e2e/runners/com_py").resolve())]
    from com import (
        IMalloc, IPropertyStore, IShellLinkW, IStream, ITaskbarList3, SHOW_WINDOW_CMD,
        STREAM_SEEK, TaskbarList,
    )
    from property_store import CLSID_SHELL_LINK, _create_memory_property_store
    from stream import _create_stream_on_hglobal

    with ComApartment(COINIT_APARTMENTTHREADED):
        with (
            from_capsule(_create_stream_on_hglobal(), name="ole32.IStream", adopt=True) as raw,
            project_as(raw, IStream) as stream,
        ):
            measure("revert", stream.revert)
            measure("commit", lambda: stream.commit(0))
            measure("set_size", lambda: stream.set_size(64))
            measure("seek", lambda: stream.seek(0, STREAM_SEEK.STREAM_SEEK_SET), 0)
        with (
            co_create_instance(CLSID_SHELL_LINK, IShellLinkW.IID) as raw,
            IShellLinkW.from_value(raw) as link,
        ):
            measure("set_hotkey", lambda: link.set_hotkey(0x0241))
            measure("set_show_cmd", lambda: link.set_show_cmd(SHOW_WINDOW_CMD.SW_SHOWMAXIMIZED))
            measure("get_hotkey", link.get_hotkey, 0x0241)
        cap = _create_memory_property_store(IPropertyStore.IID.to_string())
        with (
            from_capsule(cap, name="propsys.IPropertyStore", adopt=True) as raw,
            project_as(raw, IPropertyStore) as store,
        ):
            measure("get_count", store.get_count, 0)
            measure("store.commit", store.commit)
        with TaskbarList() as taskbar, taskbar.as_interface(ITaskbarList3) as bar:
            measure("hr_init", bar.hr_init)
        with co_get_malloc() as raw, IMalloc.from_value(raw) as allocator:
            measure("heap_minimize", allocator.heap_minimize)


if __name__ == "__main__":
    with TemporaryDirectory() as temp:
        run(str(Path(temp) / "generated"))
