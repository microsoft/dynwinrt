# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""E2E: Flat Win32 Python 3-layer isolation, Unicode aliases, and --emit-wheel smoke test."""

from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess
import sys

from _helpers import setup_generated_imports, temp_directory


def check_root_and_tier_isolation() -> None:
    # Verify in a completely fresh interpreter that importing root `dynwinrt`
    # exposes zero Win32 symbols and does not bind `dynwinrt.win32`.
    probe = r"""
import dynwinrt

forbidden_root = (
    "win32",
    "DynWin32",
    "DynWin32Resource",
    "DynWin32NativeStruct",
    "DynWin32SubsystemContext",
    "DynWin32OverlappedOperation",
    "DynWin32CallError",
    "DynWin32CleanupFailure",
    "DynWin32Value",
    "DynWin32Function",
    "DynWin32Unsafe",
    "Win32Subsystem",
    "init_winsock",
    "init_gdi_plus",
    "init_media_foundation",
)
for name in forbidden_root:
    assert name not in getattr(dynwinrt, "__all__", ()), f"root __all__ leaked {name}"
    assert not hasattr(dynwinrt, name), f"root dynwinrt leaked {name}"

import dynwinrt.com as com
import dynwinrt.win32 as win32
from dynwinrt.win32 import DynWin32

assert win32.HANDLE is com.HANDLE
assert win32.HKEY is com.HKEY
assert win32.HWND is com.HWND

forbidden_safe = (
    "unsafe",
    "DynWin32Unsafe",
    "DynWin32Function",
    "DynWin32CallResult",
    "bind",
    "bind_unsafe",
    "raw_pointer",
    "pointer_address",
    "mark_legacy",
    "initialize_mapi_utilities",
)
for name in forbidden_safe:
    assert name not in win32.__all__, f"dynwinrt.win32.__all__ leaked {name}"
    assert not hasattr(win32, name), f"dynwinrt.win32 leaked {name}"
    assert not hasattr(DynWin32, name), f"DynWin32 leaked {name}"

print("ISOLATION_OK")
"""
    res = subprocess.run(
        [sys.executable, "-c", probe],
        capture_output=True,
        text=True,
        check=False,
        timeout=30,
    )
    assert res.returncode == 0, f"Isolation subprocess failed:\n{res.stdout}\n{res.stderr}"
    assert "ISOLATION_OK" in res.stdout


def check_generated_boundary_and_aliases(generated_root: Path) -> None:
    win32_dir = generated_root / "win32"
    assert win32_dir.is_dir(), f"Missing generated win32 directory: {win32_dir}"
    assert (win32_dir / "py.typed").is_file(), "Missing win32/py.typed marker"

    checked_files = 0
    for path in sorted(win32_dir.rglob("*.py*")):
        if path.suffix not in (".py", ".pyi"):
            continue
        text = path.read_text(encoding="utf-8")
        assert "dynwinrt.win32.unsafe" not in text, (
            f"Safe generated module {path} must never reference dynwinrt.win32.unsafe"
        )
        if path.suffix == ".pyi":
            assert "dynwinrt.win32.abi" not in text, (
                f"Public stub {path} must never expose dynwinrt.win32.abi"
            )
        checked_files += 1
    assert checked_files > 0

    from win32.windows.win32.storage.file_system import (
        create_file,
        create_file_w,
        find_first_file,
        find_first_file_w,
    )
    from win32.windows.win32.system.registry import (
        HKEY_LOCAL_MACHINE,
        REG_SAM_FLAGS,
        reg_get_value,
        reg_get_value_w,
        reg_open_key_ex,
        reg_open_key_ex_w,
        reg_query_value_ex,
        reg_query_value_ex_w,
    )
    from win32.windows.win32.system.system_information import (
        create_systemtime,
        get_tick_count,
        get_tick_count64,
    )
    from win32.windows.win32.system.threading import create_process, create_process_w
    from win32.windows.win32.ui.shell import shell_execute_ex, shell_execute_ex_w
    from dynwinrt.win32 import DynWin32Resource

    assert isinstance(get_tick_count(), int)
    assert isinstance(get_tick_count64(), int)
    assert callable(create_systemtime)

    # Unicode aliases must reference the exact W entrypoints.
    assert reg_open_key_ex is reg_open_key_ex_w
    assert reg_query_value_ex is reg_query_value_ex_w
    assert reg_get_value is reg_get_value_w
    assert create_file is create_file_w
    assert find_first_file is find_first_file_w
    assert create_process is create_process_w
    assert shell_execute_ex is shell_execute_ex_w

    opened = reg_open_key_ex(
        HKEY_LOCAL_MACHINE,
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
        0,
        REG_SAM_FLAGS.KEY_READ,
    )
    assert opened.status == 0
    assert isinstance(opened.key, DynWin32Resource)
    with opened.key as key:
        probe = reg_query_value_ex(key, "ProductName", None)
        assert probe.status == 0
        assert probe.data_size is not None and probe.data_size > 0
        buf = bytearray(probe.data_size)
        read = reg_query_value_ex(key, "ProductName", buf)
        assert read.status == 0
        assert read.data_size is not None and read.data_size > 0
        assert "Windows" in bytes(buf[: read.data_size]).decode("utf-16-le").rstrip("\x00")


def check_emitted_wheel_install_and_import(generated_root: Path) -> None:
    dist_dir = generated_root / "dist"
    wheels = sorted(dist_dir.glob("*.whl")) if dist_dir.is_dir() else []
    assert len(wheels) == 1, f"Expected exactly 1 emitted wheel in {dist_dir}, found {wheels}"
    wheel = wheels[0]

    stamp = json.loads((generated_root / ".dynwinrt-generator.json").read_text(encoding="utf-8"))
    import_name = stamp["layout"]["import_name"]
    assert isinstance(import_name, str) and import_name.isidentifier()

    with temp_directory("dynwinrt_win32_whl_") as tmp:
        install_target = tmp / "site"
        install = subprocess.run(
            [
                sys.executable,
                "-m",
                "pip",
                "install",
                "--no-deps",
                "--no-index",
                "--quiet",
                "--target",
                str(install_target),
                str(wheel),
            ],
            capture_output=True,
            text=True,
            check=False,
            timeout=120,
        )
        assert install.returncode == 0, (
            f"pip install --target failed for {wheel}:\n{install.stdout}\n{install.stderr}"
        )

        # Verify installed wheel imports and calls real Win32 APIs in isolation
        # without `<generated_root>` on sys.path.
        smoke = f"""
from dynwinrt.win32 import DynWin32Resource
import {import_name}
from {import_name}.win32.windows.win32.system.system_information import (
    get_tick_count64,
)
from {import_name}.win32.windows.win32.system.registry import (
    HKEY_LOCAL_MACHINE,
    REG_SAM_FLAGS,
    reg_open_key_ex,
    reg_open_key_ex_w,
    reg_query_value_ex_w,
)

assert reg_open_key_ex is reg_open_key_ex_w
ticks = get_tick_count64()
assert isinstance(ticks, int) and ticks >= 0
opened = reg_open_key_ex_w(
    HKEY_LOCAL_MACHINE,
    r"SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion",
    0,
    REG_SAM_FLAGS.KEY_READ,
)
assert opened.status == 0
assert isinstance(opened.key, DynWin32Resource)
with opened.key as key:
    probe = reg_query_value_ex_w(key, "ProductName", None)
    assert probe.status == 0 and probe.data_size and probe.data_size > 0
print("WHEEL_SMOKE_OK")
"""
        env = os.environ.copy()
        env["PYTHONPATH"] = str(install_target)
        res = subprocess.run(
            [sys.executable, "-c", smoke],
            cwd=str(tmp),
            env=env,
            capture_output=True,
            text=True,
            check=False,
            timeout=60,
        )
        assert res.returncode == 0, f"Wheel import smoke failed:\n{res.stdout}\n{res.stderr}"
        assert "WHEEL_SMOKE_OK" in res.stdout


def main() -> None:
    generated_root = setup_generated_imports()
    check_root_and_tier_isolation()
    check_generated_boundary_and_aliases(generated_root)
    check_emitted_wheel_install_and_import(generated_root)
    print("PASS win32-py contracts: 3-layer isolation, Unicode aliases, and --emit-wheel smoke")


if __name__ == "__main__":
    main()
