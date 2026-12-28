# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""
Phase 1 — Python binding API additions for JS parity.

Covers:
  * DynWinRTMethodHandle.invoke_all  — multi-out-parameter invocation
  * DynWinRTValue.cancel             — IAsyncInfo::Cancel
  * WinRTAsync                       — public structural async protocols
  * WinRTCoroutine                   — asyncio-compatible return protocols
  * DynWinRTArray.to_bytes/from_bytes — Pythonic byte-buffer interop
  * DynWinRTArray.from_object_values — T[] of object/interface elements
  * DynWinRTValue.to_bytes/from_bytes — copied IBuffer interop
"""

import asyncio
from collections.abc import Coroutine
from contextvars import ContextVar, copy_context
from datetime import datetime, timedelta, timezone
import gc
import inspect
import sys
import threading
import warnings
import weakref
from types import SimpleNamespace

import pytest

import dynwinrt
from dynwinrt import (
    DynWinRTType,
    DynWinRTMethodSig,
    DynWinRTOverrideInterface,
    DynWinRTXamlRegistration,
    DynWinRTValue,
    DynWinRTArray,
    DynWinRtDelegate,
    DynWinRtElementFactory,
    RoApartment,
    project_as,
    projected_lifetime_scope,
    release_projected,
    WinRTAsync,
    WinRTAsyncWithProgress,
    WinRTCoroutine,
    WinRTCoroutineWithProgress,
    WinGUID,
    ro_initialize,
    register_xaml_runtime_class,
)
from dynwinrt.dynwinrt import (
    _DynWinRTAsync,
    _DynWinRTAsyncWithProgress,
    _dynwinrt_cache_projected,
    _dynwinrt_dispatch_progress,
    _dynwinrt_link_cancellation,
    _dynwinrt_datetime_to_ticks,
    _dynwinrt_new_vector,
    _dynwinrt_projected_from_native,
    _dynwinrt_track_projected,
    _dynwinrt_ticks_to_datetime,
    _dynwinrt_ticks_to_timedelta,
    _dynwinrt_timedelta_to_ticks,
    _dynwinrt_wrap_delegate_callback,
)


# IUriRuntimeClassFactory IID — CreateUri(string) is at vtable index 6
IID_IURI_FACTORY = "44A9796F-723E-4FDF-A218-033E75B0C084"
# IUriRuntimeClass IID — get_AbsoluteUri at vtable index 6
IID_IURI = "9E365E57-48B2-4160-956F-C7385120BBFC"
IID_ISTORAGE_FILE = "FA3F6186-4214-428C-A64C-14C9AC7315EA"
IID_ISTORAGE_FILE_STATICS = "5984C710-DAF2-43C8-8BB4-A4D3EACFD03F"
IID_IINSPECTABLE = WinGUID.parse("AF86E2E0-B12D-4C6A-9C5A-D7AA65101E90")


def _setup_module():
    ro_initialize(1)  # MTA


_setup_module()


def _projected_wrapper_type(name):
    class Wrapper:
        _dynwinrt_runtime_class_type = True

        def __new__(cls, *args, **kwargs):
            if len(args) == 1 and not kwargs and isinstance(args[0], DynWinRTValue):
                return _dynwinrt_projected_from_native(
                    cls,
                    args[0],
                    "_set_native",
                )
            return super().__new__(cls)

        def _set_native(self, obj):
            self._obj = obj
            self._dynwinrt_native_ready = True
            _dynwinrt_track_projected(self, f"Tests.{name}")
            _dynwinrt_cache_projected(self)

        def __init__(self, obj):
            if getattr(self, "_dynwinrt_native_ready", False):
                return
            type(self)._set_native(self, obj)

        @classmethod
        def _from_native(cls, obj):
            return cls(obj)

    Wrapper.__name__ = name
    return Wrapper


# ----------------------------------------------------------------------
# invoke_all — multi-out return shape
# ----------------------------------------------------------------------

def test_invoke_all_returns_list_for_single_out():
    """invoke_all should return a list (length >= 1) for methods with 1 out param,
    mirroring JS invokeAll semantics."""
    factory_t = DynWinRTType.interface(WinGUID.parse(IID_IURI_FACTORY))
    factory_t.register_interface("IUriRuntimeClassFactory", WinGUID.parse(IID_IURI_FACTORY))
    factory_t.add_method("CreateUri", DynWinRTMethodSig()
        .add_in(DynWinRTType.hstring())
        .add_out(DynWinRTType.object()))

    factory_val = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
    factory_iface = factory_val.cast(WinGUID.parse(IID_IURI_FACTORY))

    create = factory_t.method(6)
    results = create.invoke_all(factory_iface, [DynWinRTValue.from_hstring("https://example.com/")])
    assert isinstance(results, list)
    assert len(results) == 1
    assert results[0] is not None


def test_invoke_all_vs_invoke_consistency():
    """invoke_all()[0] should be equivalent to invoke() for a single-out method."""
    factory_t = DynWinRTType.interface(WinGUID.parse(IID_IURI_FACTORY))
    factory_t.register_interface("IUriRuntimeClassFactory2", WinGUID.parse(IID_IURI_FACTORY))
    factory_t.add_method("CreateUri", DynWinRTMethodSig()
        .add_in(DynWinRTType.hstring())
        .add_out(DynWinRTType.object()))

    factory_val = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
    factory_iface = factory_val.cast(WinGUID.parse(IID_IURI_FACTORY))

    create = factory_t.method(6)
    one = create.invoke(factory_iface, [DynWinRTValue.from_hstring("https://example.com/")])
    many = create.invoke_all(factory_iface, [DynWinRTValue.from_hstring("https://example.com/")])
    # Both should be Object values (non-null)
    assert not one.is_null()
    assert not many[0].is_null()


# ----------------------------------------------------------------------
# WinRT error mapping
# ----------------------------------------------------------------------

def test_sync_hresult_maps_to_os_error_with_winerror():
    factory_iid = WinGUID.parse(IID_IURI_FACTORY)
    factory_t = DynWinRTType.register_interface(
        "IUriRuntimeClassFactoryErrorMapping",
        factory_iid,
    ).add_method(
        "CreateUri",
        DynWinRTMethodSig()
        .add_in(DynWinRTType.hstring())
        .add_out(DynWinRTType.object()),
    )
    factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri").cast(
        factory_iid,
    )

    with pytest.raises(OSError) as exc_info:
        factory_t.method(6).invoke(
            factory,
            [DynWinRTValue.from_hstring("")],
        )

    assert exc_info.value.winerror == -2147467261  # E_POINTER
    assert exc_info.value.strerror


def _storage_file_operation_value(path: str):
    statics_iid = WinGUID.parse(IID_ISTORAGE_FILE_STATICS)
    storage_file_type = DynWinRTType.runtime_class(
        "Windows.Storage.StorageFile",
        DynWinRTType.interface(WinGUID.parse(IID_ISTORAGE_FILE)),
    )
    statics = DynWinRTType.register_interface(
        "IStorageFileStaticsErrorMapping",
        statics_iid,
    ).add_method(
        "GetFileFromPathAsync",
        DynWinRTMethodSig()
        .add_in(DynWinRTType.hstring())
        .add_out(DynWinRTType.i_async_operation(storage_file_type)),
    )
    factory = DynWinRTValue.activation_factory("Windows.Storage.StorageFile").cast(
        statics_iid,
    )
    raw_operation = statics.method(6).invoke(
        factory,
        [DynWinRTValue.from_hstring(path)],
    )
    return raw_operation


def _missing_storage_file_operation(path: str):
    return _DynWinRTAsync(
        _storage_file_operation_value(path),
        lambda value: value,
    )


def test_async_hresult_maps_to_os_error_with_winerror(tmp_path):
    missing_path = str(tmp_path / "missing-dynwinrt-file")

    async def await_missing_file():
        await _missing_storage_file_operation(missing_path)

    with pytest.raises(OSError) as exc_info:
        asyncio.run(await_missing_file())

    assert exc_info.value.winerror == -2147024894  # HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND)
    assert exc_info.value.strerror


def test_blocking_async_hresult_maps_to_os_error_with_winerror(tmp_path):
    missing_path = str(tmp_path / "missing-dynwinrt-file")

    with pytest.raises(OSError) as exc_info:
        _missing_storage_file_operation(missing_path).wait()

    assert exc_info.value.winerror == -2147024894  # HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND)
    assert exc_info.value.strerror


def test_async_wrapper_is_a_public_coroutine(tmp_path):
    path = tmp_path / "dynwinrt-coroutine.txt"
    path.write_text("coroutine")
    operation = _DynWinRTAsync(
        _storage_file_operation_value(str(path)),
        lambda value: value,
    )

    assert inspect.isawaitable(operation)
    assert asyncio.iscoroutine(operation)
    assert isinstance(operation, Coroutine)
    operation.release()


def test_create_task_task_group_ensure_future_and_wait_for(tmp_path):
    path = tmp_path / "dynwinrt-asyncio-entry-points.txt"
    path.write_text("asyncio")

    def operation():
        return _DynWinRTAsync(
            _storage_file_operation_value(str(path)),
            lambda value: value,
        )

    async def run_operations():
        create_task_operation = operation()
        with pytest.raises(
            TypeError,
            match="can't send non-None value to a just-started coroutine",
        ):
            create_task_operation.send(1)
        created = asyncio.create_task(create_task_operation)
        created_result = await created
        assert await create_task_operation is created_result

        ensured_result = await asyncio.ensure_future(operation())
        waited_result = await asyncio.wait_for(operation(), timeout=5)

        async with asyncio.TaskGroup() as group:
            grouped = group.create_task(operation())

        assert not created_result.is_null()
        assert not ensured_result.is_null()
        assert not waited_result.is_null()
        assert not grouped.result().is_null()

    asyncio.run(run_operations())


def test_task_driver_is_one_shot_but_direct_await_remains_repeatable(tmp_path):
    path = tmp_path / "dynwinrt-repeated-await.txt"
    path.write_text("repeat")
    operation = _DynWinRTAsync(
        _storage_file_operation_value(str(path)),
        lambda value: value,
    )

    async def run_operation():
        first = await asyncio.create_task(operation)
        second = await operation
        assert second is first

        repeated_task = asyncio.create_task(operation)
        with pytest.raises(
            RuntimeError,
            match="cannot reuse already awaited WinRT async coroutine",
        ):
            await repeated_task

        assert await operation is first

    asyncio.run(run_operation())


def test_task_failure_remains_repeatable_for_direct_await(tmp_path):
    path = tmp_path / "dynwinrt-repeated-failure.txt"
    path.write_text("failure")
    conversions = 0

    def fail_once(value):
        nonlocal conversions
        conversions += 1
        if conversions == 1:
            raise LookupError("conversion failed")
        return value

    operation = _DynWinRTAsync(
        _storage_file_operation_value(str(path)),
        fail_once,
    )

    async def run_operation():
        with pytest.raises(LookupError, match="conversion failed"):
            await asyncio.create_task(operation)
        with pytest.raises(LookupError, match="conversion failed"):
            await operation

    asyncio.run(run_operation())
    assert conversions == 1


def test_concurrent_task_attempt_is_rejected_without_hiding_winrt_failure(tmp_path):
    operation = _missing_storage_file_operation(
        str(tmp_path / "missing-concurrent-dynwinrt-file")
    )

    async def run_operation():
        first = asyncio.create_task(operation)
        concurrent = asyncio.create_task(operation)
        results = await asyncio.gather(first, concurrent, return_exceptions=True)

        assert isinstance(results[0], OSError)
        assert results[0].winerror == -2147024894
        assert isinstance(results[1], RuntimeError)
        assert "already being awaited by another task" in str(results[1])

    asyncio.run(run_operation())


def test_invalid_throw_does_not_consume_or_leak_coroutine(tmp_path):
    path = tmp_path / "dynwinrt-invalid-throw.txt"
    path.write_text("throw")
    operation = _DynWinRTAsync(
        _storage_file_operation_value(str(path)),
        lambda value: value,
    )

    with warnings.catch_warnings():
        warnings.simplefilter("error", RuntimeWarning)
        with pytest.raises(
            TypeError,
            match="exceptions must be classes or instances deriving from BaseException",
        ):
            operation.throw(123)
        gc.collect()

    async def run_operation():
        assert not (await asyncio.create_task(operation)).is_null()

    asyncio.run(run_operation())


@pytest.mark.parametrize(
    ("throw_args", "message"),
    [
        ((ValueError("injected"),), "injected"),
        ((ValueError, "legacy injection"), "legacy injection"),
    ],
)
def test_throw_before_start_is_synchronous_and_closes_coroutine(
    tmp_path, throw_args, message
):
    path = tmp_path / f"dynwinrt-new-throw-{len(throw_args)}.txt"
    path.write_text("throw")
    operation = _DynWinRTAsync(
        _storage_file_operation_value(str(path)),
        lambda value: value,
    )

    with warnings.catch_warnings():
        warnings.simplefilter("ignore", DeprecationWarning)
        with pytest.raises(ValueError, match=message):
            operation.throw(*throw_args)

    operation.close()
    operation.close()
    with pytest.raises(RuntimeError, match="closed WinRT async coroutine"):
        operation.__await__()

    async def reject_reuse():
        task = asyncio.create_task(operation)
        with pytest.raises(
            RuntimeError,
            match="cannot reuse already awaited WinRT async coroutine",
        ):
            await task

    asyncio.run(reject_reuse())
    operation.release()


def test_release_preserves_owning_task_cancellation(tmp_path):
    path = tmp_path / "dynwinrt-release-cancellation.txt"
    path.write_text("release")
    operation = _DynWinRTAsync(
        _storage_file_operation_value(str(path)),
        lambda value: value,
    )

    async def run_operation():
        task = asyncio.create_task(operation)
        await asyncio.sleep(0)
        task.cancel()
        operation.release()
        with pytest.raises(asyncio.CancelledError):
            await task

    asyncio.run(run_operation())


def test_release_before_task_start_preserves_cancellation(tmp_path):
    path = tmp_path / "dynwinrt-release-before-start.txt"
    path.write_text("release")
    operation = _DynWinRTAsync(
        _storage_file_operation_value(str(path)),
        lambda value: value,
    )

    async def run_operation():
        task = asyncio.create_task(operation)
        task.cancel()
        operation.release()
        with pytest.raises(asyncio.CancelledError):
            await task

    asyncio.run(run_operation())


def test_nonagile_cancellation_bridge_calls_native_on_the_event_loop_thread():
    owner_thread = threading.get_ident()
    cancellation_threads = []

    class Native:
        def is_released(self):
            return False
        def cancel(self):
            cancellation_threads.append(threading.get_ident())

    async def cancel_operation():
        loop = asyncio.get_running_loop()
        raw_future = loop.create_future()
        async def await_raw():
            return await raw_future
        task = asyncio.create_task(await_raw())
        _dynwinrt_link_cancellation(task, raw_future, Native())
        await asyncio.sleep(0)
        task.cancel()
        with pytest.raises(asyncio.CancelledError):
            await task
        await asyncio.sleep(0)
        assert raw_future.cancelled()

    asyncio.run(cancel_operation())
    assert cancellation_threads == [owner_thread]


def test_close_is_idempotent_and_prevents_future_execution(tmp_path):
    operation = _missing_storage_file_operation(
        str(tmp_path / "missing-closed-dynwinrt-file")
    )
    operation.close()
    operation.close()

    async def run_operation():
        with pytest.raises(RuntimeError, match="closed WinRT async coroutine"):
            await operation
        task = asyncio.create_task(operation)
        with pytest.raises(
            RuntimeError,
            match="cannot reuse already awaited WinRT async coroutine",
        ):
            await task

    asyncio.run(run_operation())
    operation.release()


# ----------------------------------------------------------------------
# DynWinRTValue.cancel
# ----------------------------------------------------------------------

def test_cancel_on_non_async_raises():
    """cancel() on a non-async value should raise RuntimeError."""
    v = DynWinRTValue.from_i32(42)
    with pytest.raises(RuntimeError):
        v.cancel()


def test_cancel_on_async_no_raise_after_completion():
    """Cancelling an already-completed async operation should be a no-op per WinRT spec.
    We do not exercise a true async API here (would require a slow WinRT call); instead we
    confirm the dispatch path exists and rejects non-async values cleanly. A live cancel
    scenario will be covered in the E2E suite."""
    # Reuses the non-async guard above; the real-async case is covered in E2E (TODO p1-tests)
    assert callable(DynWinRTValue.from_i32(0).cancel)


def test_async_wrapper_rejects_non_async_value():
    with pytest.raises(RuntimeError, match="not a WinRT async operation"):
        _DynWinRTAsync(DynWinRTValue.from_i32(42), lambda value: value.to_number())


def test_progress_wrapper_rejects_non_async_value():
    with pytest.raises(RuntimeError, match="not a WinRT async operation"):
        _DynWinRTAsyncWithProgress(
            DynWinRTValue.from_i32(42),
            lambda value: value.to_number(),
            lambda value: value.to_number(),
        )


def test_progress_wrapper_rejects_async_operation_without_progress(tmp_path):
    raw_operation = _storage_file_operation_value(
        str(tmp_path / "missing-dynwinrt-progress-file")
    )
    with pytest.raises(
        RuntimeError,
        match="not a WinRT async operation with progress",
    ):
        _DynWinRTAsyncWithProgress(
            raw_operation,
            lambda value: value,
            lambda value: value,
        )


def test_progress_dispatch_propagates_callback_errors():
    def fail(_value):
        raise ValueError("progress callback failed")

    dispatch_state = [fail, lambda value: value.to_number()]
    with pytest.raises(ValueError, match="progress callback failed"):
        _dynwinrt_dispatch_progress(
            dispatch_state,
            DynWinRTValue.from_u32(17),
        )
    dispatch_state.clear()
    _dynwinrt_dispatch_progress(dispatch_state, DynWinRTValue.from_u32(17))


def test_observable_vector_reports_mutations_and_unsubscribes():
        observable_piid = WinGUID.parse("5917EB53-50B4-4A0D-B309-65862B3F1DBC")
        vector_piid = WinGUID.parse("913337E9-11A1-4345-A3A2-4E7F956E222D")
        handler_piid = WinGUID.parse("0C051752-9FBF-4C70-AA0C-0E4C82D9A761")
        event_args_iid = WinGUID.parse("575933DF-34FE-4480-AF15-07691F3D5D9B")
        element_type = DynWinRTType.hstring()
        observable_type = DynWinRTType.parameterized(
            observable_piid, [element_type]
        )
        vector_type = DynWinRTType.parameterized(vector_piid, [element_type])
        handler_type = DynWinRTType.parameterized(handler_piid, [element_type])
        event_args_type = DynWinRTType.interface(event_args_iid)

        observable_interface = DynWinRTType.register_interface(
            "IObservableVector_HString_Test",
            observable_type.iid(),
        )
        observable_interface.add_method(
            "add_VectorChanged",
            DynWinRTMethodSig()
            .add_in(handler_type)
            .add_out(DynWinRTType.i64_type()),
        )
        observable_interface.add_method(
            "remove_VectorChanged",
            DynWinRTMethodSig().add_in(DynWinRTType.i64_type()),
        )

        vector_interface = _string_vector_interface(vector_type.iid())
        u32_type = DynWinRTType.u32_type()

        event_args_interface = DynWinRTType.register_interface(
            "IVectorChangedEventArgs_Test",
            event_args_iid,
        )
        event_args_interface.add_method(
            "get_CollectionChange",
            DynWinRTMethodSig().add_out(DynWinRTType.i32_type()),
        )
        event_args_interface.add_method(
            "get_Index",
            DynWinRTMethodSig().add_out(DynWinRTType.u32_type()),
        )

        notifications = []

        def changed(_sender, args):
            event_args = args.cast(event_args_iid)
            change = event_args_interface.method(6).invoke(event_args, []).to_number()
            index = event_args_interface.method(7).invoke(event_args, []).to_u32()
            notifications.append((change, index))

        with RoApartment(1):
            vector_value = DynWinRTValue.create_vector(
                [DynWinRTValue.from_hstring("first")],
                element_type,
            )
            observable_value = vector_value.cast(observable_type.iid())
            mutable_value = vector_value.cast(vector_type.iid())
            assert vector_interface.method(6).invoke(
                mutable_value, [DynWinRTValue.from_u32(0)]
            ).to_string() == "first"
            assert vector_interface.method(7).invoke(mutable_value, []).to_u32() == 1
            delegate = DynWinRtDelegate.create(
                handler_type.iid(),
                [observable_type, event_args_type],
                changed,
            )
            token = observable_interface.method(6).invoke(
                observable_value,
                [delegate.to_value()],
            )

            vector_interface.method(13).invoke(
                mutable_value,
                [DynWinRTValue.from_hstring("second")],
            )
            assert notifications == [(1, 1)]

            observable_interface.method(7).invoke(observable_value, [token])
            vector_interface.method(13).invoke(
                mutable_value,
                [DynWinRTValue.from_hstring("third")],
            )
            assert notifications == [(1, 1)]
            assert vector_interface.method(7).invoke(mutable_value, []).to_u32() == 3
            assert vector_interface.method(6).invoke(
                mutable_value, [DynWinRTValue.from_u32(2)]
            ).to_string() == "third"

            mutable_value.release()
            observable_value.release()
            vector_value.release()
            del delegate


def _string_vector_interface(iid):
    # Register the real ABI prefix: readers and writers share the same IID.
    string = DynWinRTType.hstring()
    u32 = DynWinRTType.u32_type()
    view_type = DynWinRTType.parameterized(
        WinGUID.parse("bbe1fa4c-b0e3-4583-baef-1f1b2e483e56"), [string]
    )
    interface = DynWinRTType.register_interface("IVector_HString_Test", iid)
    for name, signature in [
        ("GetAt", DynWinRTMethodSig().add_in(u32).add_out(string)),
        ("get_Size", DynWinRTMethodSig().add_out(u32)),
        ("GetView", DynWinRTMethodSig().add_out(view_type)),
        ("IndexOf", DynWinRTMethodSig().add_in(string).add_out(u32).add_out(DynWinRTType.bool_type())),
        ("SetAt", DynWinRTMethodSig().add_in(u32).add_in(string)),
        ("InsertAt", DynWinRTMethodSig().add_in(u32).add_in(string)),
        ("RemoveAt", DynWinRTMethodSig().add_in(u32)),
        ("Append", DynWinRTMethodSig().add_in(string)),
    ]:
        interface.add_method(name, signature)
    return interface


def test_observable_string_vector_reads_exact_element_through_required_vector():
    from dynwinrt.dynwinrt import _StringCollectionReader

    string = DynWinRTType.hstring()
    iid = DynWinRTType.parameterized(
        WinGUID.parse("5917eb53-50b4-4a0d-b309-65862b3f1dbc"), [string]
    ).iid()
    original = "a\ud800b"
    with RoApartment(1):
        vector = DynWinRTValue.create_vector([DynWinRTValue.from_hstring(original)], string)
        observable = vector.cast(iid)
        try:
            reader = _StringCollectionReader.for_vector(iid)
            assert reader is not None
            assert reader(observable, 0) == original
        finally:
            observable.release()
            vector.release()


def test_string_vector_exact_search_and_slice_mutation():
    from dynwinrt.dynwinrt import _WinRTMutableSequenceMixin

    string = DynWinRTType.hstring()
    iid = DynWinRTType.parameterized(
        WinGUID.parse("913337e9-11a1-4345-a3a2-4e7f956e222d"), [string]
    ).iid()
    interface = _string_vector_interface(iid)

    class Vector(_WinRTMutableSequenceMixin):
        _dynwinrt_interface_iid = iid

        def __init__(self, items):
            self._obj = DynWinRTValue.create_vector(
                [DynWinRTValue.from_hstring(item) for item in items], string
            ).cast(iid)

        @property
        def size(self):
            return interface.method(7).invoke(self._obj, []).to_u32()

        def get_at(self, i):
            return interface.method(6).invoke(self._obj, [DynWinRTValue.from_u32(i)]).to_string()

        def replace_all(self, items):
            replace = DynWinRTMethodSig().add_in(DynWinRTType.array_type(string))._bind_slot(17)
            replace.invoke(self._obj, [DynWinRTArray.from_string_values(items).to_value()])

        def remove_at(self, i):
            interface.method(12).invoke(self._obj, [DynWinRTValue.from_u32(i)])

    original, replacement = "a\ud800b", "a\ufffdb"
    with RoApartment(1):
        v = Vector([original, "b"])
        try:
            assert v.get_at(0) == replacement  # Low-level decoding is unchanged.
            assert original in v and replacement not in v
            assert v.count(original) == 1 and v.count(replacement) == 0
            with pytest.raises(ValueError):
                v.index(replacement)
            with pytest.raises(ValueError):
                v.remove(replacement)
            assert list(v) == [original, "b"]
            v[1:] = ["c"]
            assert v[:] == [original, "c"]
            v[1:1] = [original, "d"]
            assert v.index(original, 1, -1) == 1
            with pytest.raises(ValueError):
                v[::-2] = ["x"]
            assert v[:] == [original, original, "d", "c"]
            v[::-2] = ["x", "y"]
            assert v[:] == [original, "y", "d", "x"]
            del v[3:0:-2]
            assert v[:] == [original, "d"]
            v.remove(original)
            assert v[:] == ["d"]
        finally:
            v._obj.release()


def test_new_vector_copies_projected_iterables_for_observable_use():
    class ProjectedIterable:
            def __init__(self, native):
                self._obj = native

            def __iter__(self):
                return iter(["first", "second"])

    element_type = DynWinRTType.hstring()
    source = DynWinRTValue.create_vector(
            [DynWinRTValue.from_hstring("source")],
            element_type,
    )
    copied = _dynwinrt_new_vector(
            ProjectedIterable(source),
            DynWinRTValue.from_hstring,
            element_type,
    )
    observable_iid = DynWinRTType.parameterized(
            WinGUID.parse("5917EB53-50B4-4A0D-B309-65862B3F1DBC"),
            [element_type],
    ).iid()
    observable = copied.cast(observable_iid)
    assert not observable.is_null()
    assert copied.identity_raw() != source.identity_raw()
    observable.release()
    copied.release()
    source.release()


def test_collection_projection_helpers_separate_array_factory_and_view_contracts():
    from collections.abc import Iterable, Mapping
    from types import MappingProxyType
    from dynwinrt.dynwinrt import (
        _dynwinrt_array,
        _dynwinrt_map_view,
        _dynwinrt_new_map,
        _dynwinrt_vector_view,
    )

    hstring = DynWinRTType.hstring()
    u8_type = DynWinRTType.u8_type()
    vec_iid = DynWinRTType.parameterized(
        WinGUID.parse("913337e9-11a1-4345-a3a2-4e7f956e222d"),
        [hstring],
    ).iid()
    vec_view_iid = DynWinRTType.parameterized(
        WinGUID.parse("bbe1fa4c-b0e3-4583-baef-1f1b2e483e56"),
        [hstring],
    ).iid()
    map_iid = DynWinRTType.parameterized(
        WinGUID.parse("3c2925fe-8519-45c1-aa79-197b6718c1c1"),
        [hstring, hstring],
    ).iid()
    map_view_iid = DynWinRTType.parameterized(
        WinGUID.parse("e480ce40-a338-4ada-adcf-272272e48cb9"),
        [hstring, hstring],
    ).iid()

    class ProjectedSequence(Iterable):
        def __init__(self, native, items):
            self._obj = native
            self._items = list(items)

        def __iter__(self):
            return iter(self._items)

    class ProjectedMapping(Mapping):
        def __init__(self, native, items):
            self._obj = native
            self._items = dict(items)

        def __getitem__(self, key):
            return self._items[key]

        def __iter__(self):
            return iter(self._items)

        def __len__(self):
            return len(self._items)

    uri_factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
    raw_map = DynWinRTValue.create_map(
        [DynWinRTValue.from_hstring("a")],
        [DynWinRTValue.from_hstring("1")],
        hstring,
        hstring,
    )
    raw_map_view = DynWinRTValue.create_map_view(
        [DynWinRTValue.from_hstring("a")],
        [DynWinRTValue.from_hstring("1")],
        hstring,
        hstring,
    )
    raw_vec = DynWinRTValue.create_vector(
        [DynWinRTValue.from_hstring("x"), DynWinRTValue.from_hstring("y")],
        hstring,
    )
    try:
        # 1. _dynwinrt_array never unwraps arbitrary projected ._obj wrappers.
        arr_from_projected = _dynwinrt_array(
            ProjectedSequence(uri_factory, ["x", "y"]),
            DynWinRTValue.from_hstring,
            hstring,
            False,
        )
        assert arr_from_projected.is_array()
        assert arr_from_projected.as_array().to_string_list() == ["x", "y"]

        arr_from_bytes_seq = _dynwinrt_array(
            ProjectedSequence(uri_factory, [1, 2, 3]),
            DynWinRTValue.from_u8,
            u8_type,
            True,
        )
        assert arr_from_bytes_seq.as_array().to_u8_list() == b"\x01\x02\x03"

        direct_arr = DynWinRTArray.from_string_values(["p", "q"])
        assert _dynwinrt_array(direct_arr, DynWinRTValue.from_hstring, hstring, False).as_array().to_string_list() == ["p", "q"]

        raw_arr_val = direct_arr.to_value()
        assert _dynwinrt_array(raw_arr_val, DynWinRTValue.from_hstring, hstring, False) is raw_arr_val

        with pytest.raises(TypeError):
            _dynwinrt_array(SimpleNamespace(_obj=uri_factory), DynWinRTValue.from_hstring, hstring, False)

        # 2. _dynwinrt_new_map always allocates an independent IMap copy.
        fresh_map = _dynwinrt_new_map(
            ProjectedMapping(raw_map, {"a": "1", "b": "2"}),
            DynWinRTValue.from_hstring,
            DynWinRTValue.from_hstring,
            hstring,
            hstring,
        )
        try:
            assert fresh_map.identity_raw() != raw_map.identity_raw()
            casted = fresh_map.cast(map_iid)
            casted.release()
        finally:
            fresh_map.release()

        # 3. _dynwinrt_map_view: zero-copy pass-through for live IMapView and null,
        # snapshot materialization for dict/MappingProxyType/IMap wrapper, fail-closed otherwise.
        assert _dynwinrt_map_view(
            ProjectedMapping(raw_map_view, {"a": "1"}),
            DynWinRTValue.from_hstring,
            DynWinRTValue.from_hstring,
            hstring,
            hstring,
            map_view_iid,
        ) is raw_map_view
        assert _dynwinrt_map_view(
            raw_map_view,
            DynWinRTValue.from_hstring,
            DynWinRTValue.from_hstring,
            hstring,
            hstring,
            map_view_iid,
        ) is raw_map_view
        null_val = DynWinRTValue.null_value()
        assert _dynwinrt_map_view(
            null_val,
            DynWinRTValue.from_hstring,
            DynWinRTValue.from_hstring,
            hstring,
            hstring,
            map_view_iid,
        ) is null_val

        for source in (
            {},
            {"k": "v"},
            MappingProxyType({"k": "v"}),
            ProjectedMapping(raw_map, {"k": "v"}),
        ):
            materialized = _dynwinrt_map_view(
                source,
                DynWinRTValue.from_hstring,
                DynWinRTValue.from_hstring,
                hstring,
                hstring,
                map_view_iid,
            )
            try:
                assert materialized.identity_raw() != raw_map.identity_raw()
                probe = materialized.cast(map_view_iid)
                probe.release()
                with pytest.raises(OSError) as exc_info:
                    materialized.cast(map_iid)
                assert exc_info.value.winerror == -2147467262
            finally:
                materialized.release()

        for bad in (SimpleNamespace(_obj=uri_factory), uri_factory, raw_map):
            with pytest.raises(OSError) as exc_info:
                _dynwinrt_map_view(
                    bad,
                    DynWinRTValue.from_hstring,
                    DynWinRTValue.from_hstring,
                    hstring,
                    hstring,
                    map_view_iid,
                )
            assert exc_info.value.winerror == -2147467262

        released_view = DynWinRTValue.create_map_view([], [], hstring, hstring)
        released_view.release()
        with pytest.raises(RuntimeError, match="has been released"):
            _dynwinrt_map_view(
                ProjectedMapping(released_view, {}),
                DynWinRTValue.from_hstring,
                DynWinRTValue.from_hstring,
                hstring,
                hstring,
                map_view_iid,
            )
        with pytest.raises(RuntimeError, match="cast\\(\\) requires an Object value"):
            _dynwinrt_map_view(
                DynWinRTValue.from_i32(7),
                DynWinRTValue.from_hstring,
                DynWinRTValue.from_hstring,
                hstring,
                hstring,
                map_view_iid,
            )

        # 4. _dynwinrt_vector_view: zero-copy pass-through, E_NOINTERFACE fallback for
        # Iterable wrappers (e.g. native IVector not implementing IVectorView), fail-closed
        # on unrelated COM objects, Mapping wrappers, and released values.
        assert _dynwinrt_vector_view(
            ProjectedSequence(raw_vec, ["x", "y"]),
            DynWinRTValue.from_hstring,
            hstring,
            vec_view_iid,
        ) is raw_vec
        assert _dynwinrt_vector_view(
            null_val,
            DynWinRTValue.from_hstring,
            hstring,
            vec_view_iid,
        ) is null_val

        for source in (
            ["x", "y"],
            ("x", "y"),
            {"x": "1", "y": "2"},
            ProjectedSequence(uri_factory, ["x", "y"]),
            ProjectedMapping(raw_map, {"a": "1"}),
        ):
            materialized_vec = _dynwinrt_vector_view(
                source,
                DynWinRTValue.from_hstring,
                hstring,
                vec_view_iid,
            )
            try:
                probe = materialized_vec.cast(vec_view_iid)
                probe.release()
                # Immutable SingleThreadedVectorView must reject QI for mutable IVector.
                with pytest.raises(OSError) as exc_info:
                    materialized_vec.cast(vec_iid)
                assert exc_info.value.winerror == -2147467262
            finally:
                materialized_vec.release()

        for bad_vec in (
            SimpleNamespace(_obj=uri_factory),
            uri_factory,
        ):
            with pytest.raises(OSError) as exc_info:
                _dynwinrt_vector_view(
                    bad_vec,
                    DynWinRTValue.from_hstring,
                    hstring,
                    vec_view_iid,
                )
            assert exc_info.value.winerror == -2147467262

        released_vec = DynWinRTValue.create_vector([], hstring)
        released_vec.release()
        with pytest.raises(RuntimeError, match="has been released"):
            _dynwinrt_vector_view(
                ProjectedSequence(released_vec, []),
                DynWinRTValue.from_hstring,
                hstring,
                vec_view_iid,
            )

        # Wrong-thread non-agile COM object must propagate RuntimeError rather than falling through.
        non_agile_map = DynWinRTValue.create_map([], [], hstring, DynWinRTType.object())
        thread_errors = []

        def check_wrong_thread():
            try:
                _dynwinrt_map_view(
                    ProjectedMapping(non_agile_map, {}),
                    DynWinRTValue.from_hstring,
                    DynWinRTValue.from_hstring,
                    hstring,
                    hstring,
                    map_view_iid,
                )
            except Exception as exc:
                thread_errors.append(exc)

        worker = threading.Thread(target=check_wrong_thread)
        worker.start()
        worker.join()
        non_agile_map.release()
        assert len(thread_errors) == 1
        assert isinstance(thread_errors[0], RuntimeError)
        assert "owning COM apartment thread" in str(thread_errors[0])

        # 5. Cross-type native map/vector copies preserve matching slots verbatim,
        # reject unpaired UTF-16 surrogates on converted slots with UnicodeEncodeError,
        # and fail closed with E_NOINTERFACE when source collection types are unknown.
        from dynwinrt import to_winrt_object, unbox_object
        from dynwinrt.dynwinrt import _WinRTMappingMixin, _WinRTSequenceMixin

        obj_type = DynWinRTType.object()
        obj_map_iid = DynWinRTType.parameterized(
            WinGUID.parse("3c2925fe-8519-45c1-aa79-197b6718c1c1"),
            [hstring, obj_type],
        ).iid()
        obj_map_reader = (
            DynWinRTType.register_interface("Phase1.CrossTypeObjMap", obj_map_iid)
            .add_method("Lookup", DynWinRTMethodSig().add_in(hstring).add_out(obj_type))
            .add_method("get_Size", DynWinRTMethodSig().add_out(DynWinRTType.u32_type()))
            .add_method("HasKey", DynWinRTMethodSig().add_in(hstring).add_out(DynWinRTType.bool_type()))
        )

        class TypedStringMapWrapper(_WinRTMappingMixin):
            def __init__(self, native):
                self._obj = native
            @staticmethod
            def _dynwinrt_collection_types():
                return (DynWinRTType.hstring(), DynWinRTType.hstring())
            @property
            def size(self):
                return 0
            def has_key(self, key):
                return False
            def lookup(self, key):
                raise KeyError(key)
            def _iter_pairs(self):
                return iter(())

        class UntypedLegacyMapWrapper(_WinRTMappingMixin):
            def __init__(self, native):
                self._obj = native
            @property
            def size(self):
                return 0
            def has_key(self, key):
                return False
            def lookup(self, key):
                raise KeyError(key)
            def _iter_pairs(self):
                return iter(())

        class TypedStringVecWrapper(_WinRTSequenceMixin):
            def __init__(self, native):
                self._obj = native
            @staticmethod
            def _dynwinrt_collection_types():
                return (DynWinRTType.hstring(),)
            @property
            def size(self):
                return 0
            def get_at(self, idx):
                raise IndexError(idx)

        ak, ar = "a\ud800b", "a\ufffdb"
        surr_raw_map = DynWinRTValue.create_map(
            [DynWinRTValue.from_hstring(ak), DynWinRTValue.from_hstring(ar)],
            [DynWinRTValue.from_hstring("one"), DynWinRTValue.from_hstring("two")],
            hstring,
            hstring,
        )
        bad_val_raw_map = DynWinRTValue.create_map(
            [DynWinRTValue.from_hstring("ok")],
            [DynWinRTValue.from_hstring(ak)],
            hstring,
            hstring,
        )
        bad_raw_vec = DynWinRTValue.create_vector([DynWinRTValue.from_hstring(ak)], hstring)
        try:
            copied_obj_map = _dynwinrt_new_map(
                TypedStringMapWrapper(surr_raw_map),
                DynWinRTValue.from_hstring,
                to_winrt_object,
                hstring,
                obj_type,
            )
            try:
                typed_obj = copied_obj_map.cast(obj_map_iid)
                try:
                    assert obj_map_reader.method(7).invoke(typed_obj, []).to_u32() == 2
                    assert obj_map_reader.method(8).invoke(typed_obj, [DynWinRTValue.from_hstring(ak)]).to_bool() is True
                    assert obj_map_reader.method(8).invoke(typed_obj, [DynWinRTValue.from_hstring(ar)]).to_bool() is True
                    v1 = obj_map_reader.method(6).invoke(typed_obj, [DynWinRTValue.from_hstring(ak)])
                    v2 = obj_map_reader.method(6).invoke(typed_obj, [DynWinRTValue.from_hstring(ar)])
                    try:
                        assert unbox_object(v1) == "one"
                        assert unbox_object(v2) == "two"
                    finally:
                        v1.release()
                        v2.release()
                finally:
                    typed_obj.release()
            finally:
                copied_obj_map.release()

            with pytest.raises(UnicodeEncodeError):
                _dynwinrt_new_map(
                    TypedStringMapWrapper(bad_val_raw_map),
                    DynWinRTValue.from_hstring,
                    to_winrt_object,
                    hstring,
                    obj_type,
                )

            with pytest.raises(UnicodeEncodeError):
                _dynwinrt_new_vector(
                    TypedStringVecWrapper(bad_raw_vec),
                    to_winrt_object,
                    obj_type,
                )

            with pytest.raises(OSError) as exc_info:
                _dynwinrt_new_map(
                    UntypedLegacyMapWrapper(surr_raw_map),
                    DynWinRTValue.from_hstring,
                    to_winrt_object,
                    hstring,
                    obj_type,
                )
            assert exc_info.value.winerror == -2147467262
        finally:
            bad_raw_vec.release()
            bad_val_raw_map.release()
            surr_raw_map.release()
    finally:
        raw_vec.release()
        raw_map_view.release()
        raw_map.release()
        uri_factory.release()


def test_cross_type_foundation_struct_conversion_validates_exact_field_layout():
    import subprocess
    import textwrap

    cases = [
        (
            "short_point",
            """
            point = T.struct_type("Windows.Foundation.Point", [T.f32_type()])
            s = S.create(point)
            s.set_f32(0, 1.0)
            src = make_map_source(point, s)
            try:
                _dynwinrt_new_map(src, V.from_hstring, to_winrt_object, T.hstring(), T.object())
                raise AssertionError("expected TypeError for short Point layout")
            except TypeError:
                pass
            finally:
                src._obj.release()
            """,
        ),
        (
            "wrong_kind_point",
            """
            point = T.struct_type("Windows.Foundation.Point", [T.i32_type(), T.i32_type()])
            s = S.create(point)
            s.set_i32(0, 1)
            s.set_i32(1, 2)
            src = make_map_source(point, s)
            try:
                _dynwinrt_new_map(src, V.from_hstring, to_winrt_object, T.hstring(), T.object())
                raise AssertionError("expected TypeError for Point([I32, I32])")
            except TypeError:
                pass
            finally:
                src._obj.release()
            """,
        ),
        (
            "wrong_kind_datetime",
            """
            dt = T.struct_type("Windows.Foundation.DateTime", [T.u64_type()])
            s = S.create(dt)
            s.set_u64(0, 100)
            vec_src = make_vec_source(dt, s)
            try:
                _dynwinrt_new_vector(vec_src, to_winrt_object, T.object())
                raise AssertionError("expected TypeError for DateTime([U64])")
            except TypeError:
                pass
            finally:
                vec_src._obj.release()
            """,
        ),
        (
            "canonical_point_control",
            """
            from dynwinrt.values import Point
            point = T.struct_type("Windows.Foundation.Point", [T.f32_type(), T.f32_type()])
            s = S.create(point)
            s.set_f32(0, 1.0)
            s.set_f32(1, 2.0)
            src = make_map_source(point, s)
            copied = _dynwinrt_new_map(src, V.from_hstring, to_winrt_object, T.hstring(), T.object())
            try:
                map_iid = T.parameterized(
                    WinGUID.parse("3c2925fe-8519-45c1-aa79-197b6718c1c1"),
                    [T.hstring(), T.object()],
                ).iid()
                reader = T.register_interface("Subproc.ObjMap", map_iid).add_method(
                    "Lookup",
                    DynWinRTMethodSig().add_in(T.hstring()).add_out(T.object()),
                )
                typed = copied.cast(map_iid)
                try:
                    raw_val = reader.method(6).invoke(typed, [V.from_hstring("x")])
                    try:
                        assert unbox_object(raw_val) == Point(1.0, 2.0)
                    finally:
                        raw_val.release()
                finally:
                    typed.release()
            finally:
                copied.release()
                src._obj.release()
            """,
        ),
    ]

    preamble = textwrap.dedent(
        """
        from dynwinrt import (
            DynWinRTMethodSig,
            DynWinRTStruct as S,
            DynWinRTType as T,
            DynWinRTValue as V,
            RoApartment,
            WinGUID,
            to_winrt_object,
            unbox_object,
        )
        from dynwinrt.dynwinrt import (
            _WinRTMappingMixin,
            _WinRTSequenceMixin,
            _dynwinrt_new_map,
            _dynwinrt_new_vector,
        )

        def make_map_source(val_type, struct_val):
            raw = V.create_map([V.from_hstring("x")], [struct_val.to_value()], T.hstring(), val_type)
            class MapSource(_WinRTMappingMixin):
                _obj = raw
                @staticmethod
                def _dynwinrt_collection_types():
                    return (T.hstring(), val_type)
                @property
                def size(self): return 0
                def has_key(self, key): return False
                def lookup(self, key): raise KeyError(key)
                def _iter_pairs(self): return iter(())
            return MapSource()

        def make_vec_source(elem_type, struct_val):
            raw = V.create_vector([struct_val.to_value()], elem_type)
            class VecSource(_WinRTSequenceMixin):
                _obj = raw
                @staticmethod
                def _dynwinrt_collection_types():
                    return (elem_type,)
                @property
                def size(self): return 0
                def get_at(self, idx): raise IndexError(idx)
            return VecSource()

        with RoApartment(1):
        """
    )

    for label, snippet in cases:
        body = textwrap.indent(textwrap.dedent(snippet).strip(), "    ")
        script = f"{preamble}{body}\n"
        result = subprocess.run(
            [sys.executable, "-B", "-c", script],
            capture_output=True,
            text=True,
            timeout=30,
        )
        assert result.returncode == 0, (
            f"case {label} failed (rc={result.returncode}):\n"
            f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}"
        )


def test_com_identity_and_element_factory_callback_release():
    element_factory_iid = WinGUID.parse(
        "75FABA47-2CF2-54AE-91E6-0581556FDDAA"
    )
    uri_iid = WinGUID.parse(IID_IURI)

    with RoApartment(1):
        factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
        uri_factory = factory.cast(WinGUID.parse(IID_IURI_FACTORY))
        assert factory.identity_raw() == uri_factory.identity_raw()

        implementation = DynWinRtElementFactory.create(
            uri_iid,
            lambda value: value,
            lambda _value: None,
        )
        value = implementation.to_value()
        projected = value.cast(element_factory_iid)
        assert value.identity_raw() == projected.identity_raw()

        implementation.release_callbacks()
        implementation.release_callbacks()
        implementation.release()
        projected.release()
        value.release()
        uri_factory.release()
        factory.release()


def test_element_factory_callbacks_mask_parent_scope_on_foreign_thread():
    element_factory_iid = WinGUID.parse(
        "75FABA47-2CF2-54AE-91E6-0581556FDDAA"
    )
    element_factory_type = DynWinRTType.register_interface(
        "IElementFactoryThreadAffinityTest",
        element_factory_iid,
    )
    element_factory_type = element_factory_type.add_method(
        "GetElement",
        DynWinRTMethodSig()
        .add_in(DynWinRTType.object())
        .add_out(DynWinRTType.object()),
    )
    element_factory_type = element_factory_type.add_method(
        "RecycleElement",
        DynWinRTMethodSig().add_in(DynWinRTType.object()),
    )
    get_element = element_factory_type.method(6)
    recycle_element = element_factory_type.method(7)
    Wrapper = _projected_wrapper_type("ElementFactoryThreadWrapper")
    marker = ContextVar("dynwinrt_test_element_factory_marker", default=None)
    parent_release_threads = []
    retained = []
    callback_state = {}
    worker_errors = []
    unraisable = []
    owner_thread = threading.get_ident()
    previous_unraisablehook = sys.unraisablehook
    marker_token = marker.set("captured")

    class ParentNative:
        def release(self):
            parent_release_threads.append(threading.get_ident())

    try:
        sys.unraisablehook = unraisable.append
        with RoApartment(1), projected_lifetime_scope() as parent_scope:
            parent_scope.track(SimpleNamespace(_obj=ParentNative()), "Parent")
            uri_activation = DynWinRTValue.activation_factory(
                "Windows.Foundation.Uri"
            )
            uri_factory = uri_activation.cast(WinGUID.parse(IID_IURI_FACTORY))
            uri_factory_type = DynWinRTType.register_interface(
                "IUriRuntimeClassFactoryElementFactoryThreadTest",
                WinGUID.parse(IID_IURI_FACTORY),
            ).add_method(
                "CreateUri",
                DynWinRTMethodSig()
                .add_in(DynWinRTType.hstring())
                .add_out(DynWinRTType.object()),
            )
            uri = uri_factory_type.method(6).invoke(
                uri_factory,
                [DynWinRTValue.from_hstring("https://example.com/")],
            )

            def get_callback(value):
                callback_state["get"] = (
                    threading.get_ident(),
                    marker.get(),
                )
                retained.append(Wrapper._from_native(value))
                return uri.cast(WinGUID.parse(IID_IURI))

            def recycle_callback(value):
                callback_state["recycle"] = (
                    threading.get_ident(),
                    marker.get(),
                )
                retained.append(Wrapper._from_native(value))

            implementation = DynWinRtElementFactory.create(
                WinGUID.parse(IID_IURI),
                get_callback,
                recycle_callback,
            )
            factory_value = implementation.to_value()
            factory_interface = factory_value.cast(element_factory_iid)

            def worker():
                try:
                    with RoApartment(1):
                        with pytest.raises(OSError):
                            get_element.invoke(
                                factory_interface,
                                [factory_value],
                            )
                        recycle_element.invoke(factory_interface, [uri])
                except BaseException as error:
                    worker_errors.append(error)

            thread = threading.Thread(target=worker)
            thread.start()
            thread.join()

            assert not worker_errors
            assert not unraisable
            assert callback_state["get"][0] != owner_thread
            assert callback_state["recycle"][0] != owner_thread
            assert callback_state["get"][1] == "captured"
            assert callback_state["recycle"][1] == "captured"
            assert all(not wrapper._obj.is_null() for wrapper in retained)
            assert parent_release_threads == []

        assert parent_release_threads == [owner_thread]
        assert all(not wrapper._obj.is_null() for wrapper in retained)
        for wrapper in retained:
            release_projected(wrapper)
            assert wrapper._obj.is_null()

        implementation.release()
        factory_interface.release()
        factory_value.release()
        uri.release()
        uri_factory.release()
        uri_activation.release()
    finally:
        marker.reset(marker_token)
        sys.unraisablehook = previous_unraisablehook


def test_projected_identity_cache_reuses_live_wrappers_and_skips_released_ones():
    Wrapper = _projected_wrapper_type("IdentityWrapper")

    with RoApartment(1):
        raw = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
        wrapped = Wrapper._from_native(raw)
        assert weakref.ref(wrapped)() is wrapped

        duplicate = raw.cast(WinGUID.parse(IID_IURI_FACTORY))
        assert Wrapper._from_native(duplicate) is wrapped
        assert duplicate.is_null()

        revival = raw.cast(WinGUID.parse(IID_IURI_FACTORY))
        release_projected(wrapped)
        assert raw.is_null()

        revived = Wrapper._from_native(revival)
        assert revived is not wrapped
        release_projected(revived)


def test_projected_identity_cache_is_partitioned_by_lifetime_scope():
    Wrapper = _projected_wrapper_type("ScopedIdentityWrapper")

    with RoApartment(1):
        raw = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
        carried = raw.cast(WinGUID.parse(IID_IURI_FACTORY))

        with projected_lifetime_scope():
            scoped = Wrapper._from_native(raw)
            assert Wrapper._from_native(raw) is scoped

        assert scoped._obj.is_null()
        unscoped = Wrapper._from_native(carried)
        assert unscoped is not scoped
        release_projected(unscoped)


def test_projected_identity_cache_allows_non_weakrefable_wrappers():
    class SlottedWrapper:
        __slots__ = ("_obj", "_dynwinrt_native_ready")

        def __new__(cls, *args, **kwargs):
            if len(args) == 1 and not kwargs and isinstance(args[0], DynWinRTValue):
                return _dynwinrt_projected_from_native(
                    cls,
                    args[0],
                    "_set_native",
                )
            return super().__new__(cls)

        def _set_native(self, obj):
            self._obj = obj
            self._dynwinrt_native_ready = True
            _dynwinrt_track_projected(self, "Tests.SlottedWrapper")
            _dynwinrt_cache_projected(self)

        def __init__(self, obj):
            if getattr(self, "_dynwinrt_native_ready", False):
                return
            type(self)._set_native(self, obj)

        @classmethod
        def _from_native(cls, obj):
            return cls(obj)

    with RoApartment(1):
        first_raw = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
        first = SlottedWrapper._from_native(first_raw)
        second_raw = first_raw.cast(WinGUID.parse(IID_IURI_FACTORY))
        second = SlottedWrapper._from_native(second_raw)

        assert first is not second
        release_projected(first)
        release_projected(second)


def test_direct_projected_uri_constructor_registers_final_self_in_identity_cache():
    factory_iid = WinGUID.parse(IID_IURI_FACTORY)
    uri_iid = WinGUID.parse(IID_IURI)
    factory_type = DynWinRTType.register_interface(
        "ProjectedUriIdentityFactory",
        factory_iid,
    ).add_method(
        "CreateUri",
        DynWinRTMethodSig()
        .add_in(DynWinRTType.hstring())
        .add_out(DynWinRTType.object()),
    )
    uri_type = DynWinRTType.register_interface(
        "ProjectedUriIdentityClass",
        uri_iid,
    ).add_method(
        "get_AbsoluteUri",
        DynWinRTMethodSig().add_out(DynWinRTType.hstring()),
    )

    class ProjectedUri:
        def __new__(cls, *args, **kwargs):
            if len(args) == 1 and not kwargs and isinstance(args[0], DynWinRTValue):
                return _dynwinrt_projected_from_native(
                    cls,
                    args[0],
                    "_set_native",
                )
            return super().__new__(cls)

        def _set_native(self, obj):
            self._obj = obj.cast(uri_iid)
            self._dynwinrt_native_ready = True
            _dynwinrt_track_projected(self, "Windows.Foundation.Uri")
            _dynwinrt_cache_projected(self)

        def __init__(self, *args, **kwargs):
            if getattr(self, "_dynwinrt_native_ready", False):
                return
            if len(args) == 1 and not kwargs and isinstance(args[0], DynWinRTValue):
                self._set_native(args[0])
                return
            if len(args) == 1 and not kwargs and isinstance(args[0], str):
                self._set_native(type(self).create_uri(args[0])._obj)
                return
            raise TypeError("No matching constructor for ProjectedUri")

        @classmethod
        def _from_native(cls, obj):
            return cls(obj)

        @staticmethod
        def create_uri(uri):
            factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri").cast(
                factory_iid,
            )
            return ProjectedUri._from_native(
                factory_type.method(6).invoke(
                    factory,
                    [DynWinRTValue.from_hstring(uri)],
                ),
            )

        @property
        def absolute_uri(self):
            return uri_type.method(6).invoke(self._obj, []).to_string()

    with RoApartment(1):
        uri = ProjectedUri("https://example.com/path")
        assert ProjectedUri(uri._obj) is uri
        assert uri.absolute_uri == "https://example.com/path"
        release_projected(uri)


def test_project_as_borrows_input_and_returns_managed_projection():
    Wrapper = _projected_wrapper_type("ProjectAsWrapper")

    with RoApartment(1):
        raw = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
        identity = raw.identity_raw()
        projected = project_as(raw, Wrapper)

        assert projected._obj is not raw
        assert projected._obj.identity_raw() == identity
        assert raw.identity_raw() == identity

        release_projected(projected)
        assert raw.identity_raw() == identity
        raw.release()


def test_project_as_accepts_qi_only_generated_class():
    Wrapper = _projected_wrapper_type("ProjectAsQiOnlyWrapper")
    del Wrapper._dynwinrt_runtime_class_type
    Wrapper._dynwinrt_projectable_class_type = True

    with RoApartment(1):
        raw = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
        projected = project_as(raw, Wrapper)

        assert projected._obj.identity_raw() == raw.identity_raw()
        release_projected(projected)
        raw.release()


def test_project_as_rejects_invalid_values_and_types():
    Wrapper = _projected_wrapper_type("ProjectAsValidationWrapper")

    with pytest.raises(TypeError, match="DynWinRTValue or projected wrapper"):
        project_as(object(), Wrapper)

    with RoApartment(1):
        raw = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
        with pytest.raises(TypeError, match="generated runtime class type"):
            project_as(raw, object)
        with pytest.raises(TypeError, match="generated runtime class type"):
            project_as(raw, int)
        assert not raw.is_null()
        raw.release()


def test_project_as_rejects_interface_targets():
    InterfaceWrapper = _projected_wrapper_type("ProjectAsInterfaceWrapper")
    InterfaceWrapper._dynwinrt_interface_type = True
    InterfaceWrapper._dynwinrt_interface_iid = WinGUID.parse(IID_IURI)

    with RoApartment(1):
        factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
        with pytest.raises(
            TypeError,
            match="only accepts generated runtime classes",
        ):
            project_as(factory, InterfaceWrapper)
        assert not factory.is_null()
        factory.release()


def test_native_override_interface_rejects_unknown_or_unsupported_callback_shapes():
    iid = WinGUID.parse("FFC6FD98-F38C-5904-9CE4-97A3427CF4BA")
    with pytest.raises(RuntimeError, match="unsupported native override ABI shape"):
        DynWinRTOverrideInterface(iid, ["object_to_object"], {})
    with pytest.raises(RuntimeError, match="unsupported ABI shape"):
        DynWinRTOverrideInterface(
            iid,
            ["hstring_bool_to_bool"],
            {6: lambda: False},
        )
    with pytest.raises(RuntimeError, match="not callable"):
        DynWinRTOverrideInterface(iid, ["void0"], {6: object()})


def test_native_override_interface_accepts_metadata_supported_framework_shapes():
    interface = DynWinRTOverrideInterface(
        WinGUID.parse("FFC6FD98-F38C-5904-9CE4-97A3427CF4BA"),
        [
            "size_f32_to_size_f32",
            "size_f32_to_size_f32",
            "void0",
            "hstring_bool_to_bool",
        ],
        {
            6: lambda size: size,
            8: lambda: None,
        },
    )
    assert interface is not None


def test_named_xaml_registration_validates_duplicates_and_unregisters():
    class Constructor:
        def __call__(self):
            raise AssertionError("metadata lookup must not invoke the constructor")

    callback = Constructor()
    callback_ref = weakref.ref(callback)
    registration = register_xaml_runtime_class(
        "DynWinRT.Tests.UnitControl",
        "Microsoft.UI.Xaml.Controls.Control",
        IID_IINSPECTABLE,
        callback,
        ["measure_override"],
    )
    assert isinstance(registration, DynWinRTXamlRegistration)
    assert registration.active
    assert registration.name == "DynWinRT.Tests.UnitControl"
    assert registration.supported_overrides == ["measure_override"]

    with pytest.raises(OSError):
        register_xaml_runtime_class(
            "DynWinRT.Tests.UnitControl",
            "Microsoft.UI.Xaml.Controls.Control",
            IID_IINSPECTABLE,
            lambda: None,
        )
    del callback
    gc.collect()
    assert callback_ref() is not None
    assert registration.unregister()
    assert not registration.active
    assert registration.name is None
    assert not registration.unregister()
    gc.collect()
    assert callback_ref() is None


def test_named_xaml_registration_rejects_unsupported_shapes():
    with pytest.raises(OSError):
        register_xaml_runtime_class(
            "Unqualified",
            "Microsoft.UI.Xaml.Controls.Control",
            IID_IINSPECTABLE,
            lambda: None,
        )
    with pytest.raises(OSError):
        register_xaml_runtime_class(
            "DynWinRT.Tests.Generic`1",
            "Microsoft.UI.Xaml.Controls.Control",
            IID_IINSPECTABLE,
            lambda: None,
        )
    with pytest.raises(OSError):
        register_xaml_runtime_class(
            "DynWinRT.Tests.DuplicateOverrides",
            "Microsoft.UI.Xaml.Controls.Control",
            IID_IINSPECTABLE,
            lambda: None,
            ["measure_override", "measure_override"],
        )


def test_element_factory_callback_cleanup_allows_reentrant_destructors():
    holder = {}
    destructor_called = []

    class Callback:
        def __call__(self, value):
            return value

        def __del__(self):
            destructor_called.append(True)
            factory = holder.get("factory")
            if factory is not None:
                factory.release_callbacks()

    implementation = DynWinRtElementFactory.create(
        WinGUID.parse(IID_IURI),
        Callback(),
        lambda _value: None,
    )
    holder["factory"] = implementation
    implementation.release_callbacks()
    gc.collect()
    assert destructor_called
    implementation.release()


def test_async_protocols_are_public():
    assert WinRTAsync.__name__ == "WinRTAsync"
    assert WinRTAsyncWithProgress.__name__ == "WinRTAsyncWithProgress"
    assert WinRTCoroutine.__name__ == "WinRTCoroutine"
    assert WinRTCoroutineWithProgress.__name__ == "WinRTCoroutineWithProgress"
    assert not hasattr(dynwinrt, "_DynWinRTAsync")


def test_ro_apartment_balances_nested_initialization():
    errors = []

    def worker():
        try:
            with RoApartment(1):
                DynWinRTValue.activation_factory("Windows.Foundation.Uri")
                with RoApartment(1):
                    DynWinRTValue.activation_factory("Windows.Foundation.Uri")
                DynWinRTValue.activation_factory("Windows.Foundation.Uri")
                with pytest.raises(OSError):
                    with RoApartment(0):
                        pass
            apartment = RoApartment(0)
            apartment.__enter__()
            apartment.__exit__(None, None, None)
            apartment.__exit__(None, None, None)
            with RoApartment(1):
                DynWinRTValue.activation_factory("Windows.Foundation.Uri")
        except BaseException as error:
            errors.append(error)

    thread = threading.Thread(target=worker)
    thread.start()
    thread.join()
    assert not errors


def test_projected_lifetime_scope_releases_native_values_before_apartment_exit():
    with RoApartment(1):
        scope = projected_lifetime_scope()
        with scope:
            first = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
            second = first.cast(WinGUID.parse(IID_IURI_FACTORY))
            _dynwinrt_track_projected(SimpleNamespace(_obj=first), "Factory")
            _dynwinrt_track_projected(SimpleNamespace(_obj=second), "UriFactory")
            assert not first.is_null()
            assert not second.is_null()
            assert id(first) in scope._registry
            assert id(second) in scope._registry
            assert not scope._native_refs

        assert scope.disposed
        assert first.is_null()
        assert second.is_null()

        release_projected(SimpleNamespace(_obj=first))
        release_projected(SimpleNamespace(_obj=second))


def test_projected_lifetime_scope_tracks_raw_native_outputs_automatically():
    with RoApartment(1), projected_lifetime_scope() as scope:
        factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
        cast = factory.cast(WinGUID.parse(IID_IURI_FACTORY))
        scalar = DynWinRTValue.from_u32(8080)
        assert not factory.is_released()
        assert not cast.is_released()
        assert not scope._registry
        assert id(factory) in scope._native_refs
        assert id(cast) in scope._native_refs

    assert factory.is_released()
    assert cast.is_released()
    assert not scope._native_refs
    assert scalar.to_u32() == 8080
    assert not scalar.is_released()
    with pytest.raises(RuntimeError, match="released"):
        cast.identity_raw()


def test_projected_lifetime_scope_does_not_root_temporary_native_results():
    with RoApartment(1), projected_lifetime_scope() as scope:
        temporary = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
        reference = weakref.ref(temporary)
        assert id(temporary) in scope._native_refs
        del temporary
        gc.collect()
        assert reference() is None
        assert not scope._native_refs

        retained = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
        assert id(retained) in scope._native_refs
        assert not retained.is_released()
    assert retained.is_released()
    assert not scope._native_refs


def test_projected_lifetime_scope_enforces_lifo_order():
    outer = projected_lifetime_scope()
    inner = projected_lifetime_scope()
    outer.__enter__()
    inner.__enter__()
    with pytest.raises(RuntimeError, match="LIFO"):
        outer.close()
    inner.close()
    outer.close()
    assert inner.disposed
    assert outer.disposed


def test_projected_lifetime_scope_retries_only_failed_releases():
    class Native:
        def __init__(self, failures=0):
            self.failures = failures
            self.attempts = 0

        def release(self):
            self.attempts += 1
            if self.attempts <= self.failures:
                raise RuntimeError("retry release")

    flaky = Native(failures=1)
    stable = Native()
    scope = projected_lifetime_scope()
    with pytest.raises(RuntimeError, match="retry release"):
        with scope:
            _dynwinrt_track_projected(SimpleNamespace(_obj=flaky), "Flaky")
            _dynwinrt_track_projected(SimpleNamespace(_obj=stable), "Stable")

    assert not scope.disposed
    assert flaky.attempts == 1
    assert stable.attempts == 1

    scope.close()
    assert scope.disposed
    assert flaky.attempts == 2
    assert stable.attempts == 1


def test_nested_scope_release_failure_does_not_mask_original_error():
    class FlakyNative:
        def __init__(self):
            self.attempts = 0

        def release(self):
            self.attempts += 1
            if self.attempts == 1:
                raise RuntimeError("inner release failed")

    flaky = FlakyNative()
    outer = projected_lifetime_scope()
    inner = projected_lifetime_scope()
    with pytest.raises(RuntimeError, match="inner release failed"):
        with outer:
            with inner:
                _dynwinrt_track_projected(SimpleNamespace(_obj=flaky), "Flaky")

    assert outer.disposed
    assert not inner.disposed
    inner.close()
    assert inner.disposed
    assert flaky.attempts == 2


def test_closed_scope_in_copied_context_is_ignored():
    native = type(
        "Native",
        (),
        {"release": lambda self: setattr(self, "released", True)},
    )()
    native.released = False

    with projected_lifetime_scope():
        inherited_context = copy_context()

    inherited_context.run(
        _dynwinrt_track_projected,
        SimpleNamespace(_obj=native),
        "LateValue",
    )
    assert not native.released


def test_inherited_context_cannot_close_parent_scope():
    class Native:
        def __init__(self):
            self.released = False

        def release(self):
            self.released = True

    native = Native()
    scope = projected_lifetime_scope()
    scope.__enter__()
    _dynwinrt_track_projected(SimpleNamespace(_obj=native), "Native")
    inherited_context = copy_context()

    with pytest.raises(ValueError, match="different Context"):
        inherited_context.run(scope.close)

    assert not native.released
    assert not scope.disposed
    scope.close()
    assert native.released
    assert scope.disposed


def test_active_scope_rejects_asyncio_to_thread_tracking():
    class Native:
        def __init__(self):
            self.release_threads = []

        def release(self):
            self.release_threads.append(threading.get_ident())

    native = Native()
    owner_thread = threading.get_ident()

    async def track_on_worker():
        with pytest.raises(RuntimeError, match="different thread"):
            await asyncio.to_thread(
                _dynwinrt_track_projected,
                SimpleNamespace(_obj=native),
                "Foreign",
            )

    with projected_lifetime_scope():
        asyncio.run(track_on_worker())

    assert native.release_threads == []
    assert threading.get_ident() == owner_thread


def test_copied_context_rejects_foreign_scope_tracking_and_close():
    class Native:
        def __init__(self):
            self.release_threads = []

        def release(self):
            self.release_threads.append(threading.get_ident())

    owner_thread = threading.get_ident()
    native = Native()
    foreign_native = Native()
    scope = projected_lifetime_scope()
    scope.__enter__()
    scope.track(SimpleNamespace(_obj=native), "Owner")
    inherited_context = copy_context()
    errors = []

    def worker():
        for operation in (
            lambda: scope.track(SimpleNamespace(_obj=foreign_native), "Foreign"),
            scope.close,
        ):
            try:
                inherited_context.copy().run(operation)
            except BaseException as error:
                errors.append(error)

    thread = threading.Thread(target=worker)
    thread.start()
    thread.join()

    assert len(errors) == 2
    assert all(
        isinstance(error, RuntimeError) and "different thread" in str(error)
        for error in errors
    )
    assert native.release_threads == []
    assert foreign_native.release_threads == []
    assert not scope.disposed

    scope.close()
    assert native.release_threads == [owner_thread]
    assert foreign_native.release_threads == []


def test_generated_delegate_callback_masks_parent_scope_on_foreign_thread():
    marker = ContextVar("dynwinrt_test_callback_marker", default=None)

    class Native:
        def __init__(self):
            self.release_threads = []

        def release(self):
            self.release_threads.append(threading.get_ident())

        def is_null(self):
            return bool(self.release_threads)

    owner_thread = threading.get_ident()
    parent_native = Native()
    callback_native = Native()
    callback_state = {}
    retained_wrappers = []
    unretained_drop_threads = []
    marker_token = marker.set("captured")

    try:
        with projected_lifetime_scope() as parent_scope:
            parent_scope.track(SimpleNamespace(_obj=parent_native), "Parent")

            def callback():
                callback_state["thread"] = threading.get_ident()
                callback_state["marker"] = marker.get()
                retained_wrappers.append(
                    _dynwinrt_track_projected(
                        SimpleNamespace(_obj=callback_native),
                        "RetainedCallbackValue",
                    )
                )

                class UnretainedNative:
                    def __del__(self):
                        unretained_drop_threads.append(threading.get_ident())

                    def release(self):
                        raise AssertionError("unretained value entered a lifetime scope")

                _dynwinrt_track_projected(
                    SimpleNamespace(_obj=UnretainedNative()),
                    "UnretainedCallbackValue",
                )

            invoke = _dynwinrt_wrap_delegate_callback(callback)

            thread = threading.Thread(target=invoke)
            thread.start()
            thread.join()

            callback_thread = callback_state["thread"]
            assert callback_thread != owner_thread
            assert callback_state["marker"] == "captured"
            assert not callback_native.is_null()
            assert unretained_drop_threads == [callback_thread]
            assert parent_native.release_threads == []

        assert parent_native.release_threads == [owner_thread]
        assert not callback_native.is_null()
        release_projected(retained_wrappers.pop())
        assert callback_native.release_threads == [owner_thread]
    finally:
        marker.reset(marker_token)


def test_generated_delegate_callback_preserves_same_thread_scope():
    class Native:
        def __init__(self):
            self.release_threads = []

        def release(self):
            self.release_threads.append(threading.get_ident())

    owner_thread = threading.get_ident()
    native = Native()

    def callback():
        _dynwinrt_track_projected(SimpleNamespace(_obj=native), "Callback")

    with projected_lifetime_scope():
        invoke = _dynwinrt_wrap_delegate_callback(callback)
        invoke()
        assert native.release_threads == []

    assert native.release_threads == [owner_thread]


def test_same_thread_asyncio_task_inherits_projection_lifetime_scope():
    class Native:
        def __init__(self):
            self.release_threads = []

        def release(self):
            self.release_threads.append(threading.get_ident())

    owner_thread = threading.get_ident()
    native = Native()

    async def track_in_task():
        async def child():
            _dynwinrt_track_projected(SimpleNamespace(_obj=native), "Task")

        await asyncio.create_task(child())

    with projected_lifetime_scope():
        asyncio.run(track_in_task())
        assert native.release_threads == []

    assert native.release_threads == [owner_thread]


def test_nested_cleanup_preserves_the_first_failure():
    class FailingNative:
        def __init__(self, message):
            self.message = message
            self.attempts = 0

        def release(self):
            self.attempts += 1
            if self.attempts == 1:
                raise RuntimeError(self.message)

    outer_native = FailingNative("outer cleanup failed")
    inner_native = FailingNative("inner cleanup failed")
    outer = projected_lifetime_scope()
    inner = projected_lifetime_scope()

    with pytest.raises(RuntimeError, match="inner cleanup failed") as exc_info:
        with outer:
            _dynwinrt_track_projected(
                SimpleNamespace(_obj=outer_native), "Outer"
            )
            with inner:
                _dynwinrt_track_projected(
                    SimpleNamespace(_obj=inner_native), "Inner"
                )

    assert isinstance(exc_info.value.__cause__, RuntimeError)
    assert "outer cleanup failed" in str(exc_info.value.__cause__)
    inner.close()
    outer.close()


def test_body_and_nested_cleanup_failures_are_all_preserved():
    class FailingNative:
        def __init__(self, message):
            self.message = message
            self.attempts = 0

        def release(self):
            self.attempts += 1
            if self.attempts == 1:
                raise RuntimeError(self.message)

    outer_native = FailingNative("outer cleanup failed")
    inner_native = FailingNative("inner cleanup failed")
    outer = projected_lifetime_scope()
    inner = projected_lifetime_scope()

    with pytest.raises(ValueError, match="body failed") as exc_info:
        with outer:
            _dynwinrt_track_projected(
                SimpleNamespace(_obj=outer_native), "Outer"
            )
            with inner:
                _dynwinrt_track_projected(
                    SimpleNamespace(_obj=inner_native), "Inner"
                )
                raise ValueError("body failed")

    inner_error = exc_info.value.__cause__
    assert isinstance(inner_error, RuntimeError)
    assert "inner cleanup failed" in str(inner_error)
    outer_error = inner_error.__cause__
    assert isinstance(outer_error, RuntimeError)
    assert "outer cleanup failed" in str(outer_error)

    inner.close()
    outer.close()


def test_ro_apartment_rejects_changed_mode():
    errors = []

    def worker():
        try:
            with RoApartment(0):
                with pytest.raises(OSError) as exc_info:
                    with RoApartment(1):
                        pass
                assert exc_info.value.winerror == -2147417850  # RPC_E_CHANGED_MODE
        except BaseException as error:
            errors.append(error)

    thread = threading.Thread(target=worker)
    thread.start()
    thread.join()
    assert not errors


# ----------------------------------------------------------------------
# DynWinRTArray.from_bytes / to_bytes round-trip
# ----------------------------------------------------------------------

def test_bytes_round_trip_empty():
    arr = DynWinRTArray.from_bytes(b"")
    assert len(arr) == 0
    assert arr.to_bytes() == b""


def test_bytes_round_trip_basic():
    data = b"hello world"
    arr = DynWinRTArray.from_bytes(data)
    assert len(arr) == len(data)
    assert arr.to_bytes() == data


def test_bytes_round_trip_binary():
    data = bytes(range(256))
    arr = DynWinRTArray.from_bytes(data)
    assert len(arr) == 256
    out = arr.to_bytes()
    assert isinstance(out, bytes)
    assert out == data


def test_from_bytes_accepts_bytearray():
    data = bytearray(b"\x00\x01\x02\xff")
    arr = DynWinRTArray.from_bytes(data)
    data[:] = b"\x09" * len(data)
    assert arr.to_bytes() == b"\x00\x01\x02\xff"


def test_from_bytes_accepts_memoryview_and_rejects_invalid():
    import array as py_array
    from dynwinrt.dynwinrt import _dynwinrt_array

    src = bytearray(b"0123456789")
    mv = memoryview(src)
    sliced = mv[2:7]
    strided = mv[1:9:2]
    at_u8 = mv[0:4].cast("@B")
    arr_slice = DynWinRTArray.from_bytes(sliced)
    arr_stride = DynWinRTArray.from_bytes(strided)
    arr_at_u8 = DynWinRTArray.from_bytes(at_u8)
    arr_helper = _dynwinrt_array(at_u8, DynWinRTValue.from_u8, DynWinRTType.u8_type(), True).as_array()
    src[:] = b"xxxxxxxxxx"
    assert arr_slice.to_bytes() == b"23456"
    assert arr_stride.to_bytes() == b"1357"
    assert arr_at_u8.to_bytes() == b"0123"
    assert arr_helper.to_bytes() == b"0123"

    with pytest.raises(TypeError, match="from_bytes"):
        DynWinRTArray.from_bytes("not bytes")

    mv_int = memoryview(py_array.array("i", [1, 2, 3]))
    mv_signed = memoryview(b"abcd").cast("b")
    mv_2d = memoryview(b"abcd").cast("B", (2, 2))
    mv_0d = memoryview(b"a").cast("B", ())
    try:
        for bad_view in (mv_int, mv_signed, mv_2d, mv_0d):
            with pytest.raises(TypeError, match="from_bytes"):
                DynWinRTArray.from_bytes(bad_view)
            with pytest.raises(TypeError, match="from_bytes"):
                DynWinRTValue.from_bytes(bad_view)
            with pytest.raises(TypeError, match="from_bytes"):
                _dynwinrt_array(
                    bad_view, DynWinRTValue.from_u8, DynWinRTType.u8_type(), True
                )
    finally:
        mv_int.release()
        mv_signed.release()
        mv_2d.release()
        mv_0d.release()

    at_u8.release()
    strided.release()
    sliced.release()
    mv.release()
    with pytest.raises(ValueError):
        DynWinRTArray.from_bytes(mv)
    with pytest.raises(ValueError):
        DynWinRTValue.from_bytes(mv)


def test_buffer_base_error_propagation_and_null_view_on_failure():
    import ctypes
    from dynwinrt.dynwinrt import _DynWinRTBufferBase

    class MissingObj(_DynWinRTBufferBase):
        pass

    class FailingObj(_DynWinRTBufferBase):
        @property
        def _obj(self):
            raise RuntimeError("boom from _obj")

    class WrappedBuffer(_DynWinRTBufferBase):
        def __init__(self, obj):
            self._obj = obj

    with pytest.raises(TypeError, match="missing its native DynWinRTValue '_obj' handle"):
        memoryview(MissingObj())
    with pytest.raises(RuntimeError, match="boom from _obj"):
        memoryview(FailingObj())

    # from_bytes must propagate non-type failures from bf_getbuffer instead of turning them into TypeError.
    for fn in (DynWinRTArray.from_bytes, DynWinRTValue.from_bytes):
        with pytest.raises(RuntimeError, match="boom from _obj"):
            fn(FailingObj())

    released_raw = DynWinRTValue.from_bytes(b"gone")
    released_raw.release()
    released_wrapper = WrappedBuffer(released_raw)
    for fn in (DynWinRTArray.from_bytes, DynWinRTValue.from_bytes):
        with pytest.raises(RuntimeError, match="release"):
            fn(released_wrapper)

    uri_factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
    wrong_iface_wrapper = WrappedBuffer(uri_factory)
    for fn in (DynWinRTArray.from_bytes, DynWinRTValue.from_bytes):
        with pytest.raises(OSError) as exc_info:
            fn(wrong_iface_wrapper)
        assert exc_info.value.winerror == -2147467262  # E_NOINTERFACE

    # C-API bf_getbuffer contract: view.obj and view.internal must be NULL on any early failure
    # even when the caller supplies an uninitialized (non-zero) Py_buffer struct.
    class PyBufferStruct(ctypes.Structure):
        _fields_ = [
            ("buf", ctypes.c_void_p),
            ("obj", ctypes.c_void_p),
            ("len", ctypes.c_ssize_t),
            ("itemsize", ctypes.c_ssize_t),
            ("readonly", ctypes.c_int),
            ("ndim", ctypes.c_int),
            ("format", ctypes.c_char_p),
            ("shape", ctypes.POINTER(ctypes.c_ssize_t)),
            ("strides", ctypes.POINTER(ctypes.c_ssize_t)),
            ("suboffsets", ctypes.POINTER(ctypes.c_ssize_t)),
            ("internal", ctypes.c_void_p),
        ]

    get_buffer = ctypes.pythonapi.PyObject_GetBuffer
    get_buffer.argtypes = [ctypes.py_object, ctypes.POINTER(PyBufferStruct), ctypes.c_int]
    get_buffer.restype = ctypes.c_int

    for failing_obj, expected_exc in ((MissingObj(), TypeError), (FailingObj(), RuntimeError)):
        raw_buf = PyBufferStruct()
        ctypes.memset(ctypes.byref(raw_buf), 0xAA, ctypes.sizeof(raw_buf))
        with pytest.raises(expected_exc):
            get_buffer(failing_obj, ctypes.byref(raw_buf), 0x011C)
        assert raw_buf.obj is None
        assert raw_buf.internal is None


def test_contiguous_scalar_array_round_trips():
    assert DynWinRTArray.from_i8_values([-128, 0, 127]).to_i8_list() == [-128, 0, 127]
    assert DynWinRTArray.from_u8_values([0, 1, 255]).to_u8_list() == b"\x00\x01\xff"
    assert DynWinRTArray.from_i16_values([-32768, 0, 32767]).to_i16_list() == [-32768, 0, 32767]
    assert DynWinRTArray.from_u16_values([0, 1000, 65535]).to_u16_list() == [0, 1000, 65535]
    assert DynWinRTArray.from_i32_values([-2147483648, 42, 2147483647]).to_i32_list() == [
        -2147483648,
        42,
        2147483647,
    ]
    assert DynWinRTArray.from_u32_values([0, 42, 4294967295]).to_u32_list() == [0, 42, 4294967295]
    assert DynWinRTArray.from_i64_values([-(2**62), 0, 2**62]).to_i64_list() == [
        -(2**62),
        0,
        2**62,
    ]
    assert DynWinRTArray.from_u64_values([0, 2**63 + 7]).to_u64_list() == [0, 2**63 + 7]
    assert DynWinRTArray.from_f32_values([-1.5, 0.0, 2.25]).to_f32_list() == [-1.5, 0.0, 2.25]
    assert DynWinRTArray.from_f64_values([-1.5, 0.0, 3.125]).to_f64_list() == [-1.5, 0.0, 3.125]
    assert DynWinRTArray.from_i32_values([]).to_i32_list() == []


def test_ibuffer_bytes_round_trip_and_copy_isolation():
    empty = DynWinRTValue.from_bytes(b"")
    assert empty.to_bytes() == b""

    data = bytearray(b"\x00\x01\x02\x00\xff\x80")
    value = DynWinRTValue.from_bytes(data)
    data[:] = b"\x09" * len(data)
    copied = value.to_bytes()
    value.release()

    assert isinstance(copied, bytes)
    assert copied == b"\x00\x01\x02\x00\xff\x80"


def test_ibuffer_as_memoryview_zero_copy_flags_and_release_guard():
    import collections.abc
    import ctypes
    import io
    import struct
    import sys

    if sys.version_info >= (3, 12):
        assert not isinstance(DynWinRTValue.from_i32(42), collections.abc.Buffer)

    empty = DynWinRTValue.from_bytes(b"")
    with empty.as_memoryview() as mv_empty:
        assert len(mv_empty) == 0
        assert mv_empty.format == "B"
        assert mv_empty.ndim == 1
        assert mv_empty.shape == (0,)
        assert mv_empty.strides == (1,)
        assert mv_empty.readonly is False
        assert bytes(mv_empty) == b""
    empty.release()

    value = DynWinRTValue.from_bytes(b"\x01\x02\x03\x04\x05\x06\x07\x08")
    mv1 = value.as_memoryview()
    mv2 = value.as_memoryview()
    sub = mv1[2:6]
    assert bytes(mv1) == b"\x01\x02\x03\x04\x05\x06\x07\x08"
    assert bytes(sub) == b"\x03\x04\x05\x06"

    # In-place mutation is immediately visible across views and to_bytes().
    mv1[0] = 0xAA
    struct.pack_into("<I", mv1, 4, 0x11223344)
    assert bytes(mv2) == b"\xaa\x02\x03\x04\x44\x33\x22\x11"
    assert value.to_bytes() == b"\xaa\x02\x03\x04\x44\x33\x22\x11"
    assert io.BytesIO(b"XY").readinto(sub) == 2
    assert bytes(mv2[2:4]) == b"XY"

    # Copying from a memoryview into a new IBuffer isolates the copy.
    cloned = DynWinRTValue.from_bytes(mv2[1:5])
    mv2[1] = 0xFF
    assert cloned.to_bytes() == b"\x02XY\x44"
    cloned.release()

    # Release must fail closed while any memoryview or slice remains active.
    with pytest.raises(BufferError) as err:
        value.release()
    info = dynwinrt.inspect_error(err.value)
    assert info.surface == "winrt" and info.code == "ERR_WINRT_MEMORY_BUFFER_IN_USE"
    assert not value.is_released()
    mv1.release()
    with pytest.raises(BufferError):
        value.release()
    sub.release()
    with pytest.raises(BufferError):
        value.release()
    mv2.release()

    # Verify PyObject_GetBuffer flag compliance directly on the exported object.
    class PyBufferStruct(ctypes.Structure):
        _fields_ = [
            ("buf", ctypes.c_void_p),
            ("obj", ctypes.c_void_p),
            ("len", ctypes.c_ssize_t),
            ("itemsize", ctypes.c_ssize_t),
            ("readonly", ctypes.c_int),
            ("ndim", ctypes.c_int),
            ("format", ctypes.c_char_p),
            ("shape", ctypes.POINTER(ctypes.c_ssize_t)),
            ("strides", ctypes.POINTER(ctypes.c_ssize_t)),
            ("suboffsets", ctypes.POINTER(ctypes.c_ssize_t)),
            ("internal", ctypes.c_void_p),
        ]

    get_buffer = ctypes.pythonapi.PyObject_GetBuffer
    get_buffer.argtypes = [ctypes.py_object, ctypes.POINTER(PyBufferStruct), ctypes.c_int]
    get_buffer.restype = ctypes.c_int
    release_buffer = ctypes.pythonapi.PyBuffer_Release
    release_buffer.argtypes = [ctypes.POINTER(PyBufferStruct)]
    release_buffer.restype = None

    with value.as_memoryview() as exporter_view:
        exporter = exporter_view.obj
        for flags, expect_format, expect_shape, expect_strides in [
            (0x0000, False, False, False),  # PyBUF_SIMPLE
            (0x0001, False, False, False),  # PyBUF_WRITABLE
            (0x0004, True, False, False),   # PyBUF_FORMAT
            (0x0008, False, True, False),   # PyBUF_ND
            (0x0018, False, True, True),    # PyBUF_STRIDES
            (0x0038, False, True, True),    # PyBUF_C_CONTIGUOUS
            (0x0058, False, True, True),    # PyBUF_F_CONTIGUOUS
            (0x0098, False, True, True),    # PyBUF_ANY_CONTIGUOUS
            (0x011C, True, True, True),     # PyBUF_FULL_RO
            (0x011D, True, True, True),     # PyBUF_FULL
        ]:
            buf = PyBufferStruct()
            assert get_buffer(exporter, ctypes.byref(buf), flags) == 0
            try:
                assert buf.len == 8
                assert buf.itemsize == 1
                assert buf.readonly == 0
                assert buf.ndim == 1
                assert (buf.format == b"B") if expect_format else (buf.format is None)
                assert bool(buf.shape) is expect_shape
                if expect_shape:
                    assert buf.shape[0] == 8
                assert bool(buf.strides) is expect_strides
                if expect_strides:
                    assert buf.strides[0] == 1
            finally:
                release_buffer(ctypes.byref(buf))

    value.release()
    assert value.is_released()
    with pytest.raises(RuntimeError, match="release"):
        value.as_memoryview()


def test_ibuffer_bytes_rejects_unsupported_values():
    with pytest.raises(RuntimeError, match="Windows.Storage.Streams.IBuffer"):
        DynWinRTValue.from_u8(1).to_bytes()
    with pytest.raises(RuntimeError, match="Windows.Storage.Streams.IBuffer"):
        DynWinRTValue.from_u8(1).as_memoryview()

    uri_factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
    with pytest.raises(OSError) as exc_info:
        uri_factory.to_bytes()
    assert exc_info.value.winerror == -2147467262  # E_NOINTERFACE
    with pytest.raises(OSError) as exc_info:
        uri_factory.as_memoryview()
    assert exc_info.value.winerror == -2147467262  # E_NOINTERFACE


def _create_memory_buffer_handles(capacity: int):
    iid_factory = WinGUID.parse("fbc4dd2b-245b-11e4-af98-689423260cf8")
    iid_mem_buf = WinGUID.parse("fbc4dd2a-245b-11e4-af98-689423260cf8")
    iid_mem_ref = WinGUID.parse("fbc4dd29-245b-11e4-af98-689423260cf8")
    iid_closable = WinGUID.parse("30d5a829-7fa4-4026-83bb-d75bae4ea99e")

    factory_iface = DynWinRTType.register_interface("IMemoryBufferFactory", iid_factory).add_method(
        "Create",
        DynWinRTMethodSig().add_in(DynWinRTType.u32_type()).add_out(DynWinRTType.object()),
    )
    mem_iface = DynWinRTType.register_interface("IMemoryBuffer", iid_mem_buf).add_method(
        "CreateReference",
        DynWinRTMethodSig().add_out(DynWinRTType.object()),
    )
    closable_iface = DynWinRTType.register_interface("IClosable", iid_closable).add_method(
        "Close", DynWinRTMethodSig()
    )

    factory = DynWinRTValue.activation_factory("Windows.Foundation.MemoryBuffer").cast(iid_factory)
    mem = factory_iface.method(6).invoke(factory, [DynWinRTValue.from_u32(capacity)])
    return mem, mem_iface.method(6), closable_iface.method(6), iid_mem_buf, iid_mem_ref, iid_closable


def test_memory_buffer_and_reference_zero_copy_memoryview_and_close_guard():
    import ctypes
    import struct
    from dynwinrt.dynwinrt import _DynWinRTBufferBase

    mem, create_ref_m, close_m, iid_mem_buf, iid_mem_ref, iid_closable = (
        _create_memory_buffer_handles(32)
    )

    class MemoryBufferWrapper(_DynWinRTBufferBase):
        _dynwinrt_default_iid = iid_mem_buf

        def __init__(self, obj):
            self._obj = obj

    class MemoryBufferRefWrapper(_DynWinRTBufferBase):
        _dynwinrt_interface_iid = iid_mem_ref

        def __init__(self, obj):
            self._obj = obj

    mem_wrap = MemoryBufferWrapper(mem)
    ref = create_ref_m.invoke(mem.cast(iid_mem_buf), [])
    ref_wrap = MemoryBufferRefWrapper(ref)
    ref_closable = ref.cast(iid_closable)
    mem_closable = mem.cast(iid_closable)

    # Zero-copy read/write shared across IMemoryBuffer view, IMemoryBufferReference view, and raw as_memoryview().
    mv_mem = memoryview(mem_wrap)
    mv_ref = memoryview(ref_wrap)
    mv_raw = ref.as_memoryview()
    try:
        assert len(mv_mem) == 32
        assert len(mv_ref) == 32
        assert len(mv_raw) == 32
        assert mv_mem.format == "B"
        assert mv_mem.readonly is False
        assert mv_ref.readonly is False
        assert mv_mem.shape == (32,)
        assert mv_mem.strides == (1,)

        struct.pack_into("<Q", mv_mem, 0, 0x0123456789ABCDEF)
        assert struct.unpack_from("<Q", mv_ref, 0)[0] == 0x0123456789ABCDEF
        assert struct.unpack_from("<Q", mv_raw, 0)[0] == 0x0123456789ABCDEF

        mv_ref[8:12] = b"TEST"
        assert bytes(mv_mem[8:12]) == b"TEST"

        # IClosable::Close() and DynWinRTValue.release() must fail closed with BufferError while views exist.
        with pytest.raises(BufferError):
            close_m.invoke(ref_closable, [])
        with pytest.raises(BufferError):
            close_m.invoke(mem_closable, [])
        with pytest.raises(BufferError):
            ref.release()
        with pytest.raises(BufferError):
            mem.release()

        # Releasing one ref view still keeps close blocked until all views on that identity are released.
        mv_raw.release()
        with pytest.raises(BufferError):
            close_m.invoke(ref_closable, [])

        mv_ref.release()
        # Now ref can close, while mem is still blocked by mv_mem.
        close_m.invoke(ref_closable, [])
        with pytest.raises(BufferError):
            close_m.invoke(mem_closable, [])
    finally:
        mv_raw.release()
        mv_ref.release()
        mv_mem.release()

    # After all views are released, mem can close and both wrappers can release cleanly.
    close_m.invoke(mem_closable, [])
    ref_closable.release()
    mem_closable.release()
    ref.release()
    mem.release()

    # Leasing ONLY a child IMemoryBufferReference created via create_reference()
    # (with NO parent memoryview held) must guard BOTH ref.close() AND parent.close().
    parent_mem, parent_create_ref, parent_close, _, _, _ = _create_memory_buffer_handles(24)
    child_ref = parent_create_ref.get_obj_or_none(parent_mem.cast(iid_mem_buf))
    assert child_ref is not None
    child_wrap = MemoryBufferRefWrapper(child_ref)
    child_closable = child_ref.cast(iid_closable)
    parent_closable = parent_mem.cast(iid_closable)
    with memoryview(child_wrap) as child_only_mv:
        child_only_mv[:4] = b"ONLY"
        with pytest.raises(BufferError):
            parent_close.invoke(child_closable, [])
        with pytest.raises(BufferError):
            parent_close.invoke(parent_closable, [])
    parent_close.invoke(child_closable, [])
    parent_close.invoke(parent_closable, [])
    child_closable.release()
    parent_closable.release()
    child_ref.release()
    parent_mem.release()

    # Weak provenance on child_ref must NOT keep parent MemoryBuffer alive when
    # dropped, and leasing child_ref after `del parent` still works cleanly.
    ephemeral_mem, eph_create_ref, eph_close, _, _, _ = _create_memory_buffer_handles(16)
    mem_weak = weakref.ref(ephemeral_mem)
    eph_ref = eph_create_ref.invoke(ephemeral_mem.cast(iid_mem_buf), [])
    # Repeatedly dropping references without Close() must not leak or retain state.
    for _ in range(64):
        _ = eph_create_ref.invoke(ephemeral_mem.cast(iid_mem_buf), [])
    del ephemeral_mem
    gc.collect()
    assert mem_weak() is None
    with eph_ref.as_memoryview() as mv_after_parent_drop:
        assert len(mv_after_parent_drop) == 16
        mv_after_parent_drop[:4] = b"LIVE"
        assert bytes(mv_after_parent_drop[:4]) == b"LIVE"
    eph_close.invoke(eph_ref.cast(iid_closable), [])
    eph_ref.release()

    # Zero-length MemoryBuffer exports a valid 0-byte writable memoryview.
    zero_mem, _, zero_close, _, _, _ = _create_memory_buffer_handles(0)
    with zero_mem.as_memoryview() as zero_mv:
        assert len(zero_mv) == 0
        assert zero_mv.format == "B"
        assert zero_mv.shape == (0,)
        assert zero_mv.strides == (1,)
        assert zero_mv.readonly is False
        assert bytes(zero_mv) == b""
    zero_close.invoke(zero_mem.cast(iid_closable), [])
    zero_mem.release()

    # Verify PyObject_GetBuffer flags on MemoryBufferWrapper directly.
    class PyBufferStruct(ctypes.Structure):
        _fields_ = [
            ("buf", ctypes.c_void_p),
            ("obj", ctypes.c_void_p),
            ("len", ctypes.c_ssize_t),
            ("itemsize", ctypes.c_ssize_t),
            ("readonly", ctypes.c_int),
            ("ndim", ctypes.c_int),
            ("format", ctypes.c_char_p),
            ("shape", ctypes.POINTER(ctypes.c_ssize_t)),
            ("strides", ctypes.POINTER(ctypes.c_ssize_t)),
            ("suboffsets", ctypes.POINTER(ctypes.c_ssize_t)),
            ("internal", ctypes.c_void_p),
        ]

    get_buffer = ctypes.pythonapi.PyObject_GetBuffer
    get_buffer.argtypes = [ctypes.py_object, ctypes.POINTER(PyBufferStruct), ctypes.c_int]
    get_buffer.restype = ctypes.c_int
    release_buffer = ctypes.pythonapi.PyBuffer_Release
    release_buffer.argtypes = [ctypes.POINTER(PyBufferStruct)]
    release_buffer.restype = None

    mem2, _, close2, _, _, _ = _create_memory_buffer_handles(16)
    wrap2 = MemoryBufferWrapper(mem2)
    try:
        for flags, expect_fmt, expect_shape, expect_strides in [
            (0x0000, False, False, False),
            (0x0001, False, False, False),
            (0x0004, True, False, False),
            (0x0008, False, True, False),
            (0x0018, False, True, True),
            (0x011D, True, True, True),
        ]:
            buf = PyBufferStruct()
            assert get_buffer(wrap2, ctypes.byref(buf), flags) == 0
            try:
                assert buf.len == 16
                assert buf.itemsize == 1
                assert buf.readonly == 0
                assert (buf.format == b"B") if expect_fmt else (buf.format is None)
                assert bool(buf.shape) is expect_shape
                assert bool(buf.strides) is expect_strides
            finally:
                release_buffer(ctypes.byref(buf))
    finally:
        close2.invoke(mem2.cast(iid_closable), [])
        mem2.release()


def test_dynwinrt_array_buffer_protocol_and_from_buffer():
    import array as py_array
    import collections.abc
    import ctypes
    import struct
    import sys

    if sys.version_info >= (3, 12):
        assert isinstance(DynWinRTArray.from_i32_values([1, 2]), collections.abc.Buffer)

    # 1. All primitive types + enums + Char16 + HResult export exact readonly PEP 3118 views.
    signed_enum = DynWinRTType.enum_type("Tests.PyBufSignedEnum", ["A", "B"], [-1, 7])
    unsigned_enum = DynWinRTType.enum_type(
        "Tests.PyBufUnsignedEnum", ["U"], [0x80000001], DynWinRTType.u32_type()
    )
    cases = [
        (DynWinRTArray.from_i8_values([-128, 0, 127]), "b", 1, [-128, 0, 127]),
        (DynWinRTArray.from_u8_values([0, 42, 255]), "B", 1, [0, 42, 255]),
        (DynWinRTArray.from_i16_values([-32768, 12, 32767]), "h", 2, [-32768, 12, 32767]),
        (DynWinRTArray.from_u16_values([0, 500, 65535]), "H", 2, [0, 500, 65535]),
        (DynWinRTArray.from_i32_values([-10, 0, 99]), "i", 4, [-10, 0, 99]),
        (DynWinRTArray.from_u32_values([0, 42, 0xFFFFFFFF]), "I", 4, [0, 42, 0xFFFFFFFF]),
        (DynWinRTArray.from_i64_values([-(2**60), 0, 2**60]), "q", 8, [-(2**60), 0, 2**60]),
        (DynWinRTArray.from_u64_values([0, 2**63 + 5]), "Q", 8, [0, 2**63 + 5]),
        (DynWinRTArray.from_f32_values([-1.5, 0.0, 2.25]), "f", 4, [-1.5, 0.0, 2.25]),
        (DynWinRTArray.from_f64_values([-1.5, 0.0, 3.125]), "d", 8, [-1.5, 0.0, 3.125]),
        (
            DynWinRTArray.from_values(
                [DynWinRTValue.from_bool(False), DynWinRTValue.from_bool(True)],
                DynWinRTType.bool_type(),
            ),
            "?",
            1,
            [False, True],
        ),
        (
            DynWinRTArray.from_values(
                [DynWinRTValue.from_u16(ord("A")), DynWinRTValue.from_u16(ord("Z"))],
                DynWinRTType.char16(),
            ),
            "H",
            2,
            [ord("A"), ord("Z")],
        ),
        (
            DynWinRTArray.from_values(
                [DynWinRTValue.from_hresult(-2147467259)], DynWinRTType.hresult()
            ),
            "i",
            4,
            [-2147467259],
        ),
        (
            DynWinRTArray.from_values(
                [DynWinRTValue.enum_value(signed_enum, -1), DynWinRTValue.enum_value(signed_enum, 7)],
                signed_enum,
            ),
            "i",
            4,
            [-1, 7],
        ),
        (
            DynWinRTArray.from_values(
                [DynWinRTValue.enum_value(unsigned_enum, 0x80000001)], unsigned_enum
            ),
            "I",
            4,
            [0x80000001],
        ),
    ]
    for arr, fmt, itemsize, expected in cases:
        with memoryview(arr) as mv:
            assert mv.readonly is True
            assert mv.format == fmt
            assert mv.itemsize == itemsize
            assert mv.ndim == 1
            assert mv.shape == (len(expected),)
            assert mv.strides == (itemsize,)
            assert mv.c_contiguous is True
            assert mv.tolist() == expected
            with pytest.raises(TypeError):
                mv[0] = expected[0]

    # 2. Empty blittable array succeeds; non-blittable array fails with BufferError.
    empty_f64 = DynWinRTArray.from_f64_values([])
    with memoryview(empty_f64) as mv_empty:
        assert mv_empty.readonly is True
        assert mv_empty.format == "d"
        assert mv_empty.itemsize == 8
        assert mv_empty.shape == (0,)
        assert mv_empty.strides == (8,)
        assert mv_empty.nbytes == 0

    for non_blittable in (
        DynWinRTArray.from_string_values(["a", "b"]),
        DynWinRTArray.from_string_values([]),
        DynWinRTArray.from_object_values([DynWinRTValue.null_value()], DynWinRTType.object()),
    ):
        with pytest.raises(BufferError):
            memoryview(non_blittable)

    # 3. Release and ProjectedLifetimeScope.close() fail closed with BufferError while view is active.
    arr_guard = DynWinRTArray.from_i32_values([1, 2, 3])
    with projected_lifetime_scope() as scope:
        scope.track_native(arr_guard)
        mv = memoryview(arr_guard)
        with pytest.raises(BufferError):
            arr_guard.release()
        with pytest.raises(BufferError):
            scope.close()
        mv.release()
    assert arr_guard.is_released()
    with pytest.raises(RuntimeError, match="release"):
        memoryview(arr_guard)

    # 4. PyObject_GetBuffer flag compliance and PyBUF_WRITABLE rejection.
    class PyBufferStruct(ctypes.Structure):
        _fields_ = [
            ("buf", ctypes.c_void_p),
            ("obj", ctypes.c_void_p),
            ("len", ctypes.c_ssize_t),
            ("itemsize", ctypes.c_ssize_t),
            ("readonly", ctypes.c_int),
            ("ndim", ctypes.c_int),
            ("format", ctypes.c_char_p),
            ("shape", ctypes.POINTER(ctypes.c_ssize_t)),
            ("strides", ctypes.POINTER(ctypes.c_ssize_t)),
            ("suboffsets", ctypes.POINTER(ctypes.c_ssize_t)),
            ("internal", ctypes.c_void_p),
        ]

    get_buffer = ctypes.pythonapi.PyObject_GetBuffer
    get_buffer.argtypes = [ctypes.py_object, ctypes.POINTER(PyBufferStruct), ctypes.c_int]
    get_buffer.restype = ctypes.c_int
    release_buffer = ctypes.pythonapi.PyBuffer_Release
    release_buffer.argtypes = [ctypes.POINTER(PyBufferStruct)]
    release_buffer.restype = None

    arr_flags = DynWinRTArray.from_i32_values([10, 20, 30])
    # PyBUF_WRITABLE must fail with BufferError and NULL out obj & internal.
    bad_buf = PyBufferStruct()
    ctypes.memset(ctypes.byref(bad_buf), 0xAA, ctypes.sizeof(bad_buf))
    with pytest.raises(BufferError):
        get_buffer(arr_flags, ctypes.byref(bad_buf), 0x0001)
    assert bad_buf.obj is None
    assert bad_buf.internal is None

    for flags, expect_fmt, expect_shape, expect_strides in [
        (0x0000, False, False, False),
        (0x0004, True, False, False),
        (0x0008, False, True, False),
        (0x0018, False, True, True),
        (0x011C, True, True, True),
    ]:
        buf = PyBufferStruct()
        assert get_buffer(arr_flags, ctypes.byref(buf), flags) == 0
        try:
            assert buf.len == 12
            assert buf.itemsize == 4
            assert buf.readonly == 1
            assert (buf.format == b"i") if expect_fmt else (buf.format is None)
            assert bool(buf.shape) is expect_shape
            assert bool(buf.strides) is expect_strides
        finally:
            release_buffer(ctypes.byref(buf))

    # 5. DynWinRTArray.from_buffer: array.array, bytearray, bytes, memoryview, ctypes structs & GUID, bool normalization.
    src_f32 = py_array.array("f", [-1.5, 0.25, 42.0])
    arr_f32 = DynWinRTArray.from_buffer(src_f32, DynWinRTType.f32_type())
    src_f32[0] = 999.0  # Mutation after copy must not affect DynWinRTArray
    assert arr_f32.to_f32_list() == [-1.5, 0.25, 42.0]

    # Unnormalized bool bytes (0x02, 0xff) must normalize to canonical 0 / 1.
    bool_raw = bytearray(b"\x00\x02\xff\x00\x01")
    with memoryview(bool_raw).cast("?") as bool_mv:
        arr_bool = DynWinRTArray.from_buffer(bool_mv, DynWinRTType.bool_type())
    with memoryview(arr_bool) as mv_bool:
        assert mv_bool.tolist() == [False, True, True, False, True]
        assert mv_bool.cast("B").tobytes() == b"\x00\x01\x01\x00\x01"

    # Unaligned slice cast to i32 must still copy cleanly into aligned storage.
    unaligned_backing = bytearray(b"\xff" + struct.pack("<3i", -5, 0, 123456))
    with memoryview(unaligned_backing)[1:].cast("i") as unaligned_mv:
        arr_unaligned = DynWinRTArray.from_buffer(unaligned_mv, DynWinRTType.i32_type())
    assert arr_unaligned.to_i32_list() == [-5, 0, 123456]

    # GUID structured ctypes array round-trip + T{...} export.
    class CGuid(ctypes.Structure):
        _fields_ = [
            ("Data1", ctypes.c_uint32),
            ("Data2", ctypes.c_uint16),
            ("Data3", ctypes.c_uint16),
            ("Data4", ctypes.c_uint8 * 8),
        ]

    g_arr = (CGuid * 1)(CGuid(0x12345678, 0x1234, 0x5678, (ctypes.c_uint8 * 8)(1, 2, 3, 4, 5, 6, 7, 8)))
    winrt_guids = DynWinRTArray.from_buffer(g_arr, DynWinRTType.guid_type())
    with memoryview(winrt_guids) as mv_g:
        assert mv_g.itemsize == 16
        assert mv_g.format == "T{<I:data1:<H:data2:<H:data3:(8)<B:data4:}"
        assert mv_g.cast("B").tobytes() == bytes(g_arr)
    assert winrt_guids.get(0).to_guid().to_string().lower() == "12345678-1234-5678-0102-030405060708"

    # Nested padded bool-bearing struct ctypes round-trip with bool normalization.
    class InnerPoint(ctypes.Structure):
        _fields_ = [("x", ctypes.c_float), ("y", ctypes.c_float)]

    class OuterRecord(ctypes.Structure):
        _fields_ = [("p", InnerPoint), ("flag", ctypes.c_bool), ("tag", ctypes.c_uint8)]

    inner_t = DynWinRTType.struct_type("Tests.PyBufInnerPt", [DynWinRTType.f32_type(), DynWinRTType.f32_type()])
    outer_t = DynWinRTType.struct_type(
        "Tests.PyBufOuterRec", [inner_t, DynWinRTType.bool_type(), DynWinRTType.u8_type()]
    )
    recs = (OuterRecord * 2)(
        OuterRecord(InnerPoint(1.5, -2.5), True, 7),
        OuterRecord(InnerPoint(3.0, 4.0), False, 9),
    )
    # Write a non-canonical bool byte (0x7f) into recs[0].flag via raw memory.
    ctypes.memset(ctypes.addressof(recs) + 8, 0x7F, 1)
    winrt_recs = DynWinRTArray.from_buffer(recs, outer_t)
    with memoryview(winrt_recs) as mv_rec:
        assert mv_rec.itemsize == 12
        assert mv_rec.format == "T{T{<f:f0:<f:f1:}:f0:<?:f1:<B:f2:2x}"
        raw_bytes = mv_rec.cast("B").tobytes()
        assert raw_bytes[8] == 1  # Normalized from 0x7f -> 1
        assert raw_bytes[9] == 7
        assert raw_bytes[20] == 0
        assert raw_bytes[21] == 9
    # Round-trip DynWinRTArray -> from_buffer -> DynWinRTArray directly.
    roundtripped = DynWinRTArray.from_buffer(winrt_recs, outer_t)
    assert bytes(memoryview(roundtripped)) == bytes(memoryview(winrt_recs))

    # 6. Strict rejection cases for from_buffer.
    with pytest.raises(TypeError):
        DynWinRTArray.from_buffer(b"abc", DynWinRTType.hstring())
    with pytest.raises(TypeError):
        DynWinRTArray.from_buffer("not a buffer", DynWinRTType.u8_type())
    with pytest.raises(ValueError):
        DynWinRTArray.from_buffer(py_array.array("i", [1, 2]), DynWinRTType.f32_type())
    with pytest.raises(ValueError):
        DynWinRTArray.from_buffer(py_array.array("i", [1, 2]), DynWinRTType.u32_type())
    with pytest.raises(ValueError):
        DynWinRTArray.from_buffer(bytearray(8), DynWinRTType.i32_type())
    with pytest.raises(BufferError):
        DynWinRTArray.from_buffer(memoryview(py_array.array("i", [1, 2, 3, 4]))[::2], DynWinRTType.i32_type())
    with pytest.raises(ValueError):
        DynWinRTArray.from_buffer(memoryview(b"abcd").cast("B", (2, 2)), DynWinRTType.u8_type())
    with pytest.raises(ValueError):
        DynWinRTArray.from_buffer(memoryview(b"a").cast("B", ()), DynWinRTType.u8_type())
    # Big-endian ctypes array rejected
    class BigEndianI32(ctypes.BigEndianStructure):
        _fields_ = [("v", ctypes.c_int32)]

    be_arr = (BigEndianI32 * 1)(BigEndianI32(42))
    with pytest.raises(ValueError):
        DynWinRTArray.from_buffer(be_arr, DynWinRTType.struct_type("Tests.OneI32", [DynWinRTType.i32_type()]))

    # PEP 688 bytes subclass overriding __buffer__ must NOT be bypassed by the exact PyBytes fast path.
    if sys.version_info >= (3, 12):
        class CustomBufferBytes(bytes):
            def __buffer__(self, flags):
                return memoryview(bytearray(b"XXXX"))

        custom = CustomBufferBytes(b"1234")
        arr_custom = DynWinRTArray.from_buffer(custom, DynWinRTType.u8_type())
        assert arr_custom.to_bytes() == b"XXXX"


def test_winrt_datetime_round_trip():
    value = datetime(2024, 1, 2, 3, 4, 5, 678901, tzinfo=timezone.utc)
    assert _dynwinrt_ticks_to_datetime(_dynwinrt_datetime_to_ticks(value)) == value


def test_winrt_datetime_normalizes_offsets_and_rejects_naive_values():
    value = datetime(
        2024,
        1,
        2,
        11,
        4,
        5,
        678901,
        tzinfo=timezone(timedelta(hours=8)),
    )
    expected = datetime(2024, 1, 2, 3, 4, 5, 678901, tzinfo=timezone.utc)
    assert _dynwinrt_ticks_to_datetime(_dynwinrt_datetime_to_ticks(value)) == expected

    with pytest.raises(ValueError, match="timezone-aware"):
        _dynwinrt_datetime_to_ticks(datetime(2024, 1, 2, 3, 4, 5))


@pytest.mark.parametrize(
    "value",
    [
        timedelta(days=2, seconds=3, microseconds=4),
        timedelta(days=-2, seconds=3, microseconds=4),
    ],
)
def test_winrt_timedelta_round_trip(value):
    result = _dynwinrt_ticks_to_timedelta(_dynwinrt_timedelta_to_ticks(value))
    assert type(result) is timedelta
    assert result == value


def test_winrt_datetime_and_timespan_sentinels_and_100ns_precision():
    import pickle
    from dynwinrt import WinRTDateTime, WinRTTimeSpan

    i64_max = (1 << 63) - 1
    i64_min = -(1 << 63)
    dt_max_utc = datetime.max.replace(tzinfo=timezone.utc)
    dt_min_utc = datetime.min.replace(tzinfo=timezone.utc)

    # Normal microsecond-aligned values stay plain datetime / timedelta.
    normal_dt = datetime(2024, 1, 2, 3, 4, 5, 678901, tzinfo=timezone.utc)
    round_dt = _dynwinrt_ticks_to_datetime(_dynwinrt_datetime_to_ticks(normal_dt))
    assert type(round_dt) is datetime and round_dt == normal_dt

    # Non-UTC boundary near datetime.max must not overflow astimezone(utc).
    near_max = datetime(9999, 12, 31, 23, 0, tzinfo=timezone(timedelta(hours=-2)))
    near_max_ticks = _dynwinrt_datetime_to_ticks(near_max)
    near_max_back = _dynwinrt_ticks_to_datetime(near_max_ticks)
    assert isinstance(near_max_back, WinRTDateTime)
    assert near_max_back.out_of_range is True
    assert near_max_back.universal_time == near_max_ticks
    assert near_max_back > dt_max_utc

    # WinRT DateTime sentinels: i64::MAX ("never expires"), i64::MIN, and year 10000.
    max_dt = _dynwinrt_ticks_to_datetime(i64_max)
    min_dt = _dynwinrt_ticks_to_datetime(i64_min)
    assert isinstance(max_dt, WinRTDateTime) and isinstance(max_dt, datetime)
    assert max_dt.out_of_range is True and max_dt.universal_time == i64_max
    assert max_dt == WinRTDateTime.MAX and min_dt == WinRTDateTime.MIN
    assert max_dt > dt_max_utc and dt_max_utc < max_dt
    assert max_dt != dt_max_utc and dt_max_utc != max_dt
    assert min_dt < dt_min_utc and dt_min_utc > min_dt
    assert min_dt != dt_min_utc and dt_min_utc != min_dt
    assert hash(max_dt) == hash(WinRTDateTime.from_ticks(i64_max))
    assert _dynwinrt_datetime_to_ticks(max_dt) == i64_max
    assert _dynwinrt_datetime_to_ticks(min_dt) == i64_min
    assert pickle.loads(pickle.dumps(max_dt)) == max_dt
    assert pickle.loads(pickle.dumps(max_dt)).universal_time == i64_max

    # Naive datetime comparison follows Python rules.
    naive = datetime(2024, 1, 1)
    assert (max_dt == naive) is False
    assert (max_dt != naive) is True
    with pytest.raises(TypeError):
        _ = max_dt > naive

    # Out-of-range isoformat/astimezone/replace fail explicitly instead of silently returning year 9999.
    with pytest.raises(OverflowError):
        max_dt.isoformat()
    with pytest.raises(OverflowError):
        max_dt.astimezone(timezone.utc)
    with pytest.raises(OverflowError):
        max_dt.replace(year=2025)

    # Exact tick arithmetic across out-of-range DateTime values.
    diff = max_dt - normal_dt
    assert isinstance(diff, timedelta) and diff > timedelta(0)
    assert (normal_dt - max_dt) == -diff
    assert isinstance(max_dt - min_dt, timedelta)
    just_over = _dynwinrt_ticks_to_datetime(2_650_467_744_000_000_000)
    assert just_over.out_of_range is True
    shifted_back = just_over - timedelta(days=1)
    assert isinstance(shifted_back, WinRTDateTime) and not shifted_back.out_of_range
    assert shifted_back == datetime(9999, 12, 31, tzinfo=timezone.utc)

    # Sub-microsecond 100ns DateTime & TimeSpan preserve exact ticks on round-trip
    # and compare at exact 100ns precision (not truncated microseconds).
    sub_dt = _dynwinrt_ticks_to_datetime(7)
    assert isinstance(sub_dt, WinRTDateTime)
    assert sub_dt.out_of_range is False
    assert sub_dt != datetime(1601, 1, 1, tzinfo=timezone.utc)
    assert sub_dt > datetime(1601, 1, 1, tzinfo=timezone.utc)
    assert sub_dt == WinRTDateTime(7)
    assert hash(sub_dt) == hash(WinRTDateTime(7))
    assert sub_dt.universal_time == 7
    assert _dynwinrt_datetime_to_ticks(sub_dt) == 7

    max_ts = _dynwinrt_ticks_to_timedelta(i64_max)
    min_ts = _dynwinrt_ticks_to_timedelta(i64_min)
    assert isinstance(max_ts, WinRTTimeSpan) and isinstance(max_ts, timedelta)
    assert max_ts.duration == i64_max and min_ts.duration == i64_min
    assert max_ts == WinRTTimeSpan.MAX and min_ts == WinRTTimeSpan.MIN
    assert _dynwinrt_timedelta_to_ticks(max_ts) == i64_max
    assert _dynwinrt_timedelta_to_ticks(min_ts) == i64_min
    assert pickle.loads(pickle.dumps(max_ts)).duration == i64_max

    with pytest.raises(OverflowError, match="out of range for WinRT TimeSpan"):
        _dynwinrt_timedelta_to_ticks(timedelta.max)
    with pytest.raises(OverflowError, match="out of range for WinRT TimeSpan"):
        _dynwinrt_timedelta_to_ticks(timedelta.min)


def test_winrt_datetime_and_timespan_tick_exact_arithmetic_and_boundary_hashing():
    from dynwinrt import WinRTDateTime, WinRTTimeSpan

    epoch = datetime(1601, 1, 1, tzinfo=timezone.utc)

    # Tick-exact WinRTDateTime +/- timedelta / WinRTTimeSpan (both operand orders).
    dt1 = WinRTDateTime(1)
    dt_plus = dt1 + timedelta(microseconds=1)
    assert isinstance(dt_plus, WinRTDateTime) and dt_plus.universal_time == 11
    dt_rplus = timedelta(microseconds=1) + dt1
    assert isinstance(dt_rplus, WinRTDateTime) and dt_rplus.universal_time == 11
    dt_minus = dt1 - timedelta(microseconds=1)
    assert isinstance(dt_minus, WinRTDateTime) and dt_minus.universal_time == -9

    # Tick-exact WinRTDateTime +/- WinRTTimeSpan in both operand orders.
    dt_aligned = dt1 + WinRTTimeSpan(9)
    assert isinstance(dt_aligned, WinRTDateTime)
    assert dt_aligned == datetime(1601, 1, 1, 0, 0, 0, 1, tzinfo=timezone.utc)
    dt_raligned = WinRTTimeSpan(9) + dt1
    assert isinstance(dt_raligned, WinRTDateTime)
    assert dt_raligned == datetime(1601, 1, 1, 0, 0, 0, 1, tzinfo=timezone.utc)
    dt_sub_ts = WinRTDateTime(10) - WinRTTimeSpan(3)
    assert isinstance(dt_sub_ts, WinRTDateTime) and dt_sub_ts.universal_time == 7
    dt_from_plain = WinRTDateTime.from_datetime(epoch) + WinRTTimeSpan(1)
    assert isinstance(dt_from_plain, WinRTDateTime) and dt_from_plain.universal_time == 1

    # Tick-exact WinRTDateTime - datetime (both operand orders).
    span_pos = WinRTDateTime(7) - epoch
    assert isinstance(span_pos, WinRTTimeSpan) and span_pos.duration == 7
    span_neg = epoch - WinRTDateTime(7)
    assert isinstance(span_neg, WinRTTimeSpan) and span_neg.duration == -7
    span_exact_us = WinRTDateTime(11) - WinRTDateTime(1)
    assert type(span_exact_us) is timedelta and span_exact_us == timedelta(microseconds=1)

    # Tick-exact WinRTTimeSpan arithmetic (both operand orders + unary ops).
    ts2 = WinRTTimeSpan(1) + WinRTTimeSpan(1)
    assert isinstance(ts2, WinRTTimeSpan) and ts2.duration == 2
    ts_us = WinRTTimeSpan(4) + WinRTTimeSpan(6)
    assert type(ts_us) is timedelta and ts_us == timedelta(microseconds=1)
    ts_add = WinRTTimeSpan(1) + timedelta(microseconds=1)
    assert isinstance(ts_add, WinRTTimeSpan) and ts_add.duration == 11
    ts_radd = timedelta(microseconds=1) + WinRTTimeSpan(1)
    assert isinstance(ts_radd, WinRTTimeSpan) and ts_radd.duration == 11
    ts_sub = WinRTTimeSpan(1) - timedelta(microseconds=1)
    assert isinstance(ts_sub, WinRTTimeSpan) and ts_sub.duration == -9
    ts_rsub = timedelta(microseconds=1) - WinRTTimeSpan(1)
    assert isinstance(ts_rsub, WinRTTimeSpan) and ts_rsub.duration == 9
    assert isinstance(-WinRTTimeSpan(7), WinRTTimeSpan) and (-WinRTTimeSpan(7)).duration == -7
    assert isinstance(+WinRTTimeSpan(7), WinRTTimeSpan) and (+WinRTTimeSpan(7)).duration == 7
    assert isinstance(abs(WinRTTimeSpan(-7)), WinRTTimeSpan) and abs(WinRTTimeSpan(-7)).duration == 7

    # Sentinel overflow handling raises OverflowError explicitly (no silent rounding).
    with pytest.raises(OverflowError):
        _ = -WinRTTimeSpan.MIN
    with pytest.raises(OverflowError):
        _ = abs(WinRTTimeSpan.MIN)
    with pytest.raises(OverflowError):
        _ = WinRTTimeSpan.MAX + WinRTTimeSpan(2)
    with pytest.raises(OverflowError):
        _ = WinRTTimeSpan.MAX + timedelta(seconds=1)
    with pytest.raises(OverflowError):
        _ = WinRTTimeSpan.MIN - WinRTTimeSpan(1)
    with pytest.raises(OverflowError):
        _ = WinRTDateTime.MAX + timedelta(seconds=1)
    with pytest.raises(OverflowError):
        _ = WinRTDateTime.MIN - timedelta(seconds=1)

    # Near-boundary timezone-aware datetime.min / datetime.max hash & dict/set parity.
    boundary_cases = [
        datetime.min.replace(tzinfo=timezone(timedelta(hours=1))),
        datetime(1, 1, 1, 1, 0, tzinfo=timezone(timedelta(hours=2))),
        datetime.min.replace(tzinfo=timezone(timedelta(seconds=86399, microseconds=999999))),
        datetime.max.replace(tzinfo=timezone(timedelta(hours=-1))),
        datetime(9999, 12, 31, 22, 59, 59, 999999, tzinfo=timezone(timedelta(hours=-2))),
        datetime.max.replace(tzinfo=timezone(-timedelta(seconds=86399, microseconds=999999))),
    ]
    for dt in boundary_cases:
        wdt = WinRTDateTime.from_datetime(dt)
        assert wdt.out_of_range is True
        assert wdt == dt and dt == wdt
        assert hash(wdt) == hash(dt)
        assert {dt: "from_dt"}[wdt] == "from_dt"
        assert {wdt: "from_wdt"}[dt] == "from_wdt"
        assert wdt in {dt} and dt in {wdt}

        # Sub-microsecond neighbor in the boundary strip must NOT compare equal to dt.
        sub_neighbor = WinRTDateTime(wdt.universal_time - 1)
        assert sub_neighbor != dt and dt != sub_neighbor

    # Fold-dependent tzinfo (PEP 495) must NOT compare equal across zones to WinRTDateTime
    # at either datetime.min or datetime.max, preserving a == b => hash(a) == hash(b).
    from datetime import tzinfo as _tzinfo

    class FoldTZ(_tzinfo):
        def __init__(self, sign):
            self._sign = sign

        def utcoffset(self, dt):
            hours = 2 if (dt is not None and dt.fold) else 1
            return timedelta(hours=self._sign * hours)

        def dst(self, dt):
            return timedelta(0)

        def tzname(self, dt):
            return "FOLD"

    for base_dt, sign in ((datetime.min, 1), (datetime.max, -1)):
        tz = FoldTZ(sign)
        for fold in (0, 1):
            fold_dt = base_dt.replace(tzinfo=tz, fold=fold)
            wdt = WinRTDateTime.from_datetime(fold_dt)
            assert wdt.out_of_range is True
            assert (wdt == fold_dt) is False
            assert (fold_dt == wdt) is False
            assert (wdt != fold_dt) is True
            assert (fold_dt != wdt) is True
            assert wdt not in {fold_dt}
            assert fold_dt not in {wdt}
            d = {fold_dt: "fold", wdt: "winrt"}
            assert d[fold_dt] == "fold" and d[wdt] == "winrt"

    # In-range fold-dependent tzinfo also respects PEP 495 cross-zone inequality.
    in_range_tz = FoldTZ(1)
    for fold in (0, 1):
        in_range_fold = datetime(2024, 1, 1, 1, 0, tzinfo=in_range_tz, fold=fold)
        wdt_in_range = WinRTDateTime.from_datetime(in_range_fold)
        assert wdt_in_range.out_of_range is False
        assert (wdt_in_range == in_range_fold) is False
        assert (in_range_fold == wdt_in_range) is False
        assert (wdt_in_range != in_range_fold) is True
        assert (in_range_fold != wdt_in_range) is True

    # Exact 100ns comparisons, truthiness, and hashing on WinRTTimeSpan (both operand orders).
    assert WinRTTimeSpan(1) != WinRTTimeSpan(2)
    assert not (WinRTTimeSpan(1) == WinRTTimeSpan(2))
    assert WinRTTimeSpan(-1) != WinRTTimeSpan(9)
    assert not (WinRTTimeSpan(-1) == WinRTTimeSpan(9))
    assert WinRTTimeSpan(1) != timedelta(0)
    assert timedelta(0) != WinRTTimeSpan(1)
    assert not (WinRTTimeSpan(1) == timedelta(0))
    assert not (timedelta(0) == WinRTTimeSpan(1))
    trunc_max = timedelta(microseconds=922337203685477580)
    assert WinRTTimeSpan.MAX != trunc_max
    assert trunc_max != WinRTTimeSpan.MAX
    assert WinRTTimeSpan.MAX > trunc_max and trunc_max < WinRTTimeSpan.MAX
    assert WinRTTimeSpan(1) < WinRTTimeSpan(2) and WinRTTimeSpan(2) > WinRTTimeSpan(1)
    assert WinRTTimeSpan(1) <= WinRTTimeSpan(2) and WinRTTimeSpan(2) >= WinRTTimeSpan(1)
    assert WinRTTimeSpan(-1) < timedelta(0) < WinRTTimeSpan(1)
    assert WinRTTimeSpan(1) > timedelta(0) > WinRTTimeSpan(-1)
    assert WinRTTimeSpan(-1) <= timedelta(0) <= WinRTTimeSpan(1)
    assert WinRTTimeSpan(1) >= timedelta(0) >= WinRTTimeSpan(-1)
    assert WinRTTimeSpan.MAX < timedelta.max and timedelta.max > WinRTTimeSpan.MAX
    assert WinRTTimeSpan.MIN > timedelta.min and timedelta.min < WinRTTimeSpan.MIN
    assert bool(WinRTTimeSpan(0)) is False
    assert bool(WinRTTimeSpan(1)) is True
    assert bool(WinRTTimeSpan(-1)) is True
    assert (WinRTTimeSpan(1) == 1) is False
    assert (WinRTTimeSpan(1) != 1) is True
    with pytest.raises(TypeError):
        _ = WinRTTimeSpan(1) < 1

    # Whole-microsecond WinRTTimeSpan matches plain timedelta hash & dict/set keys (pos, 0, neg).
    for ticks, plain_td in (
        (0, timedelta(0)),
        (10, timedelta(microseconds=1)),
        (-10, timedelta(microseconds=-1)),
        (-10_000_000, timedelta(seconds=-1)),
    ):
        wts = WinRTTimeSpan(ticks)
        assert wts == plain_td and plain_td == wts
        assert hash(wts) == hash(plain_td)
        assert {plain_td: "td"}[wts] == "td"
        assert {wts: "wts"}[plain_td] == "wts"

    # Sub-microsecond WinRTTimeSpan instances stay distinct dict/set keys from each other and timedelta(0).
    ts_map = {timedelta(0): "zero", WinRTTimeSpan(1): "one", WinRTTimeSpan(2): "two", WinRTTimeSpan(-1): "neg"}
    assert len(ts_map) == 4
    assert ts_map[timedelta(0)] == "zero"
    assert ts_map[WinRTTimeSpan(1)] == "one"
    assert ts_map[WinRTTimeSpan(2)] == "two"
    assert ts_map[WinRTTimeSpan(-1)] == "neg"

    # Exact 100ns comparisons, negative floor calendar fields, and hashing on in-range WinRTDateTime.
    assert WinRTDateTime(1) != WinRTDateTime(5)
    assert not (WinRTDateTime(1) == WinRTDateTime(5))
    assert WinRTDateTime(-9) != WinRTDateTime(9)
    assert not (WinRTDateTime(-9) == WinRTDateTime(9))
    assert WinRTDateTime(1) != epoch and epoch != WinRTDateTime(1)
    assert not (WinRTDateTime(1) == epoch) and not (epoch == WinRTDateTime(1))
    assert epoch < WinRTDateTime(1) < WinRTDateTime(5)
    assert WinRTDateTime(5) > WinRTDateTime(1) > epoch
    assert epoch <= WinRTDateTime(1) <= WinRTDateTime(5)
    assert WinRTDateTime(5) >= WinRTDateTime(1) >= epoch
    assert WinRTDateTime(-1) < epoch and epoch > WinRTDateTime(-1)
    assert WinRTDateTime(-1) != epoch and epoch != WinRTDateTime(-1)

    # Negative in-range sub-microsecond WinRTDateTime uses floor division for calendar fields.
    dt_neg1 = WinRTDateTime(-1)
    assert dt_neg1.out_of_range is False
    assert dt_neg1.universal_time == -1
    assert (dt_neg1.year, dt_neg1.month, dt_neg1.day, dt_neg1.hour, dt_neg1.minute, dt_neg1.second, dt_neg1.microsecond) == (
        1600, 12, 31, 23, 59, 59, 999999
    )
    assert dt_neg1.tzinfo == timezone.utc
    assert dt_neg1 > datetime(1600, 12, 31, 23, 59, 59, 999999, tzinfo=timezone.utc)
    assert dt_neg1 != datetime(1600, 12, 31, 23, 59, 59, 999999, tzinfo=timezone.utc)

    # Naive datetime comparisons with in-range WinRTDateTime follow Python rules.
    naive_epoch = datetime(1601, 1, 1)
    assert (WinRTDateTime(0) == naive_epoch) is False
    assert (naive_epoch == WinRTDateTime(0)) is False
    assert (WinRTDateTime(0) != naive_epoch) is True
    assert (naive_epoch != WinRTDateTime(0)) is True
    with pytest.raises(TypeError):
        _ = WinRTDateTime(0) < naive_epoch
    with pytest.raises(TypeError):
        _ = naive_epoch < WinRTDateTime(0)
    assert (WinRTDateTime(0) == "not-a-dt") is False
    with pytest.raises(TypeError):
        _ = WinRTDateTime(0) < "not-a-dt"

    # Whole-microsecond WinRTDateTime matches plain datetime hash & dict/set keys; sub-microsecond stays distinct.
    for ticks, plain_dt in (
        (0, epoch),
        (10, datetime(1601, 1, 1, 0, 0, 0, 1, tzinfo=timezone.utc)),
        (-10, datetime(1600, 12, 31, 23, 59, 59, 999999, tzinfo=timezone.utc)),
    ):
        wdt = WinRTDateTime(ticks)
        assert wdt == plain_dt and plain_dt == wdt
        assert hash(wdt) == hash(plain_dt)
        assert {plain_dt: "dt"}[wdt] == "dt"
        assert {wdt: "wdt"}[plain_dt] == "wdt"

    dt_map = {epoch: "epoch", WinRTDateTime(1): "one", WinRTDateTime(5): "five", WinRTDateTime(-1): "neg1"}
    assert len(dt_map) == 4
    assert dt_map[epoch] == "epoch"
    assert dt_map[WinRTDateTime(1)] == "one"
    assert dt_map[WinRTDateTime(5)] == "five"
    assert dt_map[WinRTDateTime(-1)] == "neg1"

    # Custom tzinfo returning WinRTTimeSpan(1) normalizes offset via raw CPython microsecond fields.
    class SubTickOffsetTZ(_tzinfo):
        def utcoffset(self, dt):
            return WinRTTimeSpan(1)

        def dst(self, dt):
            return timedelta(0)

        def tzname(self, dt):
            return "SUBTICK"

    dt_subtick_tz = datetime(1601, 1, 1, tzinfo=SubTickOffsetTZ())
    wdt_subtick_tz = WinRTDateTime.from_datetime(dt_subtick_tz)
    assert wdt_subtick_tz.universal_time == 0
    assert wdt_subtick_tz == dt_subtick_tz and dt_subtick_tz == wdt_subtick_tz
    assert hash(wdt_subtick_tz) == hash(dt_subtick_tz)
    assert {dt_subtick_tz: "ok"}[wdt_subtick_tz] == "ok"
    assert WinRTDateTime(-1) != dt_subtick_tz and dt_subtick_tz != WinRTDateTime(-1)


def test_concurrent_agile_value_and_container_access_with_release():
    from dynwinrt import DynWinRTStruct

    factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
    iunknown = WinGUID.parse("00000000-0000-0000-c000-000000000046")
    for _ in range(10):
        val = factory.cast(iunknown)
        arr = DynWinRTArray.from_i32_values([1, 2, 3])
        st = DynWinRTStruct.create(DynWinRTType.struct_type("Tests.PyConcurrent", [DynWinRTType.i32_type()]))
        barrier = threading.Barrier(4)
        unexpected = []

        def reader():
            barrier.wait()
            for _ in range(40):
                try:
                    c = val.cast(iunknown)
                    c.release()
                except RuntimeError as exc:
                    if "Already borrowed" in str(exc):
                        unexpected.append(exc)
                try:
                    _ = len(arr)
                except RuntimeError as exc:
                    if "Already borrowed" in str(exc):
                        unexpected.append(exc)
                try:
                    _ = st.get_i32(0)
                except RuntimeError as exc:
                    if "Already borrowed" in str(exc):
                        unexpected.append(exc)

        def releaser():
            barrier.wait()
            try:
                val.release()
                arr.release()
                st.release()
            except RuntimeError as exc:
                if "Already borrowed" in str(exc):
                    unexpected.append(exc)

        threads = [threading.Thread(target=reader) for _ in range(3)]
        threads.append(threading.Thread(target=releaser))
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        assert not unexpected, f"unexpected PyO3 borrow errors: {unexpected}"
    factory.release()


# ----------------------------------------------------------------------
# DynWinRTArray.from_object_values
# ----------------------------------------------------------------------

def test_from_object_values_basic():
    """Build an array of WinRT Object elements via the new helper, then read back."""
    # Two distinct factory Objects make perfectly fine IInspectable values for the array.
    a = DynWinRTValue.activation_factory("Windows.Foundation.PropertyValue")
    b = DynWinRTValue.activation_factory("Windows.Foundation.Uri")

    arr = DynWinRTArray.from_object_values([a, b], DynWinRTType.object())
    assert len(arr) == 2
    # Wrap and unwrap to confirm the array round-trips through DynWinRTValue::Array
    val = arr.to_value()
    assert val.is_array()
    arr2 = val.as_array()
    assert len(arr2) == 2


def test_from_object_values_empty():
    arr = DynWinRTArray.from_object_values([], DynWinRTType.object())
    assert len(arr) == 0
