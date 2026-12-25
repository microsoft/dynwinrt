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


@pytest.mark.parametrize("model", [0, 1])
def test_memory_buffer_and_reference_memoryview_apartment_teardown(model):
    script = r"""
import ctypes
import gc
import sys
from dynwinrt import (
    DynWinRTMethodSig,
    DynWinRTType,
    DynWinRTValue,
    RoApartment,
    WinGUID,
    get_runtime_diagnostics,
    projected_lifetime_scope,
)

model = int(sys.argv[1])
get_apartment = ctypes.WinDLL('combase').CoGetApartmentType
get_apartment.argtypes = [ctypes.POINTER(ctypes.c_int), ctypes.POINTER(ctypes.c_int)]
get_apartment.restype = ctypes.c_long

def assert_uninitialized():
    apartment, qualifier = ctypes.c_int(), ctypes.c_int()
    assert get_apartment(ctypes.byref(apartment), ctypes.byref(qualifier)) == -2147221008

assert_uninitialized()

iid_factory = WinGUID.parse('fbc4dd2b-245b-11e4-af98-689423260cf8')
iid_mem_buf = WinGUID.parse('fbc4dd2a-245b-11e4-af98-689423260cf8')
iid_closable = WinGUID.parse('30d5a829-7fa4-4026-83bb-d75bae4ea99e')
factory_t = DynWinRTType.register_interface('IMemoryBufferFactory', iid_factory).add_method(
    'Create', DynWinRTMethodSig().add_in(DynWinRTType.u32_type()).add_out(DynWinRTType.object())
)
mem_t = DynWinRTType.register_interface('IMemoryBuffer', iid_mem_buf).add_method(
    'CreateReference', DynWinRTMethodSig().add_out(DynWinRTType.object())
)
close_t = DynWinRTType.register_interface('IClosable', iid_closable).add_method(
    'Close', DynWinRTMethodSig()
)

apt = RoApartment(model)
apt.__enter__()
scope = projected_lifetime_scope()
scope.__enter__()

factory = DynWinRTValue.activation_factory('Windows.Foundation.MemoryBuffer').cast(iid_factory)
mem = factory_t.method(6).invoke(factory, [DynWinRTValue.from_u32(32)])
ref = mem_t.method(6).invoke(mem.cast(iid_mem_buf), [])
mv_mem = mem.as_memoryview()
mv_ref = ref.as_memoryview()
assert get_runtime_diagnostics().winrt.memory_buffer_pins == 2
mv_mem[:4] = b'WAVE'
assert bytes(mv_ref[:4]) == b'WAVE'

for fn in (
    lambda: close_t.method(6).invoke(ref.cast(iid_closable), []),
    lambda: close_t.method(6).invoke(mem.cast(iid_closable), []),
    scope.close,
    apt.close,
):
    try:
        fn()
    except BufferError:
        pass
    else:
        raise AssertionError('expected BufferError while memoryview is active')

mv_mem.release()
assert get_runtime_diagnostics().winrt.memory_buffer_pins == 1
# Only mv_ref remains active; parent mem.close() must STILL fail closed!
try:
    close_t.method(6).invoke(mem.cast(iid_closable), [])
except BufferError:
    pass
else:
    raise AssertionError('parent mem.close() should fail while child ref memoryview is active')

mv_ref.release()
assert get_runtime_diagnostics().winrt.memory_buffer_pins == 0
close_t.method(6).invoke(ref.cast(iid_closable), [])
close_t.method(6).invoke(mem.cast(iid_closable), [])
scope.close()
apt.close()
gc.collect()
assert_uninitialized()
print('imemorybuffer-apartment-clean-exit', flush=True)
"""
    result = subprocess.run(
        [sys.executable, "-X", "faulthandler", "-c", script, str(model)],
        capture_output=True,
        text=True,
        timeout=45,
        check=False,
    )
    assert result.returncode == 0, (result.returncode, result.stdout, result.stderr)
    assert "imemorybuffer-apartment-clean-exit" in result.stdout


def test_leaked_memoryviews_survive_interpreter_finalization_cleanly():
    script = r"""
from dynwinrt import DynWinRTArray, DynWinRTMethodSig, DynWinRTType, DynWinRTValue, WinGUID

iid_factory = WinGUID.parse('fbc4dd2b-245b-11e4-af98-689423260cf8')
iid_mem_buf = WinGUID.parse('fbc4dd2a-245b-11e4-af98-689423260cf8')
factory_t = DynWinRTType.register_interface('IMemoryBufferFactory', iid_factory).add_method(
    'Create', DynWinRTMethodSig().add_in(DynWinRTType.u32_type()).add_out(DynWinRTType.object())
)
mem_t = DynWinRTType.register_interface('IMemoryBuffer', iid_mem_buf).add_method(
    'CreateReference', DynWinRTMethodSig().add_out(DynWinRTType.object())
)
factory = DynWinRTValue.activation_factory('Windows.Foundation.MemoryBuffer').cast(iid_factory)
mem = factory_t.method(6).invoke(factory, [DynWinRTValue.from_u32(16)])
ref = mem_t.method(6).invoke(mem.cast(iid_mem_buf), [])
# Intentionally keep views alive at module scope through Py_IsFinalizing() teardown.
LEAKED_MEM_VIEW = mem.as_memoryview()
LEAKED_REF_VIEW = ref.as_memoryview()
LEAKED_ARR_VIEW = memoryview(DynWinRTArray.from_i32_values([1, 2, 3, 4]))
LEAKED_MEM_VIEW[0] = 0x55
assert LEAKED_REF_VIEW[0] == 0x55
assert LEAKED_ARR_VIEW[2] == 3
print('finalization-safe', flush=True)
"""
    result = subprocess.run(
        [sys.executable, "-X", "faulthandler", "-c", script],
        capture_output=True,
        text=True,
        timeout=45,
        check=False,
    )
    assert result.returncode == 0, (result.returncode, result.stdout, result.stderr)
    assert "finalization-safe" in result.stdout

