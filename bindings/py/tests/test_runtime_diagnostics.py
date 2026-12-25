# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.
# pyright: strict, reportUnnecessaryTypeIgnoreComment=true

from concurrent.futures import ThreadPoolExecutor
import gc
import sys
from threading import Event
from typing import TYPE_CHECKING, assert_type
import weakref

import pytest

from dynwinrt import (
    DynWinRTArray,
    DynWinRtDelegate,
    DynWinRTMethodSig,
    DynWinRTStruct,
    DynWinRTType,
    DynWinRTValue,
    RoApartment,
    RuntimeDiagnostics,
    WinGUID,
    get_runtime_diagnostics,
    projected_lifetime_scope,
)
from dynwinrt.com import (
    COINIT_MULTITHREADED,
    ComApartment,
    DynComAllocation,
    DynComPropVariant,
    DynComSafeArray,
    DynComVariant,
)
from dynwinrt.com.abi import (
    DynComInterface,
    DynComMethodSig,
    DynComValue,
    co_get_malloc,
    create_sink_handle,
)
from dynwinrt.com.unsafe import DynComRawOwnedComPointer
from dynwinrt.win32 import DynWin32MessageWindow
from dynwinrt.win32.unsafe import create_callback


def test_thread_diagnostics_are_local_and_do_not_retain_weak_entries() -> None:
    def worker() -> None:
        before = get_runtime_diagnostics().thread
        assert not any(before)
        with RoApartment(), projected_lifetime_scope():
            with ComApartment(COINIT_MULTITHREADED), projected_lifetime_scope():
                nested = get_runtime_diagnostics().thread
                assert nested.managed_apartment_depth == 2
                assert nested.active_projected_scopes == 2
            iid = WinGUID.parse("44a9796f-723e-4fdf-a218-033e75b0c084")
            factory = DynWinRTType.register_interface("IUriRuntimeClassFactory", iid).add_method(
                "CreateUri",
                DynWinRTMethodSig().add_in(DynWinRTType.hstring()).add_out(DynWinRTType.object()),
            )
            create = factory.method(6).bind_factory("Windows.Foundation.Uri", iid)
            uri = create.invoke_hstring("https://example.org")
            live = get_runtime_diagnostics().thread
            assert live.managed_apartment_depth == live.active_projected_scopes == 1
            assert live.cached_activation_factories == live.apartment_tracked_objects == 1
            assert get_runtime_diagnostics().thread == live
            del uri
            gc.collect()
            assert get_runtime_diagnostics().thread.apartment_tracked_objects == 0
        assert get_runtime_diagnostics().thread == before

    with projected_lifetime_scope(), ThreadPoolExecutor(max_workers=1) as pool:
        pool.submit(worker).result(timeout=15)


def test_snapshot_never_promotes_apartment_weakrefs() -> None:
    ready, done = Event(), Event()
    callbacks: list[str] = []

    def watch_refcount(owner: DynWinRTStruct) -> bool:
        # On free-threaded CPython even a transient upgrade can make the
        # snapshot thread responsible for the final DECREF.
        baseline = sys.getrefcount(owner)
        ready.set()
        while not done.is_set():
            if sys.getrefcount(owner) > baseline:
                return True
        return False

    with RoApartment():
        before = get_runtime_diagnostics().thread.apartment_tracked_objects
        typ = DynWinRTType.struct_type("Tests.DiagnosticsOwner", [DynWinRTType.object()])
        owner = DynWinRTStruct.create(typ)
        ref = weakref.ref(owner, lambda _: callbacks.append("released"))
        with ThreadPoolExecutor(max_workers=1) as pool:
            promoted = pool.submit(watch_refcount, owner)
            try:
                assert ready.wait(timeout=5)
                for _ in range(1000):
                    assert get_runtime_diagnostics().thread.apartment_tracked_objects == before + 1
            finally:
                done.set()
        assert not promoted.result()
        assert not callbacks
        del owner
        gc.collect()
        assert ref() is None
        assert get_runtime_diagnostics().thread.apartment_tracked_objects == before
        assert callbacks == ["released"]


def test_winrt_diagnostics_count_payloads_not_released_shells() -> None:
    gc.collect()
    before = get_runtime_diagnostics().winrt
    scalar = DynWinRTValue.from_i32(1)
    array = DynWinRTArray.from_i32_values([1, 2])
    token_type = DynWinRTType.struct_type(
        "Windows.Foundation.EventRegistrationToken", [DynWinRTType.i64_type()]
    )
    struct = DynWinRTStruct.create(token_type)
    token = struct.to_value()
    live = get_runtime_diagnostics().winrt
    assert live.values == before.values + 2
    assert live.event_tokens == before.event_tokens + 1
    assert live.arrays == before.arrays + 1 and live.structs == before.structs + 1
    with memoryview(array), pytest.raises(BufferError):
        array.release()
    assert get_runtime_diagnostics().winrt.arrays == live.arrays
    array.release()
    array.release()
    token.release()
    struct.release()
    del scalar
    gc.collect()
    assert get_runtime_diagnostics().winrt == before


def test_delegate_count_follows_native_retention() -> None:
    with RoApartment():
        before = get_runtime_diagnostics().winrt.delegates
        delegate = DynWinRtDelegate.create(
            WinGUID.parse("f1662550-78fd-4bf1-9022-0a2c85168380"), [], lambda: None
        )
        value = delegate.to_value()
        delegate.release()
        assert get_runtime_diagnostics().winrt.delegates == before + 1
        value.release()
        assert get_runtime_diagnostics().winrt.delegates == before


def test_com_payloads_and_raw_ownership_transfer() -> None:
    def on_ping(_slot: int) -> int:
        return 0

    with ComApartment(COINIT_MULTITHREADED):
        gc.collect()
        before = get_runtime_diagnostics().com
        allocator = co_get_malloc()
        raw = DynComRawOwnedComPointer.add_ref(allocator)
        assert get_runtime_diagnostics().com.references == before.references + 2
        managed = raw.into_managed()
        scalar = DynComValue.from_i32(7)
        variant = DynComVariant.from_i32(3)
        prop = DynComPropVariant.empty()
        array = DynComSafeArray.from_i32([1, 2])
        allocation = DynComAllocation.alloc_co_task_mem(16)
        iface = DynComInterface.register_iunknown(
            "Tests.IDiagnosticsSink", "4ab18463-7f2e-48c2-9916-5298beabe4ef"
        ).add_method_at(3, "Ping", DynComMethodSig())
        sink = create_sink_handle(iface, on_ping)
        live = get_runtime_diagnostics().com
        assert live.values == before.values + 3
        assert live.references == before.references + 2
        assert live.variants == before.variants + 2
        assert live.safe_arrays == before.safe_arrays + 1
        assert live.allocations == before.allocations + 1
        assert live.sinks == before.sinks + 1
        view = sink.to_value()
        sink.release()
        assert not sink.is_disconnected
        assert get_runtime_diagnostics().com.sinks == live.sinks
        sink.disconnect()
        assert get_runtime_diagnostics().com.sinks == before.sinks
        view.release()
        sink.dispose()
        managed.release()
        allocator.release()
        variant.release()
        array.release()
        allocation.release()
        del scalar, prop
        gc.collect()
        assert get_runtime_diagnostics().com == before


def test_win32_window_and_callback_owners() -> None:
    gc.collect()
    before = get_runtime_diagnostics().win32
    with DynWin32MessageWindow(), create_callback([], "void", lambda: None):
        live = get_runtime_diagnostics().win32
        assert live.message_windows == before.message_windows + 1
        assert live.callbacks == before.callbacks + 1
    callback = create_callback([], "void", lambda: None)
    assert get_runtime_diagnostics().win32.callbacks == before.callbacks + 1
    del callback
    gc.collect()
    assert get_runtime_diagnostics().win32 == before


if TYPE_CHECKING:
    snapshot = assert_type(get_runtime_diagnostics(), RuntimeDiagnostics)
    assert_type(snapshot.thread.active_projected_scopes, int)
    assert_type(snapshot.winrt.async_operations, int)
    assert_type(snapshot.com.pending_completions, int)
    assert_type(snapshot.win32.allocations, int)
    get_runtime_diagnostics(True)  # type: ignore[call-arg]
    snapshot.thread = snapshot.thread  # type: ignore[misc]
    snapshot.winrt.values = 0  # type: ignore[misc]
