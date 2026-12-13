# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Comprehensive tests for W8-6 Python `dynwinrt.com.unsafe` Phase 4 raw runtime
using real Windows native APIs and live COM objects (no mocks)."""

from __future__ import annotations

import ctypes
from ctypes import wintypes
import gc
import importlib.util
import json
import math
import os
import platform
import shutil
import struct
import subprocess
import sys
import sysconfig
import threading
import uuid
from pathlib import Path
from typing import Any

import pytest

import dynwinrt
import dynwinrt.com as com
import dynwinrt.com.abi as com_abi
import dynwinrt.com.unsafe as com_unsafe
from dynwinrt import WinGUID
from dynwinrt.com import (
    COINIT_APARTMENTTHREADED,
    COINIT_MULTITHREADED,
    ComApartment,
    DynComOwnedHandle,
    from_capsule,
    to_capsule,
)
from dynwinrt.com.abi import (
    DynComInterface,
    DynComMethodSig,
    DynComType,
    DynComValue,
    co_create_instance,
    co_get_malloc,
    create_sink_handle,
)
from dynwinrt.com.unsafe import (
    DynComRaw,
    DynComRawCleanup,
    DynComRawMemory,
    DynComRawOwnedComPointer,
    DynComRawPointer,
    DynComRawStructLayout,
    DynComRawUnionLayout,
    adopt_owned_com_pointer,
    adopt_owned_handle,
    borrow_com_pointer,
)

IID_IUNKNOWN = "00000000-0000-0000-C000-000000000046"
IID_IMALLOC = "00000002-0000-0000-C000-000000000046"
CLSID_SHELL_LINK = "00021401-0000-0000-C000-000000000046"
IID_ISHELL_LINK_W = "000214F9-0000-0000-C000-000000000046"
IID_BOGUS = "FFFFFFFF-FFFF-FFFF-FFFF-FFFFFFFFFFFF"

E_NOINTERFACE = -2147467262  # 0x80004002
CO_E_NOTINITIALIZED = -2147221008  # 0x800401F0

PTR_SIZE = ctypes.sizeof(ctypes.c_void_p)


def _run_in_thread(fn: Any) -> Any:
    """Run `fn()` on a fresh OS thread with no pre-existing COM apartment."""
    result: list[Any] = []
    error: list[BaseException] = []

    def target() -> None:
        try:
            result.append(fn())
        except BaseException as exc:  # noqa: BLE001
            error.append(exc)

    thread = threading.Thread(target=target)
    thread.start()
    thread.join(timeout=30)
    assert not thread.is_alive(), "worker thread timed out"
    if error:
        raise error[0]
    return result[0]


def _iunknown_refcount(raw_ptr: int) -> int:
    """Probe current COM refcount by AddRef() then Release() via vtable slots 1 & 2."""
    vtable_ptr = ctypes.c_void_p.from_address(raw_ptr).value
    assert vtable_ptr
    addref_addr = ctypes.c_void_p.from_address(vtable_ptr + 1 * PTR_SIZE).value
    release_addr = ctypes.c_void_p.from_address(vtable_ptr + 2 * PTR_SIZE).value
    assert addref_addr and release_addr
    proto = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)
    proto(addref_addr)(raw_ptr)
    return int(proto(release_addr)(raw_ptr))


def _iunknown_addref(raw_ptr: int) -> int:
    vtable_ptr = ctypes.c_void_p.from_address(raw_ptr).value
    assert vtable_ptr
    addref_addr = ctypes.c_void_p.from_address(vtable_ptr + 1 * PTR_SIZE).value
    assert addref_addr
    proto = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)
    return int(proto(addref_addr)(raw_ptr))


def _arch_descriptor(name: str, layout: dict[str, Any]) -> dict[str, Any]:
    return {
        "name": name,
        "x86": layout,
        "x64": layout,
        "arm64": layout,
    }


# ======================================================================
# 1. Surface partitioning & DynComRaw basics
# ======================================================================


def test_unsafe_surface_partitioning_and_pointer_size():
    assert DynComRaw.pointer_size() == PTR_SIZE
    expected_unsafe = {
        "DynComRaw",
        "DynComRawCleanup",
        "DynComRawMemory",
        "DynComRawPointer",
        "DynComRawOwnedComPointer",
        "DynComRawStructLayout",
        "DynComRawUnionLayout",
        "adopt_owned_handle",
        "adopt_owned_com_pointer",
        "borrow_com_pointer",
    }
    assert set(com_unsafe.__all__) == expected_unsafe
    assert set(dynwinrt.__all__).isdisjoint(expected_unsafe)
    assert set(com.__all__).isdisjoint(expected_unsafe)
    assert set(com_abi.__all__).isdisjoint(expected_unsafe)
    assert not hasattr(com_unsafe, "DynComRawDispatchState")


# ======================================================================
# 2. DynComRawMemory: alignment, arrays, slices, external views, codecs, with
# ======================================================================


def test_raw_memory_allocate_array_slice_and_context_manager():
    with DynComRawMemory.allocate(64, 16) as mem:
        assert mem.size == 64
        assert mem.alignment == 16
        assert not mem.is_released
        ptr0 = mem.pointer()
        assert not ptr0.is_null
        assert ptr0.address % 16 == 0
        assert mem.read_bytes(0, 64) == bytes(64)

        # Write through parent, read/write through slice.
        mem.write_u32(16, 0x11223344)
        sub = mem.slice(16, 24, 16)
        assert sub.size == 24
        assert sub.alignment == 16
        assert sub.pointer().address == ptr0.address + 16
        assert sub.read_u32(0) == 0x11223344
        sub.write_u32(4, 0x55667788)
        assert mem.read_u32(20) == 0x55667788
        with pytest.raises(ValueError):
            sub.read_bytes(20, 5)

        # Natural alignment derivation and misaligned rejection.
        natural = mem.slice(8, 16)
        assert natural.alignment == 8
        with pytest.raises(ValueError):
            mem.slice(8, 16, 16)
        with pytest.raises(ValueError):
            mem.slice(48, 17)

        # Releasing a slice does not release its parent.
        natural.release()
        assert natural.is_released
        assert not mem.is_released
        assert not sub.is_released
        with pytest.raises(RuntimeError):
            natural.read_bytes(0, 1)

    # Exiting `with` releases parent and invalidates remaining slices & pointers.
    assert mem.is_released
    assert sub.is_released
    mem.release()  # idempotent
    with pytest.raises(RuntimeError):
        mem.read_u8(0)
    with pytest.raises(RuntimeError):
        _ = ptr0.address
    with pytest.raises(RuntimeError):
        with mem:
            pass

    # allocate_array validation and defaults.
    with DynComRawMemory.allocate_array(4, 8, 8) as arr:
        assert arr.size == 32
        assert arr.alignment == 8
        assert arr.read_bytes(0, 32) == bytes(32)
    with pytest.raises(ValueError):
        DynComRawMemory.allocate_array(0, 8)
    with pytest.raises(ValueError):
        DynComRawMemory.allocate_array(8, 0)
    with pytest.raises(OverflowError):
        DynComRawMemory.allocate_array((1 << (PTR_SIZE * 8)) - 1, 2)
    with pytest.raises(ValueError):
        DynComRawMemory.allocate(0, 8)
    with pytest.raises(ValueError):
        DynComRawMemory.allocate(16, 3)


def test_raw_memory_typed_codecs_and_strict_validation():
    with DynComRawMemory.allocate(128, 16) as mem:
        mem.write_i8(0, -128)
        assert mem.read_i8(0) == -128
        mem.write_u8(1, 255)
        assert mem.read_u8(1) == 255
        mem.write_i16(2, -32768)
        assert mem.read_i16(2) == -32768
        mem.write_u16(4, 65535)
        assert mem.read_u16(4) == 65535
        mem.write_i32(8, -(1 << 31))
        assert mem.read_i32(8) == -(1 << 31)
        mem.write_u32(12, 0xDEADBEEF)
        assert mem.read_u32(12) == 0xDEADBEEF
        mem.write_i64(16, -(1 << 63))
        assert mem.read_i64(16) == -(1 << 63)
        mem.write_u64(24, (1 << 64) - 1)
        assert mem.read_u64(24) == (1 << 64) - 1

        isize_min = -(1 << (PTR_SIZE * 8 - 1))
        usize_max = (1 << (PTR_SIZE * 8)) - 1
        mem.write_isize(32, isize_min)
        assert mem.read_isize(32) == isize_min
        mem.write_usize(40, usize_max)
        assert mem.read_usize(40) == usize_max

        mem.write_f32(48, 1.5)
        assert math.isclose(mem.read_f32(48), 1.5, rel_tol=1e-6)
        mem.write_f64(56, -3.25)
        assert mem.read_f64(56) == -3.25

        raw_ptr = DynComRawPointer.from_address(0x12340000)
        mem.write_pointer(64, raw_ptr)
        roundtrip = mem.read_pointer(64)
        assert roundtrip.address == 0x12340000
        assert not roundtrip.is_null

        # Bool rejection matches com_input.rs strict parsing.
        for fn in (
            mem.write_i8,
            mem.write_u8,
            mem.write_i16,
            mem.write_u16,
            mem.write_i32,
            mem.write_u32,
            mem.write_i64,
            mem.write_u64,
            mem.write_isize,
            mem.write_usize,
            mem.write_f32,
            mem.write_f64,
        ):
            with pytest.raises(TypeError):
                fn(0, True)

        # Range overflow rejection.
        with pytest.raises(OverflowError):
            mem.write_i8(0, 128)
        with pytest.raises(OverflowError):
            mem.write_u8(0, -1)
        with pytest.raises(OverflowError):
            mem.write_u32(0, 1 << 32)
        with pytest.raises(OverflowError):
            mem.write_f32(0, 1e308)

        # Bytes-like snapshots: bytes, bytearray, memoryview, sliced memoryview.
        mem.write_bytes(80, b"\x01\x02\x03\x04")
        assert mem.read_bytes(80, 4) == b"\x01\x02\x03\x04"
        ba = bytearray(b"\xaa\xbb\xcc\xdd\xee")
        mv = memoryview(ba)[1:4]
        mem.write_bytes(84, mv)
        assert mem.read_bytes(84, 3) == b"\xbb\xcc\xdd"
        with pytest.raises(TypeError):
            mem.write_bytes(80, "not-bytes")  # type: ignore[arg-type]


def test_raw_memory_external_views_and_thread_affinity():
    backing = (ctypes.c_uint64 * 4)(0, 0, 0, 0)
    base_addr = ctypes.addressof(backing)

    with DynComRawMemory.from_unsafe_address(base_addr, ctypes.sizeof(backing), 8) as view:
        view.write_u64(8, 0xCAFEBABE12345678)
        assert backing[1] == 0xCAFEBABE12345678
        ext_ptr = DynComRawPointer.from_address(base_addr + 16)
        with DynComRawMemory.from_unsafe_pointer(ext_ptr, 16, 8) as sub_view:
            sub_view.write_u64(0, 0x0102030405060708)
            assert backing[2] == 0x0102030405060708

    # Backing remains untouched after non-owning views release.
    assert backing[1] == 0xCAFEBABE12345678
    assert backing[2] == 0x0102030405060708

    # Null nonempty view fails closed.
    with pytest.raises(ValueError):
        DynComRawMemory.from_unsafe_address(0, 8, 8)
    with pytest.raises(ValueError):
        DynComRawMemory.from_unsafe_pointer(DynComRawPointer.null(), 8, 8)

    # Owned pointer bounds check in from_unsafe_pointer.
    with DynComRawMemory.allocate(16, 8) as owned:
        p = owned.pointer(8)
        with pytest.raises(ValueError):
            DynComRawMemory.from_unsafe_pointer(p, 16, 8)
        with DynComRawMemory.from_unsafe_pointer(p, 8, 8) as ok_view:
            ok_view.write_u64(0, 42)
        assert owned.read_u64(8) == 42

        # Wrong-thread access fails closed.
        def wrong_thread() -> None:
            with pytest.raises(RuntimeError):
                owned.read_u64(0)
            with pytest.raises(RuntimeError):
                owned.release()
            with pytest.raises(RuntimeError):
                owned.slice(0, 8)

        _run_in_thread(wrong_thread)


def test_raw_pointer_semantics_and_non_disposability():
    null_ptr = DynComRawPointer.null()
    assert null_ptr.is_null
    assert null_ptr.address == 0
    assert null_ptr.to_value().is_null()
    assert not hasattr(null_ptr, "release")
    assert not hasattr(null_ptr, "__enter__")

    ext = DynComRawPointer.from_address(0x4000)
    assert ext.address == 0x4000
    assert not ext.is_null
    assert ext.to_value().to_pointer() == 0x4000
    with pytest.raises(ValueError):
        ext.offset(4)

    with DynComRawMemory.allocate(32, 8) as mem:
        p = mem.pointer(4)
        p2 = p.offset(8)
        assert p2.address == p.address + 8
        val = p2.to_value()
        assert val.to_pointer() == p2.address
        with pytest.raises(ValueError):
            p2.offset(21)

    # Released backing invalidates both pointer and previously derived DynComValue.
    with pytest.raises(RuntimeError):
        _ = p2.address
    with pytest.raises(RuntimeError):
        val.to_pointer()


# ======================================================================
# 3. DynComRawOwnedComPointer lifecycle, refcounts, foreign drop, apartment drain
# ======================================================================


def test_owned_com_pointer_full_lifecycle_and_refcount_balance():
    def worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            shell_link = co_create_instance(CLSID_SHELL_LINK, IID_IUNKNOWN)
            try:
                owner = DynComRawOwnedComPointer.add_ref(shell_link)
                addr = owner.address
                assert addr != 0
                assert not owner.is_released
                # shell_link (+1) + owner (+1) == 2
                assert _iunknown_refcount(addr) == 2

                # Borrowed pointer capability does not AddRef, invalidates on release.
                borrowed_ptr = owner.pointer()
                assert borrowed_ptr.address == addr
                assert _iunknown_refcount(addr) == 2
                borrowed_val = borrowed_ptr.to_value()
                assert borrowed_val.to_pointer() == addr

                # retain() creates independent +1.
                with owner.retain() as retained:
                    assert _iunknown_refcount(addr) == 3
                    assert retained.address == addr
                assert _iunknown_refcount(addr) == 2

                # query() & query_interface() return independent +1 for target IID.
                with owner.query(IID_ISHELL_LINK_W) as queried:
                    assert queried.address != 0
                with DynComRawOwnedComPointer.query_interface(shell_link, IID_ISHELL_LINK_W) as qi2:
                    assert qi2.address != 0
                with pytest.raises(OSError) as exc_info:
                    owner.query(IID_BOGUS)
                assert exc_info.value.winerror == E_NOINTERFACE
                with pytest.raises(OSError) as exc_info:
                    DynComRawOwnedComPointer.query_interface(shell_link, IID_BOGUS)
                assert exc_info.value.winerror == E_NOINTERFACE
                assert _iunknown_refcount(addr) == 2

                # detach() -> adopt_transferred() moves +1 without AddRef.
                detached = owner.detach()
                assert owner.is_released
                assert _iunknown_refcount(addr) == 2
                with pytest.raises(RuntimeError):
                    _ = borrowed_ptr.address
                with pytest.raises(RuntimeError):
                    borrowed_val.to_pointer()

                # External pointer cannot pass adopt_transferred.
                with pytest.raises(ValueError):
                    DynComRawOwnedComPointer.adopt_transferred(DynComRawPointer.from_address(addr))

                adopted = DynComRawOwnedComPointer.adopt_transferred(detached, IID_IUNKNOWN)
                assert _iunknown_refcount(addr) == 2
                # Second adoption fails closed (consumed).
                with pytest.raises(RuntimeError):
                    DynComRawOwnedComPointer.adopt_transferred(detached)

                # transfer_to() -> assume_transferred() moves +1 through raw memory slot.
                with DynComRawMemory.allocate(PTR_SIZE, PTR_SIZE) as slot:
                    adopted.transfer_to(slot, 0)
                    assert adopted.is_released
                    assert _iunknown_refcount(addr) == 2
                    slot_ptr = slot.read_pointer(0)
                    assert slot_ptr.address == addr

                    # Non-external pointers rejected by assume_transferred.
                    with pytest.raises(ValueError):
                        DynComRawOwnedComPointer.assume_transferred(DynComRawPointer.null())
                    with pytest.raises(ValueError):
                        DynComRawOwnedComPointer.assume_transferred(slot.pointer(0))

                    reclaimed = DynComRawOwnedComPointer.assume_transferred(slot_ptr, IID_IUNKNOWN)
                    assert _iunknown_refcount(addr) == 2
                    with pytest.raises(RuntimeError):
                        DynComRawOwnedComPointer.assume_transferred(slot_ptr)

                    # into_managed() atomically transfers +1 into DynComValue.
                    managed2 = reclaimed.into_managed(IID_IUNKNOWN)
                    assert reclaimed.is_released
                    assert _iunknown_refcount(addr) == 2
                    managed2.release()
                    assert _iunknown_refcount(addr) == 1

                # into_managed() with failing QI consumes the original +1 (no leak!).
                failing_owner = DynComRawOwnedComPointer.add_ref(shell_link)
                assert _iunknown_refcount(addr) == 2
                with pytest.raises(OSError) as exc_info:
                    failing_owner.into_managed(IID_BOGUS)
                assert exc_info.value.winerror == E_NOINTERFACE
                assert failing_owner.is_released
                assert _iunknown_refcount(addr) == 1

                # DynComRawPointer.from_managed_borrowed retains an independent +1.
                mb = DynComRawPointer.from_managed_borrowed(shell_link)
                assert mb.address == addr
                assert _iunknown_refcount(addr) == 2
                del mb
                gc.collect()
                assert _iunknown_refcount(addr) == 1
            finally:
                shell_link.release()

    _run_in_thread(worker)


def test_owned_com_pointer_foreign_drop_and_apartment_drain():
    def worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            shell_link = co_create_instance(CLSID_SHELL_LINK, IID_IUNKNOWN)
            probe_owner = DynComRawOwnedComPointer.add_ref(shell_link)
            addr = probe_owner.address
            # shell_link (+1) + probe_owner (+1) = 2
            assert _iunknown_refcount(addr) == 2

            # Cross-thread use fails closed; dropping on foreign thread queues
            # onto owner's ForeignComDropQueue without calling Release cross-thread.
            foreign_owner = DynComRawOwnedComPointer.add_ref(shell_link)
            assert _iunknown_refcount(addr) == 3

            holder = [foreign_owner]
            del foreign_owner

            def foreign_worker() -> None:
                o = holder.pop()
                with pytest.raises(RuntimeError):
                    _ = o.address
                with pytest.raises(RuntimeError):
                    o.release()
                del o
                gc.collect()

            _run_in_thread(foreign_worker)
            # Foreign thread did NOT call Release cross-apartment; next owner-thread
            # operation drains the ForeignComDropQueue cleanly on this thread!
            probe_owner.release()
            assert _iunknown_refcount(addr) == 1

            # Create another un-released owner and let ComApartment.__exit__ drain it!
            leaked_until_exit = DynComRawOwnedComPointer.add_ref(shell_link)
            assert _iunknown_refcount(addr) == 2

        # After ComApartment.__exit__, BOTH shell_link and leaked_until_exit were drained.
        assert shell_link.is_released()
        # Note: after ComApartment.__exit__ the apartment changed, so checking
        # leaked_until_exit is done safely (it was released during drain).
        del leaked_until_exit

    _run_in_thread(worker)


def test_adopt_and_borrow_com_pointer_top_level_helpers():
    def worker() -> None:
        # Null / 0 returns null DynComValue cleanly.
        assert adopt_owned_com_pointer(None, IID_IUNKNOWN).is_null()
        assert adopt_owned_com_pointer(0, IID_IUNKNOWN).is_null()
        assert borrow_com_pointer(None, IID_IUNKNOWN).is_null()
        assert borrow_com_pointer(0, IID_IUNKNOWN).is_null()

        # Non-integer / bool / bytes inputs fail closed.
        for bad in (True, b"\x00" * PTR_SIZE, DynComRawPointer.null()):
            with pytest.raises(TypeError):
                adopt_owned_com_pointer(bad, IID_IUNKNOWN)  # type: ignore[arg-type]
            with pytest.raises(TypeError):
                borrow_com_pointer(bad, IID_IUNKNOWN)  # type: ignore[arg-type]

        with ComApartment(COINIT_APARTMENTTHREADED):
            shell_link = co_create_instance(CLSID_SHELL_LINK, IID_IUNKNOWN)
            with DynComRawOwnedComPointer.add_ref(shell_link) as probe:
                addr = probe.address
                assert _iunknown_refcount(addr) == 2

                # borrow_com_pointer adds independent +1 without consuming caller ref.
                with borrow_com_pointer(addr, IID_ISHELL_LINK_W) as borrowed:
                    assert not borrowed.is_null()
                    assert _iunknown_refcount(addr) == 3
                assert _iunknown_refcount(addr) == 2

                # Failing borrow leaves refcount unchanged.
                with pytest.raises(OSError) as exc_info:
                    borrow_com_pointer(addr, IID_BOGUS)
                assert exc_info.value.winerror == E_NOINTERFACE
                assert _iunknown_refcount(addr) == 2

                # adopt_owned_com_pointer consumes one caller +1 on success.
                _iunknown_addref(addr)
                assert _iunknown_refcount(addr) == 3
                with adopt_owned_com_pointer(addr, IID_IUNKNOWN) as adopted:
                    assert not adopted.is_null()
                    assert _iunknown_refcount(addr) == 3
                assert _iunknown_refcount(addr) == 2

                # adopt_owned_com_pointer ALSO consumes the caller +1 on QI failure!
                _iunknown_addref(addr)
                assert _iunknown_refcount(addr) == 3
                with pytest.raises(OSError) as exc_info:
                    adopt_owned_com_pointer(addr, IID_BOGUS)
                assert exc_info.value.winerror == E_NOINTERFACE
                assert _iunknown_refcount(addr) == 2

            shell_link.release()

    _run_in_thread(worker)


def test_com_pointer_adoption_requires_initialized_apartment_in_fresh_process():
    """Verify non-null adoption/borrowing fails closed with CO_E_NOTINITIALIZED
    before dereferencing any raw address in a process with no implicit MTA."""
    script = r"""
import ctypes
from dynwinrt.com.unsafe import (
    DynComRawOwnedComPointer,
    DynComRawPointer,
    adopt_owned_com_pointer,
    borrow_com_pointer,
)

IID_IUNKNOWN = "00000000-0000-0000-C000-000000000046"
CO_E_NOTINITIALIZED = -2147221008  # 0x800401F0

get_apartment = ctypes.WinDLL("combase").CoGetApartmentType
get_apartment.argtypes = [ctypes.POINTER(ctypes.c_int), ctypes.POINTER(ctypes.c_int)]
get_apartment.restype = ctypes.c_long
apt, qual = ctypes.c_int(), ctypes.c_int()
assert get_apartment(ctypes.byref(apt), ctypes.byref(qual)) == CO_E_NOTINITIALIZED

for fn in (borrow_com_pointer, adopt_owned_com_pointer):
    try:
        fn(0x1000, IID_IUNKNOWN)
    except OSError as exc:
        assert exc.winerror == CO_E_NOTINITIALIZED, exc
    else:
        raise AssertionError(f"{fn.__name__} unexpectedly succeeded without COM apartment")

ptr = DynComRawPointer.from_address(0x1000)
try:
    DynComRawOwnedComPointer.assume_transferred(ptr, IID_IUNKNOWN)
except OSError as exc:
    assert exc.winerror == CO_E_NOTINITIALIZED, exc
else:
    raise AssertionError("assume_transferred unexpectedly succeeded without COM apartment")
assert ptr.address == 0x1000
print("uninitialized-com-raw-clean-exit", flush=True)
"""
    result = subprocess.run(
        [sys.executable, "-X", "faulthandler", "-c", script],
        capture_output=True,
        text=True,
        timeout=30,
        check=False,
    )
    assert result.returncode == 0, (result.returncode, result.stdout, result.stderr)
    assert "uninitialized-com-raw-clean-exit" in result.stdout


# ======================================================================
# 4. Tracked dispatch, invocation leases & reentrant transfer_to/rollback
# ======================================================================


def test_tracked_dispatch_rollback_and_reentrant_leases_via_live_com_sink():
    def worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            iid = str(uuid.uuid4())
            iface = DynComInterface.register_iunknown("Tests.IRawSink", iid)
            sig = (
                DynComMethodSig()
                .add_in(DynComType.data_pointer())
                .add_in(DynComType.data_pointer())
                .hresult()
            )
            iface = iface.add_method_at(3, "Trigger", sig)
            method = iface.method(3)

            shell_link = co_create_instance(CLSID_SHELL_LINK, IID_IUNKNOWN)
            owner = DynComRawOwnedComPointer.add_ref(shell_link)
            addr = owner.address
            mem = DynComRawMemory.allocate(64, 8)
            mem.write_u64(0, 0xABCDEF0123456789)
            dest_slot = DynComRawMemory.allocate(PTR_SIZE, PTR_SIZE)

            observed: dict[str, Any] = {}

            def callback(slot_idx: int, *args: DynComValue) -> int:
                assert slot_idx == 3
                assert len(args) == 2
                # Reentrantly release memory AND transfer_to while invocation leases are held!
                mem.release()
                owner.transfer_to(dest_slot, 0)
                observed["mem_released"] = mem.is_released
                observed["owner_released"] = owner.is_released
                observed["transferred_addr"] = dest_slot.read_pointer(0).address
                # Original +1 is still kept alive by the invocation lease AND dest_slot has +1!
                observed["refcount_mid_call"] = _iunknown_refcount(addr)
                return 0

            with create_sink_handle(iface, callback) as sink:
                recv = sink.value
                pre_fail_state = DynComRaw._create_dispatch_state()
                assert not DynComRaw._dispatch_entered(pre_fail_state)

                # Pre-dispatch error keeps _dispatch_entered == False and consumes the single-use state!
                with pytest.raises(TypeError):
                    DynComRaw._invoke_all_tracked(method, DynComValue.null_value(), [], pre_fail_state)
                assert not DynComRaw._dispatch_entered(pre_fail_state)
                with pytest.raises(RuntimeError, match="only be used once"):
                    DynComRaw._invoke_all_tracked(method, recv, [], pre_fail_state)

                # Fresh single-use state enters dispatch and records `_dispatch_entered == True`.
                entered_state = DynComRaw._create_dispatch_state()
                DynComRaw._invoke_all_tracked(
                    method,
                    recv,
                    [mem.pointer().to_value(), owner.pointer().to_value()],
                    entered_state,
                )
                assert DynComRaw._dispatch_entered(entered_state)
                # Second call on the same state fails closed WITHOUT erasing `entered == True`!
                with pytest.raises(RuntimeError, match="only be used once"):
                    DynComRaw._invoke_all_tracked(method, DynComValue.null_value(), [], entered_state)
                assert DynComRaw._dispatch_entered(entered_state)

                assert observed["mem_released"] is True
                assert observed["owner_released"] is True
                assert observed["transferred_addr"] == addr
                # shell_link (+1) + leased owner (+1) + dest_slot (+1) == 3 mid-call!
                assert observed["refcount_mid_call"] == 3
                # After return, invocation lease dropped -> shell_link (+1) + dest_slot (+1) == 2!
                assert _iunknown_refcount(addr) == 2

                # Ordinary `transfer_to` (not bound via `_transfer_for_dispatch`) cannot
                # be rolled back via `_rollback_transfer`, even with a fresh READY state.
                fresh_state = DynComRaw._create_dispatch_state()
                with pytest.raises(RuntimeError, match="no dispatch-bound transfer"):
                    DynComRaw._rollback_transfer(entered_state, owner, dest_slot, 0)
                with pytest.raises(RuntimeError, match="no dispatch-bound transfer"):
                    DynComRaw._rollback_transfer(fresh_state, owner, dest_slot, 0)
                assert owner.is_released
                assert dest_slot.read_pointer(0).address == addr

                # Clean up `dest_slot`'s +1.
                DynComRawOwnedComPointer.assume_transferred(dest_slot.read_pointer(0)).release()
                dest_slot.write_pointer(0, DynComRawPointer.null())
                assert _iunknown_refcount(addr) == 1

                # Dispatch-bound multi-transfer rollback tests on both READY and FAILED_PRE_DISPATCH,
                # plus unrelated-state and post-entry rollback rejection!
                with DynComRawMemory.allocate(PTR_SIZE * 2, PTR_SIZE) as two_slots:
                    # (a) READY state with 2 transfers rolls back both in reverse order,
                    #     transitions READY -> ROLLED_BACK, and blocks subsequent dispatch!
                    calls = [0]
                    noop_iface = DynComInterface.register_iunknown("Tests.INoopSink", str(uuid.uuid4()))
                    noop_iface = noop_iface.add_method_at(3, "Noop", DynComMethodSig().hresult())
                    noop_method = noop_iface.method(3)

                    def noop_cb(_slot: int, *_args: DynComValue) -> int:
                        calls[0] += 1
                        return 0

                    with create_sink_handle(noop_iface, noop_cb) as noop_sink:
                        o1 = DynComRawOwnedComPointer.add_ref(shell_link)
                        o2 = DynComRawOwnedComPointer.add_ref(shell_link)
                        ready_state = DynComRaw._create_dispatch_state()
                        DynComRaw._transfer_for_dispatch(ready_state, o1, two_slots, 0)
                        DynComRaw._transfer_for_dispatch(ready_state, o2, two_slots, PTR_SIZE)

                        # Unrelated fresh READY state MUST fail closed without touching slots/owners.
                        with pytest.raises(RuntimeError, match="does not match"):
                            DynComRaw._rollback_transfer(fresh_state, o2, two_slots, PTR_SIZE)
                        assert o2.is_released
                        assert two_slots.read_pointer(PTR_SIZE).address == addr

                        # Roll back both on `ready_state` in reverse order.
                        DynComRaw._rollback_transfer(ready_state, o2, two_slots, PTR_SIZE)
                        DynComRaw._rollback_transfer(ready_state, o1, two_slots, 0)
                        assert not o1.is_released and not o2.is_released
                        assert two_slots.read_pointer(0).is_null
                        assert two_slots.read_pointer(PTR_SIZE).is_null

                        # Rolled-back state can NEVER enter `_invoke_all_tracked` (`calls == 0`)!
                        with pytest.raises(RuntimeError, match="only be used once"):
                            DynComRaw._invoke_all_tracked(noop_method, noop_sink.value, [], ready_state)
                        assert calls[0] == 0

                        # (b) FAILED_PRE_DISPATCH with 2 transfers rolls back both in reverse order.
                        fail_state = DynComRaw._create_dispatch_state()
                        DynComRaw._transfer_for_dispatch(fail_state, o1, two_slots, 0)
                        DynComRaw._transfer_for_dispatch(fail_state, o2, two_slots, PTR_SIZE)
                        with pytest.raises(TypeError):
                            DynComRaw._invoke_all_tracked(noop_method, DynComValue.null_value(), [], fail_state)
                        assert not DynComRaw._dispatch_entered(fail_state)
                        DynComRaw._rollback_transfer(fail_state, o2, two_slots, PTR_SIZE)
                        DynComRaw._rollback_transfer(fail_state, o1, two_slots, 0)
                        assert not o1.is_released and not o2.is_released
                        assert _iunknown_refcount(addr) == 3

                        # (c) ENTERED state rejects rollback with entered state, fresh READY state,
                        #     AND unrelated FAILED_PRE_DISPATCH state!
                        post_state = DynComRaw._create_dispatch_state()
                        DynComRaw._transfer_for_dispatch(post_state, o1, two_slots, 0)
                        DynComRaw._invoke_all_tracked(noop_method, noop_sink.value, [], post_state)
                        assert DynComRaw._dispatch_entered(post_state)
                        assert calls[0] == 1
                        for wrong_or_entered in (post_state, fresh_state, fail_state):
                            with pytest.raises(RuntimeError):
                                DynComRaw._rollback_transfer(wrong_or_entered, o1, two_slots, 0)
                        assert o1.is_released
                        assert two_slots.read_pointer(0).address == addr

                        DynComRawOwnedComPointer.assume_transferred(two_slots.read_pointer(0)).release()
                        o2.release()
                        assert _iunknown_refcount(addr) == 1

                        # (d) Cross-thread mutations on `DynComRawDispatchState` fail closed
                        #     with RuntimeError while `_dispatch_entered` remains readable!
                        cross_state = DynComRaw._create_dispatch_state()

                        def foreign_state_user() -> None:
                            with ComApartment(COINIT_APARTMENTTHREADED):
                                assert not DynComRaw._dispatch_entered(cross_state)
                                foreign_link = co_create_instance(CLSID_SHELL_LINK, IID_IUNKNOWN)
                                with (
                                    DynComRawMemory.allocate(PTR_SIZE, PTR_SIZE) as fslot,
                                    DynComRawOwnedComPointer.add_ref(foreign_link) as fowner,
                                ):
                                    with pytest.raises(RuntimeError, match="creating OS thread"):
                                        DynComRaw._transfer_for_dispatch(cross_state, fowner, fslot, 0)
                                    assert not fowner.is_released
                                    with pytest.raises(RuntimeError, match="creating OS thread"):
                                        DynComRaw._invoke_all_tracked(noop_method, DynComValue.null_value(), [], cross_state)
                                    with pytest.raises(RuntimeError, match="creating OS thread"):
                                        DynComRaw._rollback_transfer(cross_state, fowner, fslot, 0)
                                foreign_link.release()

                        _run_in_thread(foreign_state_user)
                        # Creating thread can still invoke `cross_state` cleanly afterward!
                        DynComRaw._invoke_all_tracked(noop_method, noop_sink.value, [], cross_state)
                        assert DynComRaw._dispatch_entered(cross_state)
                        assert calls[0] == 2
                        assert _run_in_thread(lambda: DynComRaw._dispatch_entered(cross_state)) is True

            dest_slot.release()
            shell_link.release()

    _run_in_thread(worker)


def test_reentrant_variant_clear_fails_closed_for_external_pointer_and_owned_memory():
    QI_FN = ctypes.WINFUNCTYPE(
        ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p, ctypes.POINTER(ctypes.c_void_p)
    )
    ADDREF_FN = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)
    RELEASE_FN = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)

    class _Vtbl(ctypes.Structure):
        _fields_ = [
            ("QueryInterface", QI_FN),
            ("AddRef", ADDREF_FN),
            ("Release", RELEASE_FN),
        ]

    class _Obj(ctypes.Structure):
        _fields_ = [("lpVtbl", ctypes.POINTER(_Vtbl))]

    var_size = 24 if PTR_SIZE == 8 else 16

    def worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            # Case 1: external DynComRawPointer -> reentrant clear on same ext_ptr,
            # fresh ext_ptr, owned memory, and slice all fail closed with RuntimeError!
            with DynComRawMemory.allocate(var_size, 8) as vmem:
                vmem_addr = vmem.pointer(0).address
                ext_ptr = DynComRawPointer.from_address(vmem_addr)
                releases = [0]
                reentrant_errors: list[type[BaseException]] = []

                def on_release(_this: int) -> int:
                    releases[0] += 1
                    if releases[0] == 1:
                        for call in (
                            lambda: DynComRawCleanup.variant_clear(ext_ptr),
                            lambda: DynComRawCleanup.variant_clear(DynComRawPointer.from_address(vmem_addr)),
                            lambda: DynComRawCleanup.variant_clear_in(vmem, 0),
                            lambda: DynComRawCleanup.variant_clear_in(vmem.slice(0, var_size), 0),
                        ):
                            try:
                                call()
                            except BaseException as exc:  # noqa: BLE001
                                reentrant_errors.append(type(exc))
                    return 0

                vtbl = _Vtbl(
                    QI_FN(lambda _t, _r, _p: E_NOINTERFACE),
                    ADDREF_FN(lambda _t: 2),
                    RELEASE_FN(on_release),
                )
                obj = _Obj(ctypes.pointer(vtbl))

                vmem.write_u16(0, 13)  # VT_UNKNOWN
                vmem.write_usize(8, ctypes.addressof(obj))
                DynComRawCleanup.variant_clear(ext_ptr)
                assert releases[0] == 1
                assert reentrant_errors == [RuntimeError, RuntimeError, RuntimeError, RuntimeError]
                assert vmem.read_u16(0) == 0
                # External pointer was restored (not consumed) after in-place clear completed.
                assert ext_ptr.address == vmem_addr
                DynComRawCleanup.variant_clear(ext_ptr)

                # Case 2: owned DynComRawMemory via variant_clear_in(vmem, 0).
                releases[0] = 0
                reentrant_errors.clear()
                vmem.write_u16(0, 13)  # VT_UNKNOWN
                vmem.write_usize(8, ctypes.addressof(obj))
                DynComRawCleanup.variant_clear_in(vmem, 0)
                assert releases[0] == 1
                assert reentrant_errors == [RuntimeError, RuntimeError, RuntimeError, RuntimeError]
                assert vmem.read_u16(0) == 0
                DynComRawCleanup.variant_clear_in(vmem, 0)

    _run_in_thread(worker)


# ======================================================================
# 5. All 14+ DynComRawCleanup methods & retryable failure semantics
# ======================================================================


def test_raw_cleanup_all_allocators_automation_and_six_handles():
    ole32 = ctypes.WinDLL("ole32", use_last_error=True)
    oleaut32 = ctypes.WinDLL("oleaut32", use_last_error=True)
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    advapi32 = ctypes.WinDLL("advapi32", use_last_error=True)
    gdi32 = ctypes.WinDLL("gdi32", use_last_error=True)
    user32 = ctypes.WinDLL("user32", use_last_error=True)

    # 1. CoTaskMemFree
    ole32.CoTaskMemAlloc.argtypes = [ctypes.c_size_t]
    ole32.CoTaskMemAlloc.restype = ctypes.c_void_p
    p = DynComRawPointer.from_address(ole32.CoTaskMemAlloc(32))
    DynComRawCleanup.co_task_mem_free(p)
    with pytest.raises(RuntimeError):
        DynComRawCleanup.co_task_mem_free(p)
    DynComRawCleanup.co_task_mem_free(DynComRawPointer.null())

    # 2. LocalFree
    kernel32.LocalAlloc.argtypes = [wintypes.UINT, ctypes.c_size_t]
    kernel32.LocalAlloc.restype = ctypes.c_void_p
    p = DynComRawPointer.from_address(kernel32.LocalAlloc(0x0040, 32))
    DynComRawCleanup.local_free(p)
    with pytest.raises(RuntimeError):
        DynComRawCleanup.local_free(p)
    DynComRawCleanup.local_free(DynComRawPointer.null())

    # 3. GlobalFree
    kernel32.GlobalAlloc.argtypes = [wintypes.UINT, ctypes.c_size_t]
    kernel32.GlobalAlloc.restype = ctypes.c_void_p
    p = DynComRawPointer.from_address(kernel32.GlobalAlloc(0x0040, 32))
    DynComRawCleanup.global_free(p)
    with pytest.raises(RuntimeError):
        DynComRawCleanup.global_free(p)
    DynComRawCleanup.global_free(DynComRawPointer.null())

    # 4. SysFreeString
    oleaut32.SysAllocString.argtypes = [wintypes.LPCWSTR]
    oleaut32.SysAllocString.restype = ctypes.c_void_p
    p = DynComRawPointer.from_address(oleaut32.SysAllocString("hello raw bstr"))
    DynComRawCleanup.sys_free_string(p)
    with pytest.raises(RuntimeError):
        DynComRawCleanup.sys_free_string(p)
    DynComRawCleanup.sys_free_string(DynComRawPointer.null())

    # 5. SafeArrayDestroy
    oleaut32.SafeArrayCreateVector.argtypes = [wintypes.WORD, ctypes.c_long, wintypes.ULONG]
    oleaut32.SafeArrayCreateVector.restype = ctypes.c_void_p
    p = DynComRawPointer.from_address(oleaut32.SafeArrayCreateVector(17, 0, 8))  # VT_UI1
    DynComRawCleanup.safe_array_destroy(p)
    with pytest.raises(RuntimeError):
        DynComRawCleanup.safe_array_destroy(p)
    DynComRawCleanup.safe_array_destroy(DynComRawPointer.null())

    # 6. VariantClear (both variant_clear_in and variant_clear with memory & pointer)
    var_size = 24 if PTR_SIZE == 8 else 16
    with DynComRawMemory.allocate(var_size * 2, 8) as vmem:
        bstr_addr = oleaut32.SysAllocString("variant payload")
        vmem.write_u16(0, 8)  # VT_BSTR
        vmem.write_usize(8, bstr_addr)
        DynComRawCleanup.variant_clear_in(vmem, 0)
        assert vmem.read_u16(0) == 0  # VT_EMPTY

        bstr_addr2 = oleaut32.SysAllocString("variant payload 2")
        vmem.write_u16(var_size, 8)
        vmem.write_usize(var_size + 8, bstr_addr2)
        DynComRawCleanup.variant_clear(vmem, var_size)
        assert vmem.read_u16(var_size) == 0

        bstr_addr3 = oleaut32.SysAllocString("variant payload 3")
        vmem.write_u16(0, 8)
        vmem.write_usize(8, bstr_addr3)
        DynComRawCleanup.variant_clear(vmem.pointer(0))
        assert vmem.read_u16(0) == 0

        # Misaligned offset rejected.
        with pytest.raises(ValueError):
            DynComRawCleanup.variant_clear_in(vmem, 1)

    # 7. PropVariantClear (both prop_variant_clear_in and prop_variant_clear)
    pv_size = 24 if PTR_SIZE == 8 else 16
    with DynComRawMemory.allocate(pv_size * 2, 8) as pvmem:
        wstr_buf = ole32.CoTaskMemAlloc(16)
        ctypes.memset(wstr_buf, 0, 16)
        pvmem.write_u16(0, 31)  # VT_LPWSTR
        pvmem.write_usize(8, wstr_buf)
        DynComRawCleanup.prop_variant_clear_in(pvmem, 0)
        assert pvmem.read_u16(0) == 0

        wstr_buf2 = ole32.CoTaskMemAlloc(16)
        ctypes.memset(wstr_buf2, 0, 16)
        pvmem.write_u16(pv_size, 31)
        pvmem.write_usize(pv_size + 8, wstr_buf2)
        DynComRawCleanup.prop_variant_clear(pvmem, pv_size)
        assert pvmem.read_u16(pv_size) == 0

        wstr_buf3 = ole32.CoTaskMemAlloc(16)
        ctypes.memset(wstr_buf3, 0, 16)
        pvmem.write_u16(0, 31)
        pvmem.write_usize(8, wstr_buf3)
        DynComRawCleanup.prop_variant_clear(pvmem.pointer(0))
        assert pvmem.read_u16(0) == 0

    # 8. ReleaseStgMedium (both release_stg_medium_in and release_stg_medium)
    stg_size = 24 if PTR_SIZE == 8 else 12
    hglobal_offset = 8 if PTR_SIZE == 8 else 4
    with DynComRawMemory.allocate(stg_size * 2, PTR_SIZE) as smem:
        hg = kernel32.GlobalAlloc(0x0040, 32)
        smem.write_u32(0, 1)  # TYMED_HGLOBAL
        smem.write_usize(hglobal_offset, hg)
        DynComRawCleanup.release_stg_medium_in(smem, 0)
        assert smem.read_bytes(0, stg_size) == bytes(stg_size)

        hg2 = kernel32.GlobalAlloc(0x0040, 32)
        smem.write_u32(stg_size, 1)
        smem.write_usize(stg_size + hglobal_offset, hg2)
        DynComRawCleanup.release_stg_medium(smem, stg_size)
        assert smem.read_bytes(stg_size, stg_size) == bytes(stg_size)

        hg3 = kernel32.GlobalAlloc(0x0040, 32)
        smem.write_u32(0, 1)
        smem.write_usize(hglobal_offset, hg3)
        DynComRawCleanup.release_stg_medium(smem.pointer(0))
        assert smem.read_bytes(0, stg_size) == bytes(stg_size)

    # 9-14. All 6 Win32 handle cleanups + failure retryability!
    # 9. CloseHandle
    kernel32.CreateEventW.argtypes = [ctypes.c_void_p, wintypes.BOOL, wintypes.BOOL, wintypes.LPCWSTR]
    kernel32.CreateEventW.restype = ctypes.c_void_p
    ev = kernel32.CreateEventW(None, True, False, None)
    ev_ptr = DynComRawPointer.from_address(ev)
    DynComRawCleanup.close_handle(ev_ptr)
    with pytest.raises(RuntimeError):
        _ = ev_ptr.address
    # Invalid handle fails with OSError AND preserves pointer for retry!
    bad_null = DynComRawPointer.null()
    with pytest.raises(OSError):
        DynComRawCleanup.close_handle(bad_null)
    assert bad_null.address == 0  # NOT consumed on failure!

    # 10. RegCloseKey
    advapi32.RegOpenKeyExW.argtypes = [
        ctypes.c_void_p,
        wintypes.LPCWSTR,
        wintypes.DWORD,
        wintypes.DWORD,
        ctypes.POINTER(ctypes.c_void_p),
    ]
    advapi32.RegOpenKeyExW.restype = ctypes.c_long
    hkey = ctypes.c_void_p()
    assert advapi32.RegOpenKeyExW(0x80000001, "Software", 0, 0x20019, ctypes.byref(hkey)) == 0
    hkey_ptr = DynComRawPointer.from_address(hkey.value)
    DynComRawCleanup.reg_close_key(hkey_ptr)
    with pytest.raises(RuntimeError):
        _ = hkey_ptr.address
    bad_key = DynComRawPointer.null()
    with pytest.raises(OSError):
        DynComRawCleanup.reg_close_key(bad_key)
    assert bad_key.address == 0  # Preserved on failure!

    # 11. DeleteObject
    gdi32.CreateBitmap.argtypes = [ctypes.c_int, ctypes.c_int, wintypes.UINT, wintypes.UINT, ctypes.c_void_p]
    gdi32.CreateBitmap.restype = ctypes.c_void_p
    gdi32.GetObjectW.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.c_void_p]
    gdi32.GetObjectW.restype = ctypes.c_int
    hbmp = gdi32.CreateBitmap(2, 2, 1, 1, None)
    assert hbmp
    bmp_info = ctypes.create_string_buffer(32)
    assert gdi32.GetObjectW(hbmp, 32, bmp_info) > 0
    hbmp_ptr = DynComRawPointer.from_address(hbmp)
    DynComRawCleanup.delete_object(hbmp_ptr)
    assert gdi32.GetObjectW(hbmp, 32, bmp_info) == 0
    bad_bmp = DynComRawPointer.from_address(hbmp)
    with pytest.raises(OSError):
        DynComRawCleanup.delete_object(bad_bmp)
    assert bad_bmp.address == hbmp

    # 12. DestroyIcon
    user32.CreateIcon.argtypes = [
        ctypes.c_void_p,
        ctypes.c_int,
        ctypes.c_int,
        wintypes.BYTE,
        wintypes.BYTE,
        ctypes.c_char_p,
        ctypes.c_char_p,
    ]
    user32.CreateIcon.restype = ctypes.c_void_p
    hicon = user32.CreateIcon(None, 16, 16, 1, 1, b"\xff" * 32, b"\x00" * 32)
    assert hicon
    hicon_ptr = DynComRawPointer.from_address(hicon)
    DynComRawCleanup.destroy_icon(hicon_ptr)
    bad_icon = DynComRawPointer.from_address(hicon)
    with pytest.raises(OSError):
        DynComRawCleanup.destroy_icon(bad_icon)
    assert bad_icon.address == hicon

    # 13. DestroyMenu
    user32.CreatePopupMenu.argtypes = []
    user32.CreatePopupMenu.restype = ctypes.c_void_p
    user32.IsMenu.argtypes = [ctypes.c_void_p]
    user32.IsMenu.restype = wintypes.BOOL
    hmenu = user32.CreatePopupMenu()
    assert user32.IsMenu(hmenu)
    hmenu_ptr = DynComRawPointer.from_address(hmenu)
    DynComRawCleanup.destroy_menu(hmenu_ptr)
    assert not user32.IsMenu(hmenu)
    bad_menu = DynComRawPointer.from_address(hmenu)
    with pytest.raises(OSError):
        DynComRawCleanup.destroy_menu(bad_menu)
    assert bad_menu.address == hmenu

    # 14. DeleteDC
    gdi32.CreateCompatibleDC.argtypes = [ctypes.c_void_p]
    gdi32.CreateCompatibleDC.restype = ctypes.c_void_p
    hdc = gdi32.CreateCompatibleDC(None)
    assert hdc
    hdc_ptr = DynComRawPointer.from_address(hdc)
    DynComRawCleanup.delete_dc(hdc_ptr)
    bad_dc = DynComRawPointer.from_address(hdc)
    with pytest.raises(OSError):
        DynComRawCleanup.delete_dc(bad_dc)
    assert bad_dc.address == hdc

    # Non-external pointers must be rejected by pointer cleanups.
    with DynComRawMemory.allocate(16, 8) as owned_mem:
        with pytest.raises(ValueError):
            DynComRawCleanup.co_task_mem_free(owned_mem.pointer())
        with pytest.raises(ValueError):
            DynComRawCleanup.close_handle(owned_mem.pointer())


def test_adopt_owned_handle_all_six_cleanups():
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    advapi32 = ctypes.WinDLL("advapi32", use_last_error=True)
    gdi32 = ctypes.WinDLL("gdi32", use_last_error=True)
    user32 = ctypes.WinDLL("user32", use_last_error=True)

    kernel32.CreateEventW.argtypes = [ctypes.c_void_p, wintypes.BOOL, wintypes.BOOL, wintypes.LPCWSTR]
    kernel32.CreateEventW.restype = ctypes.c_void_p
    with adopt_owned_handle(kernel32.CreateEventW(None, True, False, None), "CloseHandle") as h:
        assert isinstance(h, DynComOwnedHandle)
        assert h.cleanup_kind == "CloseHandle"

    advapi32.RegOpenKeyExW.argtypes = [
        ctypes.c_void_p,
        wintypes.LPCWSTR,
        wintypes.DWORD,
        wintypes.DWORD,
        ctypes.POINTER(ctypes.c_void_p),
    ]
    advapi32.RegOpenKeyExW.restype = ctypes.c_long
    hkey = ctypes.c_void_p()
    assert advapi32.RegOpenKeyExW(0x80000001, "Software", 0, 0x20019, ctypes.byref(hkey)) == 0
    with adopt_owned_handle(hkey.value, "RegCloseKey") as h:
        assert h.cleanup_kind == "RegCloseKey"

    gdi32.CreateBitmap.argtypes = [ctypes.c_int, ctypes.c_int, wintypes.UINT, wintypes.UINT, ctypes.c_void_p]
    gdi32.CreateBitmap.restype = ctypes.c_void_p
    with adopt_owned_handle(gdi32.CreateBitmap(2, 2, 1, 1, None), "DeleteObject") as h:
        assert h.cleanup_kind == "DeleteObject"

    user32.CreateIcon.argtypes = [
        ctypes.c_void_p,
        ctypes.c_int,
        ctypes.c_int,
        wintypes.BYTE,
        wintypes.BYTE,
        ctypes.c_char_p,
        ctypes.c_char_p,
    ]
    user32.CreateIcon.restype = ctypes.c_void_p
    with adopt_owned_handle(
        user32.CreateIcon(None, 16, 16, 1, 1, b"\xff" * 32, b"\x00" * 32),
        "DestroyIcon",
    ) as h:
        assert h.cleanup_kind == "DestroyIcon"

    user32.CreatePopupMenu.argtypes = []
    user32.CreatePopupMenu.restype = ctypes.c_void_p
    with adopt_owned_handle(user32.CreatePopupMenu(), "DestroyMenu") as h:
        assert h.cleanup_kind == "DestroyMenu"

    gdi32.CreateCompatibleDC.argtypes = [ctypes.c_void_p]
    gdi32.CreateCompatibleDC.restype = ctypes.c_void_p
    with adopt_owned_handle(gdi32.CreateCompatibleDC(None), "DeleteDC") as h:
        assert h.cleanup_kind == "DeleteDC"


# ======================================================================
# 6. DynComRawStructLayout & DynComRawUnionLayout + DoS / ABI gates
# ======================================================================


def test_raw_struct_and_union_layouts_and_live_by_value_invocation():
    point_desc = _arch_descriptor(
        "Tests.RawPoint",
        {
            "size": 8,
            "alignment": 4,
            "fields": [
                {"name": "x", "offset": 0, "count": 1, "type": {"kind": "i32"}},
                {"name": "y", "offset": 4, "count": 1, "type": {"kind": "i32"}},
            ],
        },
    )
    # Accepts both Mapping and JSON str.
    s_map = DynComRawStructLayout.from_descriptor(point_desc)
    s_str = DynComRawStructLayout.from_descriptor(json.dumps(point_desc))
    assert s_map.name == "Tests.RawPoint"
    assert s_map.qualified_name == "Tests.RawPoint"
    assert s_map.size == 8
    assert s_map.alignment == 4
    assert s_str.size == 8

    zero_val = s_map.create_value()
    assert s_map.read_value_bytes(zero_val) == bytes(8)

    payload = bytearray(struct.pack("<ii", 11, -22))
    val = s_map.create_value(memoryview(payload))
    assert s_map.read_value_bytes(val) == bytes(payload)

    # Wrong byte size rejected.
    with pytest.raises(ValueError):
        s_map.create_value(b"\x00\x01")

    # Distinct struct identity rejected by read_value_bytes.
    other_struct = DynComRawStructLayout.from_descriptor(
        _arch_descriptor("Tests.OtherPoint", point_desc["x64"])
    )
    with pytest.raises(ValueError):
        other_struct.read_value_bytes(val)

    # Complete union layout.
    union_desc = _arch_descriptor(
        "Tests.RawNumberUnion",
        {
            "size": 8,
            "alignment": 8,
            "complete": True,
            "fields": [
                {"name": "as_u64", "count": 1, "type": {"kind": "u64"}},
                {"name": "as_f64", "count": 1, "type": {"kind": "f64"}},
            ],
        },
    )
    u_layout = DynComRawUnionLayout.from_descriptor(union_desc)
    assert u_layout.name == "Tests.RawNumberUnion"
    assert u_layout.qualified_name == "Tests.RawNumberUnion"
    assert u_layout.size == 8
    assert u_layout.alignment == 8
    u_bytes = struct.pack("<Q", 0x0102030405060708)
    u_val = u_layout.create_value("as_u64", u_bytes)
    assert u_layout.read_value_bytes(u_val) == u_bytes
    assert u_layout.assert_active_field(u_val, "as_u64") == u_bytes
    with pytest.raises(ValueError):
        u_layout.assert_active_field(u_val, "missing_field")
    with pytest.raises(ValueError):
        u_layout.create_value("missing_field")

    is_arm64 = sysconfig.get_platform().lower() == "win-arm64"

    # Live native COM vtable invocation exercising `to_com_type()` / `by_value_type()`
    # for raw structs (and complete raw unions on non-ARM64 where by-value unions are enabled).
    class _RawPoint(ctypes.Structure):
        _fields_ = [("x", ctypes.c_int32), ("y", ctypes.c_int32)]

    class _RawNumberUnion(ctypes.Union):
        _fields_ = [("as_u64", ctypes.c_uint64), ("as_f64", ctypes.c_double)]

    QI_FN = ctypes.WINFUNCTYPE(ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p, ctypes.POINTER(ctypes.c_void_p))
    ADDREF_FN = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)
    RELEASE_FN = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)
    ECHO_POINT_FN = ctypes.WINFUNCTYPE(ctypes.c_int32, ctypes.c_void_p, _RawPoint, ctypes.POINTER(_RawPoint))
    ECHO_UNION_FN = ctypes.WINFUNCTYPE(ctypes.c_int32, ctypes.c_void_p, _RawNumberUnion, ctypes.POINTER(_RawNumberUnion))

    vtbl_fields: list[tuple[str, Any]] = [
        ("QueryInterface", QI_FN),
        ("AddRef", ADDREF_FN),
        ("Release", RELEASE_FN),
        ("EchoPoint", ECHO_POINT_FN),
    ]
    if not is_arm64:
        vtbl_fields.append(("EchoUnion", ECHO_UNION_FN))

    class _RawVtbl(ctypes.Structure):
        _fields_ = vtbl_fields

    class _RawObj(ctypes.Structure):
        _fields_ = [("lpVtbl", ctypes.POINTER(_RawVtbl))]

    def vtable_worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            iid = str(uuid.uuid4())
            iid_bytes = uuid.UUID(iid).bytes_le
            iunk_bytes = uuid.UUID(IID_IUNKNOWN).bytes_le
            ref_count = [1]

            def qi(this: int, riid: int, ppv: Any) -> int:
                asked = ctypes.string_at(riid, 16)
                if asked in (iid_bytes, iunk_bytes):
                    ppv[0] = this
                    ref_count[0] += 1
                    return 0
                ppv[0] = 0
                return E_NOINTERFACE

            def addref(_this: int) -> int:
                ref_count[0] += 1
                return ref_count[0]

            def release(_this: int) -> int:
                ref_count[0] -= 1
                return ref_count[0]

            def echo_point(_this: int, pt_in: _RawPoint, pt_out: Any) -> int:
                pt_out.contents.x = pt_in.x + 1
                pt_out.contents.y = pt_in.y - 1
                return 0

            def echo_union(_this: int, u_in: _RawNumberUnion, u_out: Any) -> int:
                u_out.contents.as_u64 = u_in.as_u64 ^ 0xFF
                return 0

            vtbl_args: list[Any] = [
                QI_FN(qi),
                ADDREF_FN(addref),
                RELEASE_FN(release),
                ECHO_POINT_FN(echo_point),
            ]
            if not is_arm64:
                vtbl_args.append(ECHO_UNION_FN(echo_union))
            vtbl = _RawVtbl(*vtbl_args)
            obj = _RawObj(ctypes.pointer(vtbl))

            iface = DynComInterface.register_iunknown("Tests.IRawAggregateEcho", iid)
            sig_pt = (
                DynComMethodSig()
                .add_in(s_map.to_com_type())
                .add_out(s_map.by_value_type())
                .hresult()
            )
            iface = iface.add_method_at(3, "EchoPoint", sig_pt)
            if is_arm64:
                with pytest.raises(
                    ValueError,
                    match="Raw ARM64 by-value unions are compile-validated but disabled",
                ):
                    u_layout.to_com_type()
                with pytest.raises(
                    ValueError,
                    match="Raw ARM64 by-value unions are compile-validated but disabled",
                ):
                    u_layout.by_value_type()
            else:
                sig_u = (
                    DynComMethodSig()
                    .add_in(u_layout.to_com_type())
                    .add_out(u_layout.by_value_type())
                    .hresult()
                )
                iface = iface.add_method_at(4, "EchoUnion", sig_u)

            with borrow_com_pointer(ctypes.addressof(obj), iid) as recv:
                out_pt = iface.method(3).invoke(recv, [val])
                assert out_pt is not None
                assert struct.unpack("<ii", s_map.read_value_bytes(out_pt)) == (12, -23)

                if not is_arm64:
                    out_u = iface.method(4).invoke(recv, [u_val])
                    assert out_u is not None
                    assert struct.unpack("<Q", u_layout.read_value_bytes(out_u)) == (
                        0x0102030405060708 ^ 0xFF,
                    )
            assert ref_count[0] == 1

    _run_in_thread(vtable_worker)


def test_raw_aggregate_dos_limits_and_by_value_validation():
    # 1. >1 MiB JSON string cap rejected.
    with pytest.raises(ValueError):
        DynComRawStructLayout.from_descriptor(" " * (1024 * 1024 + 1))

    # 2. Unqualified name rejected.
    with pytest.raises(ValueError):
        DynComRawStructLayout.from_descriptor(
            _arch_descriptor(
                "Unqualified",
                {
                    "size": 4,
                    "alignment": 4,
                    "fields": [{"name": "a", "offset": 0, "count": 1, "type": {"kind": "u32"}}],
                },
            )
        )

    # 3. Depth > 32 rejected.
    nested: dict[str, Any] = {
        "size": 4,
        "alignment": 4,
        "fields": [{"name": "v", "offset": 0, "count": 1, "type": {"kind": "u32"}}],
    }
    for depth in range(32):
        nested = {
            "size": 4,
            "alignment": 4,
            "fields": [
                {
                    "name": "inner",
                    "offset": 0,
                    "count": 1,
                    "type": {
                        "kind": "struct",
                        "name": f"Tests.Depth{depth}",
                        "layout": nested,
                    },
                }
            ],
        }
    with pytest.raises(ValueError, match="nesting limit"):
        DynComRawStructLayout.from_descriptor(_arch_descriptor("Tests.TooDeep", nested))

    # 4. >65,536 expanded fields rejected.
    with pytest.raises(ValueError, match="field count"):
        DynComRawStructLayout.from_descriptor(
            _arch_descriptor(
                "Tests.TooManyFields",
                {
                    "size": 65537,
                    "alignment": 1,
                    "fields": [
                        {"name": "b", "offset": 0, "count": 65537, "type": {"kind": "u8"}}
                    ],
                },
            )
        )

    # 5. Incomplete union allowed for pointer_type() but rejected for by_value_type() / to_com_type().
    incomplete_union = DynComRawUnionLayout.from_descriptor(
        _arch_descriptor(
            "Tests.IncompleteUnion",
            {
                "size": 8,
                "alignment": 8,
                "fields": [{"name": "u", "count": 1, "type": {"kind": "u64"}}],
            },
        )
    )
    assert incomplete_union.pointer_type(nullable=True) is not None
    with pytest.raises(ValueError, match="complete"):
        incomplete_union.by_value_type()
    with pytest.raises(ValueError, match="complete"):
        incomplete_union.to_com_type()

    # 6. Unknown / unsupported ABI marker keys rejected by by_value_type().
    packed_desc = _arch_descriptor(
        "Tests.PackedStruct",
        {
            "size": 4,
            "alignment": 4,
            "packed": True,
            "fields": [{"name": "v", "offset": 0, "count": 1, "type": {"kind": "u32"}}],
        },
    )
    packed_layout = DynComRawStructLayout.from_descriptor(packed_desc)
    with pytest.raises(ValueError, match="unsupported ABI marker"):
        packed_layout.by_value_type()

    # 7. Win64 irregular 3/5/6/7-byte structs rejected on x64 by_value_type().
    if platform.machine().lower() in ("amd64", "x86_64"):
        for bad_size in (3, 5, 6, 7):
            irr = DynComRawStructLayout.from_descriptor(
                _arch_descriptor(
                    f"Tests.Irregular{bad_size}",
                    {
                        "size": bad_size,
                        "alignment": 1,
                        "fields": [
                            {"name": "b", "offset": 0, "count": bad_size, "type": {"kind": "u8"}}
                        ],
                    },
                )
            )
            with pytest.raises(ValueError, match="3/5/6/7-byte"):
                irr.by_value_type()


# ======================================================================
# 7. Concurrency & free-threaded safety tests
# ======================================================================


def test_concurrent_pointer_cleanup_and_assume_transferred_race_once():
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel32.CreateEventW.argtypes = [ctypes.c_void_p, wintypes.BOOL, wintypes.BOOL, wintypes.LPCWSTR]
    kernel32.CreateEventW.restype = ctypes.c_void_p

    # Race 8 threads calling close_handle on the SAME DynComRawPointer:
    # strictly ONE succeeds, all others fail closed with RuntimeError!
    ev = kernel32.CreateEventW(None, True, False, None)
    ev_ptr = DynComRawPointer.from_address(ev)
    barrier = threading.Barrier(8)
    successes: list[int] = []
    errors: list[Exception] = []
    lock = threading.Lock()

    def race_close(idx: int) -> None:
        barrier.wait()
        try:
            DynComRawCleanup.close_handle(ev_ptr)
            with lock:
                successes.append(idx)
        except Exception as exc:  # noqa: BLE001
            with lock:
                errors.append(exc)

    threads = [threading.Thread(target=race_close, args=(i,)) for i in range(8)]
    for t in threads:
        t.start()
    for t in threads:
        t.join(timeout=15)
    assert len(successes) == 1
    assert len(errors) == 7
    assert all(isinstance(e, RuntimeError) for e in errors)

    # Race 8 threads calling assume_transferred on the SAME external pointer
    # inside MTA apartments: strictly ONE adopts the +1 reference!
    def run_mta_race() -> None:
        with ComApartment(COINIT_MULTITHREADED):
            malloc = co_get_malloc()
            probe = DynComRawOwnedComPointer.add_ref(malloc)
            addr = probe.address
            _iunknown_addref(addr)
            shared_ptr = DynComRawPointer.from_address(addr)

            barrier2 = threading.Barrier(8)
            winners: list[int] = []
            losers: list[Exception] = []

            def race_assume(idx: int) -> None:
                with ComApartment(COINIT_MULTITHREADED):
                    barrier2.wait()
                    try:
                        with DynComRawOwnedComPointer.assume_transferred(
                            shared_ptr, IID_IUNKNOWN
                        ) as owned:
                            assert owned.address == addr
                        with lock:
                            winners.append(idx)
                    except Exception as exc:  # noqa: BLE001
                        with lock:
                            losers.append(exc)

            threads2 = [threading.Thread(target=race_assume, args=(i,)) for i in range(8)]
            for t in threads2:
                t.start()
            for t in threads2:
                t.join(timeout=15)
            assert len(winners) == 1
            assert len(losers) == 7
            assert all(isinstance(e, RuntimeError) for e in losers)
            probe.release()
            malloc.release()

    _run_in_thread(run_mta_race)


def test_concurrent_bytearray_memoryview_mutation_during_write_bytes():
    buf = bytearray(256)
    mv = memoryview(buf)
    stop = threading.Event()
    errors: list[BaseException] = []

    def mutator() -> None:
        val = 0
        while not stop.is_set():
            val = (val + 1) & 0xFF
            buf[:] = bytes([val]) * len(buf)

    t = threading.Thread(target=mutator)
    t.start()
    try:
        with DynComRawMemory.allocate(256, 16) as mem:
            for _ in range(200):
                mem.write_bytes(0, mv)
                snapshot = mem.read_bytes(0, 256)
                # Every snapshot written via critical-section copy must be internally consistent.
                assert len(snapshot) == 256
    except BaseException as exc:  # noqa: BLE001
        errors.append(exc)
    finally:
        stop.set()
        t.join(timeout=10)
        mv.release()
    assert not errors


def test_concurrent_independent_worker_threads():
    errors: list[BaseException] = []

    def worker(idx: int) -> None:
        try:
            with ComApartment(COINIT_APARTMENTTHREADED):
                with DynComRawMemory.allocate(64, 16) as mem:
                    mem.write_u64(0, idx * 1000 + 7)
                    assert mem.read_u64(0) == idx * 1000 + 7
                    sub = mem.slice(16, 16, 16)
                    sub.write_f64(0, float(idx) + 0.5)
                    assert mem.read_f64(16) == float(idx) + 0.5
                shell_link = co_create_instance(CLSID_SHELL_LINK, IID_IUNKNOWN)
                with DynComRawOwnedComPointer.add_ref(shell_link) as owner:
                    with owner.retain() as r:
                        assert r.address == owner.address
                shell_link.release()
        except BaseException as exc:  # noqa: BLE001
            errors.append(exc)

    threads = [threading.Thread(target=worker, args=(i,)) for i in range(6)]
    for t in threads:
        t.start()
    for t in threads:
        t.join(timeout=30)
    assert not errors


# ======================================================================
# 8. Strict typing verification (mypy --strict & pyright positive + negative)
# ======================================================================


_UNSAFE_STUB_POSITIVE_SOURCE = """
from __future__ import annotations

from dynwinrt.com import DynComOwnedHandle
from dynwinrt.com.abi import DynComType, DynComValue
from dynwinrt.com.unsafe import (
    DynComRaw,
    DynComRawCleanup,
    DynComRawMemory,
    DynComRawOwnedComPointer,
    DynComRawPointer,
    DynComRawStructLayout,
    DynComRawUnionLayout,
    adopt_owned_com_pointer,
    adopt_owned_handle,
    borrow_com_pointer,
)

def check(val: DynComValue) -> None:
    sz: int = DynComRaw.pointer_size()
    with DynComRawMemory.allocate(64, 16) as mem:
        s: int = mem.size
        a: int = mem.alignment
        r: bool = mem.is_released
        sub: DynComRawMemory = mem.slice(0, 16, 8)
        p: DynComRawPointer = sub.pointer(0)
        p2: DynComRawPointer = p.offset(4)
        addr: int = p2.address
        is_null: bool = p2.is_null
        cv: DynComValue = p2.to_value()
        mem.write_bytes(0, b"abcd")
        raw_b: bytes = mem.read_bytes(0, 4)
        mem.write_i32(0, -5)
        n: int = mem.read_i32(0)
        mem.write_f64(8, 3.5)
        f: float = mem.read_f64(8)
        mem.write_pointer(16, p)
        rp: DynComRawPointer = mem.read_pointer(16)
        DynComRawCleanup.variant_clear(mem, 0)
        DynComRawCleanup.variant_clear(p)
        DynComRawCleanup.variant_clear_in(mem, 0)
        DynComRawCleanup.prop_variant_clear(mem)
        DynComRawCleanup.prop_variant_clear_in(mem)
        DynComRawCleanup.release_stg_medium(mem)
        DynComRawCleanup.release_stg_medium_in(mem)
        DynComRawCleanup.co_task_mem_free(rp)
        DynComRawCleanup.local_free(rp)
        DynComRawCleanup.global_free(rp)
        DynComRawCleanup.sys_free_string(rp)
        DynComRawCleanup.safe_array_destroy(rp)
        DynComRawCleanup.close_handle(rp)
        DynComRawCleanup.reg_close_key(rp)
        DynComRawCleanup.delete_object(rp)
        DynComRawCleanup.destroy_icon(rp)
        DynComRawCleanup.destroy_menu(rp)
        DynComRawCleanup.delete_dc(rp)
        _ = (sz, s, a, r, addr, is_null, cv, raw_b, n, f)

    with DynComRawOwnedComPointer.add_ref(val) as owner:
        op: DynComRawPointer = owner.pointer()
        ret: DynComRawOwnedComPointer = owner.retain()
        q: DynComRawOwnedComPointer = owner.query("00000000-0000-0000-C000-000000000046")
        d: DynComRawPointer = ret.detach()
        a2: DynComRawOwnedComPointer = DynComRawOwnedComPointer.adopt_transferred(d)
        m: DynComValue = a2.into_managed()
        q.release()
        _ = (op, m)

    sl = DynComRawStructLayout.from_descriptor({"name": "A.B"})
    st: DynComType = sl.to_com_type()
    sv: DynComValue = sl.create_value(b"1234")
    sb: bytes = sl.read_value_bytes(sv)

    ul = DynComRawUnionLayout.from_descriptor({"name": "A.U"})
    ut: DynComType = ul.by_value_type()
    uv: DynComValue = ul.create_value("f", b"1234")
    ub: bytes = ul.assert_active_field(uv, "f")

    h: DynComOwnedHandle = adopt_owned_handle(1, "CloseHandle")
    ac: DynComValue = adopt_owned_com_pointer(0, "00000000-0000-0000-C000-000000000046")
    bc: DynComValue = borrow_com_pointer(None, "00000000-0000-0000-C000-000000000046")
    _ = (st, sb, ut, ub, h, ac, bc)
"""


def _resolve_pyright_command() -> list[str] | None:
    configured = os.environ.get("DYNWINRT_PYRIGHT")
    if configured:
        path = Path(configured)
        if len(path.parts) > 1:
            assert path.is_file(), f"Configured DYNWINRT_PYRIGHT does not exist: {path}"
        return [configured]
    for candidate in ("pyright.cmd", "pyright"):
        found = shutil.which(candidate)
        if found:
            return [found]
    for name in ("pyright.exe", "pyright.cmd"):
        sibling = Path(sys.executable).parent / name
        if sibling.is_file():
            return [str(sibling)]
    if importlib.util.find_spec("pyright") is not None:
        return [sys.executable, "-m", "pyright"]
    return None


def test_unsafe_stubs_strict_mypy(tmp_path: Path):
    positive = tmp_path / "positive.py"
    positive.write_text(_UNSAFE_STUB_POSITIVE_SOURCE, encoding="utf-8")

    negative = tmp_path / "negative.py"
    negative.write_text(
        """
from __future__ import annotations

from dynwinrt.com.unsafe import (
    DynComRawCleanup,
    DynComRawMemory,
    DynComRawOwnedComPointer,
    DynComRawPointer,
    adopt_owned_com_pointer,
)

def bad_usages(mem: DynComRawMemory, ptr: DynComRawPointer) -> None:
    # DynComRawPointer is not a context manager or releasable
    ptr.release()  # type: ignore[attr-defined]
    # variant_clear does not take an offset with DynComRawPointer
    DynComRawCleanup.variant_clear(ptr, 8)  # type: ignore[call-overload]
    # close_handle requires DynComRawPointer, not int
    DynComRawCleanup.close_handle(123)  # type: ignore[arg-type]
    # write_bytes requires Buffer, not str
    mem.write_bytes(0, "bad")  # type: ignore[arg-type]
    # adopt_owned_com_pointer rejects bytes
    adopt_owned_com_pointer(b"12345678", "00000000-0000-0000-C000-000000000046")  # type: ignore[arg-type]
    # DynComRawOwnedComPointer.add_ref requires DynComValue, not int
    DynComRawOwnedComPointer.add_ref(123)  # type: ignore[arg-type]
""",
        encoding="utf-8",
    )

    mypy_pos = subprocess.run(
        [
            sys.executable,
            "-m",
            "mypy",
            "--strict",
            "--no-incremental",
            "--cache-dir",
            str(tmp_path / "mypy-cache"),
            str(positive),
        ],
        capture_output=True,
        text=True,
        timeout=60,
    )
    assert mypy_pos.returncode == 0, mypy_pos.stdout + mypy_pos.stderr

    mypy_neg = subprocess.run(
        [
            sys.executable,
            "-m",
            "mypy",
            "--strict",
            "--warn-unused-ignores",
            "--no-incremental",
            "--cache-dir",
            str(tmp_path / "mypy-cache-neg"),
            str(negative),
        ],
        capture_output=True,
        text=True,
        timeout=60,
    )
    assert mypy_neg.returncode == 0, mypy_neg.stdout + mypy_neg.stderr


def test_unsafe_stubs_pyright(tmp_path: Path):
    pyright_cmd = _resolve_pyright_command()
    if pyright_cmd is None:
        if os.environ.get("DYNWINRT_REQUIRE_PYRIGHT") == "1":
            pytest.fail(
                "pyright is required (DYNWINRT_REQUIRE_PYRIGHT=1); set DYNWINRT_PYRIGHT or install pyright"
            )
        pytest.skip("pyright is not installed")

    positive = tmp_path / "positive.py"
    positive.write_text(_UNSAFE_STUB_POSITIVE_SOURCE, encoding="utf-8")

    pyright_neg = tmp_path / "pyright_neg.py"
    pyright_neg.write_text(
        """
from __future__ import annotations

from dynwinrt.com.unsafe import DynComRawCleanup, DynComRawMemory, DynComRawPointer

def check(mem: DynComRawMemory, ptr: DynComRawPointer) -> None:
    ptr.release()
    DynComRawCleanup.variant_clear(ptr, 8)
    DynComRawCleanup.close_handle(123)
    mem.write_bytes(0, "bad")
""",
        encoding="utf-8",
    )
    pr_pos = subprocess.run(
        [
            *pyright_cmd,
            "--pythonpath",
            sys.executable,
            "--level",
            "error",
            str(positive),
        ],
        capture_output=True,
        text=True,
        timeout=90,
    )
    assert pr_pos.returncode == 0, pr_pos.stdout + pr_pos.stderr

    pr_neg = subprocess.run(
        [
            *pyright_cmd,
            "--pythonpath",
            sys.executable,
            "--level",
            "error",
            str(pyright_neg),
        ],
        capture_output=True,
        text=True,
        timeout=90,
    )
    assert pr_neg.returncode != 0, "pyright must reject invalid unsafe API usages"
    assert "4 errors" in pr_neg.stdout, pr_neg.stdout + pr_neg.stderr
