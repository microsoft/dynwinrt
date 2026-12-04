# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Isolate buffer regressions from pytest's process-lifetime COM initialization."""

import subprocess
import sys

import pytest


@pytest.mark.parametrize("model", [0, 1])
@pytest.mark.parametrize("scope", ["single", "separate"])
@pytest.mark.parametrize("cleanup", ["release", "gc", "apartment"])
def test_from_bytes_apartment_lifetime(model, scope, cleanup):
    script = r"""
import ctypes
import gc
import sys
from dynwinrt import DynWinRTValue, RoApartment

model, scope, cleanup = int(sys.argv[1]), sys.argv[2], sys.argv[3]
get_apartment = ctypes.WinDLL('combase').CoGetApartmentType
get_apartment.argtypes = [ctypes.POINTER(ctypes.c_int), ctypes.POINTER(ctypes.c_int)]
get_apartment.restype = ctypes.c_long
escaped = []

def assert_uninitialized():
    apartment, qualifier = ctypes.c_int(), ctypes.c_int()
    assert get_apartment(ctypes.byref(apartment), ctypes.byref(qualifier)) == -2147221008

def copy_bytes():
    for data in (b'abc', b'', bytearray(b'\x00\x01\xff\x80\x00')):
        expected = bytes(data)
        value = DynWinRTValue.from_bytes(data)
        if isinstance(data, bytearray):
            data[:] = b'\x09' * len(data)
        copied = value.to_bytes()
        if cleanup == 'release':
            value.release()
            assert value.is_released()
        elif cleanup == 'apartment':
            escaped.append(value)
        del value
        gc.collect()
        assert copied == expected

def assert_closed():
    assert_uninitialized()
    assert all(value.is_released() for value in escaped)
    escaped.clear()

assert_uninitialized()
if scope == 'single':
    with RoApartment(model):
        for _ in range(3):
            copy_bytes()
    assert_closed()
else:
    for _ in range(3):
        with RoApartment(model):
            copy_bytes()
        assert_closed()
print('buffer-apartment-clean-exit', flush=True)
"""
    result = subprocess.run(
        [sys.executable, "-X", "faulthandler", "-c", script, str(model), scope, cleanup],
        capture_output=True,
        text=True,
        timeout=45,
        check=False,
    )
    assert result.returncode == 0, (result.returncode, result.stdout, result.stderr)
    assert "buffer-apartment-clean-exit" in result.stdout


@pytest.mark.parametrize("model", [0, 1])
def test_ibuffer_memoryview_blocks_scope_and_apartment_teardown_until_released(model):
    script = r"""
import ctypes
import gc
import sys
from dynwinrt import DynWinRTValue, RoApartment, projected_lifetime_scope

model = int(sys.argv[1])
get_apartment = ctypes.WinDLL('combase').CoGetApartmentType
get_apartment.argtypes = [ctypes.POINTER(ctypes.c_int), ctypes.POINTER(ctypes.c_int)]
get_apartment.restype = ctypes.c_long

def assert_uninitialized():
    apartment, qualifier = ctypes.c_int(), ctypes.c_int()
    assert get_apartment(ctypes.byref(apartment), ctypes.byref(qualifier)) == -2147221008

assert_uninitialized()

# Active memoryview keeps the COM object alive even if the Python value is dropped,
# and refuses both ProjectedLifetimeScope.close() and RoApartment.close() until released.
apt = RoApartment(model)
apt.__enter__()
scope = projected_lifetime_scope()
scope.__enter__()
val = DynWinRTValue.from_bytes(b"hello apartment")
mv = val.as_memoryview()
mv[0] = ord("H")

try:
    scope.close()
except BufferError:
    pass
else:
    raise AssertionError("ProjectedLifetimeScope.close() should fail while memoryview is active")

try:
    apt.close()
except BufferError:
    pass
else:
    raise AssertionError("RoApartment.close() should fail while memoryview is active")

assert bytes(mv) == b"Hello apartment"
del val
gc.collect()
assert bytes(mv) == b"Hello apartment"

mv.release()
scope.close()
apt.close()
assert_uninitialized()
print("memoryview-apartment-clean-exit", flush=True)
"""
    result = subprocess.run(
        [sys.executable, "-X", "faulthandler", "-c", script, str(model)],
        capture_output=True,
        text=True,
        timeout=45,
        check=False,
    )
    assert result.returncode == 0, (result.returncode, result.stdout, result.stderr)
    assert "memoryview-apartment-clean-exit" in result.stdout

