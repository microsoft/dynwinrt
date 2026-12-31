# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Measure generated flat Win32 calls with the same sampling as bench_win32.mjs."""

import os
from pathlib import Path
from statistics import median
import subprocess
import sys
from tempfile import TemporaryDirectory
from time import perf_counter_ns

from bench_generated import resolve_codegen


def measure(name, call, check):
    samples = []
    for _ in range(5):
        for _ in range(500):
            call()
        actual = call()
        if type(actual) is not int or not check(actual):
            raise AssertionError(f"{name}: unexpected result {actual!r}")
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
        "--class-name", "Windows.Win32.System.Threading.Apis,Windows.Win32.System.SystemInformation.Apis",
    ], check=True)
    sys.path.insert(0, output)
    from win32.windows.win32.system.system_information import get_tick_count64
    from win32.windows.win32.system.threading import (
        get_current_process, get_current_process_id, get_current_thread, get_current_thread_id,
    )

    measure("get_current_process_id", get_current_process_id, lambda v: v == os.getpid())
    measure("get_current_thread_id", get_current_thread_id, lambda v: v > 0)
    measure("get_tick_count64", get_tick_count64, lambda v: v > 0)
    measure("get_current_process", get_current_process, lambda v: v == 2 * sys.maxsize + 1)
    measure("get_current_thread", get_current_thread, lambda v: v == 2 * sys.maxsize)


if __name__ == "__main__":
    with TemporaryDirectory() as output:
        run(str(Path(output) / "generated"))
