# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""E2E: Flat Win32 Python System.Registry context managers, raw-int rejection, aliases, and HKEY_PERFORMANCE_DATA."""

from __future__ import annotations

from _helpers import setup_generated_imports


def main() -> None:
    setup_generated_imports()

    from dynwinrt.win32 import DynWin32, DynWin32Resource, HKEY
    from dynwinrt.win32.abi import bind as win32_bind
    from win32.windows.win32.system.registry import (
        HKEY_LOCAL_MACHINE,
        HKEY_PERFORMANCE_DATA,
        REG_SAM_FLAGS,
        reg_close_key,
        reg_get_value_a,
        reg_get_value_w,
        reg_open_key_a,
        reg_open_key_ex,
        reg_open_key_ex_a,
        reg_open_key_ex_w,
        reg_open_key_w,
        reg_query_value_ex,
        reg_query_value_ex_a,
        reg_query_value_ex_w,
    )

    assert HKEY_LOCAL_MACHINE == -2147483646
    assert HKEY_PERFORMANCE_DATA == -2147483644
    assert int(REG_SAM_FLAGS.KEY_READ) == 0x20019

    # 1. Context manager lifecycle + ProductName read + raw-int rejection on reg_close_key
    opened = reg_open_key_ex_w(
        HKEY_LOCAL_MACHINE,
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
        0,
        REG_SAM_FLAGS.KEY_READ,
    )
    assert opened.status == 0
    assert isinstance(opened.key, DynWin32Resource)
    assert opened.key.closed is False

    with opened.key as key:
        probe = reg_query_value_ex_w(key, "ProductName", None)
        assert probe.status == 0
        assert probe.data_size is not None and probe.data_size > 0

        data = bytearray(probe.data_size)
        read = reg_query_value_ex_w(key, "ProductName", data)
        assert read.status == 0
        assert read.data_size is not None and read.data_size > 0
        end = read.data_size
        if end >= 2 and data[end - 2 : end] == b"\x00\x00":
            end -= 2
        product_name = bytes(data[:end]).decode("utf-16-le")
        assert "windows" in product_name.lower(), f"Unexpected ProductName: {product_name!r}"

        # Raw int handle (both key.value and predefined HKEY_LOCAL_MACHINE) must be rejected.
        for bad_handle in (key.value, int(HKEY_LOCAL_MACHINE)):
            try:
                reg_close_key(bad_handle)  # type: ignore[arg-type]
                raise AssertionError(f"Expected reg_close_key({bad_handle!r}) to reject raw int")
            except (TypeError, ValueError, OSError):
                pass
        assert key.closed is False
    assert opened.key.closed is True

    # 2. Explicit reg_close_key consumption & missing subkey contract
    explicit = reg_open_key_ex(
        HKEY_LOCAL_MACHINE,
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
        0,
        REG_SAM_FLAGS.KEY_READ,
    )
    assert explicit.status == 0
    assert isinstance(explicit.key, DynWin32Resource)
    closed = reg_close_key(explicit.key)
    assert closed.status == 0
    assert explicit.key.closed is True

    missing = reg_open_key_ex_w(
        HKEY_LOCAL_MACHINE,
        r"SOFTWARE\DynWinRT\DefinitelyMissing",
        0,
        REG_SAM_FLAGS.KEY_READ,
    )
    assert missing.status == 2
    assert missing.key is None

    # 3. RegOpenKeyA/W input-alias sharing vs predefined borrowed key
    zero_ext_hklm = HKEY(0x80000002)
    for open_fn in (reg_open_key_a, reg_open_key_w):
        for sub_key in (None, ""):
            owner = reg_open_key_ex(
                HKEY_LOCAL_MACHINE, "SOFTWARE", 0, REG_SAM_FLAGS.KEY_READ
            ).key
            assert isinstance(owner, DynWin32Resource)
            try:
                res = open_fn(owner, sub_key)
                assert res.status == 0
                assert isinstance(res.key, DynWin32Resource)
                assert res.key.value == owner.value
                res.key.close()
                assert owner.closed is True
                try:
                    reg_query_value_ex(owner, "Missing", None)
                    raise AssertionError("Expected closed owner query to fail")
                except (RuntimeError, ValueError, OSError) as exc:
                    assert "closed" in str(exc).lower()
                res.key.close()  # idempotent
            finally:
                owner.close()

            borrowed = open_fn(zero_ext_hklm, sub_key)
            assert borrowed.status == 0
            assert borrowed.key == 0x80000002

    # 4. RegOpenKeyExA/W predefined signed vs zero-extended vs owned independent handle
    for open_ex in (reg_open_key_ex_a, reg_open_key_ex_w):
        borrowed = open_ex(HKEY_LOCAL_MACHINE, "", 0, REG_SAM_FLAGS.KEY_READ)
        assert borrowed.status == 0
        assert borrowed.key == DynWin32.to_int(DynWin32.handle(HKEY_LOCAL_MACHINE))

        zero_ext = open_ex(zero_ext_hklm, "", 0, REG_SAM_FLAGS.KEY_READ)
        assert zero_ext.status == 0
        assert isinstance(zero_ext.key, DynWin32Resource)
        zero_ext.key.close()
        assert zero_ext.key.closed is True

        owner = reg_open_key_ex(
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
            0,
            REG_SAM_FLAGS.KEY_READ,
        ).key
        assert isinstance(owner, DynWin32Resource)
        with owner:
            independent = open_ex(owner, None, 0, REG_SAM_FLAGS.KEY_READ).key
            assert isinstance(independent, DynWin32Resource)
            independent.close()
            assert owner.closed is False
            assert reg_query_value_ex(owner, "ProductName", None).status == 0

    # 5. HKEY_PERFORMANCE_DATA ERROR_MORE_DATA (234) resize retry with undefined data_size=None
    normal = reg_open_key_ex(
        HKEY_LOCAL_MACHINE,
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
        0,
        REG_SAM_FLAGS.KEY_READ,
    ).key
    assert isinstance(normal, DynWin32Resource)
    close_perf = win32_bind(
        {
            "dll": "advapi32.dll",
            "entry_point": "RegCloseKey",
            "parameters": [{"type": "handle", "direction": "in"}],
            "return_type": "i32",
            "success_rule": "zero",
        }
    )
    try:
        readers = (
            lambda k, n, d: reg_query_value_ex_a(k, n, d),
            lambda k, n, d: reg_query_value_ex(k, n, d),
            lambda k, n, d: reg_get_value_a(k, None, n, 0xFFFF, d),
            lambda k, n, d: reg_get_value_w(k, None, n, 0xFFFF, d),
        )
        for reader in readers:
            for capacity in (1, 64):
                res = reader(HKEY_PERFORMANCE_DATA, "2", bytearray(capacity))
                assert res.status == 234
                assert res.data_size is None

            succeeded = False
            capacity = 64 * 1024
            while capacity <= 64 * 1024 * 1024:
                buf = bytearray(capacity)
                res = reader(HKEY_PERFORMANCE_DATA, "2", buf)
                if res.status == 234:
                    assert res.data_size is None
                    capacity *= 2
                    continue
                assert res.status == 0
                assert res.data_size is not None and 0 < res.data_size <= capacity
                assert bytes(buf[:8]).decode("utf-16-le") == "PERF"
                succeeded = True
                break
            assert succeeded, "HKEY_PERFORMANCE_DATA resize retry did not succeed"

            probe = reader(normal, "ProductName", None)
            assert probe.status == 0
            assert probe.data_size is not None and probe.data_size > 1
            small = reader(normal, "ProductName", bytearray(1))
            assert small.status == 234
            assert small.data_size is not None and small.data_size > 1
            full = reader(normal, "ProductName", bytearray(probe.data_size))
            assert full.status == 0
            assert full.data_size is not None and 0 < full.data_size <= probe.data_size
    finally:
        normal.close()
        perf_close_res = close_perf.invoke([DynWin32.handle(HKEY_PERFORMANCE_DATA)])
        assert perf_close_res.return_value is not None
        assert DynWin32.to_int(perf_close_res.return_value) == 0

    print("PASS win32-py registry")


if __name__ == "__main__":
    main()
