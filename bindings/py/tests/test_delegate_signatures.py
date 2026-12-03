# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

import ctypes
import gc
import sys
import threading
import weakref

import pytest

from dynwinrt import (
    DynWinRTArray,
    DynWinRTMethodSig,
    DynWinRTType,
    DynWinRTValue,
    DynWinRtDelegate,
    RoApartment,
    WinGUID,
    projected_lifetime_scope,
)


IID = WinGUID.parse("3aec2802-07c0-4325-a95a-305a9ce4f7bd")


@pytest.fixture
def apartment():
    with RoApartment(), projected_lifetime_scope():
        yield


def test_signature_delegate_preserves_mixed_inputs_outputs_and_native_retention(apartment):
    signature = (
        DynWinRTMethodSig()
        .add_in(DynWinRTType.f32_type())
        .add_in(DynWinRTType.f64_type())
        .add_in(DynWinRTType.guid_type())
        .add_in(DynWinRTType.u64_type())
        .add_out(DynWinRTType.hstring())
        .add_out(DynWinRTType.u64_type())
    )

    class Handler:
        def __call__(self, single, double, guid, integer):
            assert single.to_f64() == 1.5
            assert double.to_f64() == 2.5
            assert guid.to_guid().to_string() == IID.to_string()
            return [DynWinRTValue.from_hstring("retained"), integer]

    handler = Handler()
    weak = weakref.ref(handler)
    owner = DynWinRtDelegate.create_with_signature(IID, signature, handler)
    native = owner.to_value()
    owner.release()
    del handler
    gc.collect()
    assert weak() is not None
    result = native.invoke_delegate(
        IID,
        signature,
        [
            DynWinRTValue.from_f32(1.5),
            DynWinRTValue.from_f64(2.5),
            DynWinRTValue.from_guid(IID),
            DynWinRTValue.from_u64(2**64 - 1),
        ],
    )
    assert result[0].to_string() == "retained"
    assert result[1].to_u64() == 2**64 - 1
    native.release()
    gc.collect()
    assert weak() is None


def test_input_only_delegate_supports_more_than_two_parameters(apartment):
    iid = WinGUID.parse("699a62d5-a8a5-431c-9c00-a75c70b30524")
    parameter_types = [DynWinRTType.object()] * 3
    observed = []
    owner = DynWinRtDelegate.create(
        iid, parameter_types, lambda *args: observed.extend(value.is_null() for value in args)
    )
    signature = DynWinRTMethodSig()
    for parameter in parameter_types:
        signature = signature.add_in(parameter)
    value = owner.to_value()
    try:
        assert value.invoke_delegate(iid, signature, [DynWinRTValue.null_value() for _ in range(3)]) == []
        assert observed == [True, True, True]
    finally:
        value.release()
        owner.release()


def test_signature_delegate_pass_fill_and_receive_arrays(apartment):
    iid = WinGUID.parse("970accdf-7092-4c80-a89a-2d126c702019")
    array = DynWinRTType.array_type(DynWinRTType.i32_type())
    signature = DynWinRTMethodSig().add_in(array).add_out_fill(array).add_out(array)

    def callback(values, capacity):
        assert values.as_array().to_i32_list() == [1, 2, 3]
        assert capacity.to_u32() == 2
        return [
            DynWinRTArray.from_i32_values([4, 5]).to_value(),
            DynWinRTArray.from_i32_values([6, 7, 8]).to_value(),
        ]

    owner = DynWinRtDelegate.create_with_signature(iid, signature, callback)
    native = owner.to_value()
    filled, received = native.invoke_delegate(
        iid,
        signature,
        [
            DynWinRTArray.from_i32_values([1, 2, 3]).to_value(),
            DynWinRTArray.from_i32_values([0, 0]).to_value(),
        ],
    )
    assert filled.as_array().to_i32_list() == [4, 5]
    assert received.as_array().to_i32_list() == [6, 7, 8]
    native.release()
    owner.release()


def test_delegate_rejects_async_callables_before_publication(apartment):
    iid = WinGUID.parse("b3e20c70-b945-49c7-9e66-1057bfe37c8e")

    async def coroutine():
        pass

    async def generator():
        yield 1

    class Handler:
        async def __call__(self):
            pass

    with pytest.raises(TypeError, match="callable"):
        DynWinRtDelegate.create(iid, [], 42)
    # Input-only notification delegates preserve legacy bare async-def behavior
    # (documented for subscribe_* / AsyncEventScope compatibility).
    legacy = DynWinRtDelegate.create(iid, [], coroutine)
    legacy.release()

    for callback in (coroutine, generator, Handler()):
        with pytest.raises(TypeError, match="synchronous"):
            DynWinRtDelegate.create_with_signature(iid, DynWinRTMethodSig(), callback)


def test_delegate_reports_and_closes_an_unawaited_coroutine_result(apartment, monkeypatch):
    iid = WinGUID.parse("b3e20c70-b945-49c7-9e66-1057bfe37c8e")
    reports = []
    monkeypatch.setattr(sys, "unraisablehook", reports.append)
    coroutines = []

    async def coroutine():
        raise AssertionError("a synchronous callback must not drive this")

    def callback():
        result = coroutine()
        coroutines.append(result)
        return result

    owner = DynWinRtDelegate.create_with_signature(iid, DynWinRTMethodSig(), callback)
    native = owner.to_value()
    with pytest.raises(OSError) as caught:
        native.invoke_delegate(iid, DynWinRTMethodSig(), [])
    assert caught.value.winerror == -1594998779  # 0xA0EE4005
    assert len(reports) == 1
    assert isinstance(reports[0].exc_value, TypeError)
    assert coroutines[0].cr_frame is None
    native.release()
    owner.release()


def test_result_delegate_runs_synchronously_on_a_native_callers_thread(apartment):
    iid = WinGUID.parse("2d8be91c-ac87-4a47-8376-17b9cc588fc9")
    signature = DynWinRTMethodSig().add_out(DynWinRTType.i32_type())
    callback_threads = []

    def callback():
        callback_threads.append(threading.get_ident())
        return [DynWinRTValue.from_i32(42)]

    owner = DynWinRtDelegate.create_with_signature(iid, signature, callback)
    native = owner.to_value()
    address = native.as_raw()
    vtable = ctypes.cast(address, ctypes.POINTER(ctypes.POINTER(ctypes.c_void_p))).contents
    invoke = ctypes.WINFUNCTYPE(
        ctypes.c_int32, ctypes.c_void_p, ctypes.POINTER(ctypes.c_int32)
    )(vtable[3])
    results = []

    def caller():
        output = ctypes.c_int32(-1)
        status = invoke(address, ctypes.byref(output))
        results.append((threading.get_ident(), status, output.value))

    thread = threading.Thread(target=caller)
    thread.start()
    thread.join(timeout=5)
    assert not thread.is_alive()
    assert results == [(thread.ident, 0, 42)]
    assert callback_threads == [thread.ident]
    native.release()
    owner.release()


def test_shutdown_python_callbacks_clears_retained_delegate_callables():
    script = """
import gc, subprocess, sys, weakref
from dynwinrt import (
    DynWinRTMethodSig, DynWinRTType, DynWinRTValue, DynWinRtDelegate,
    RoApartment, WinGUID, shutdown_python_callbacks,
)

with RoApartment(1):
    iid_void = WinGUID.parse("13fd99ec-a997-4497-aabc-247345013f26")
    iid_sig = WinGUID.parse("2d8be91c-ac87-4a47-8376-17b9cc588fc9")
    sig_void = DynWinRTMethodSig()
    sig_res = DynWinRTMethodSig().add_out(DynWinRTType.i32_type())

    def void_cb():
        return None

    def res_cb():
        return [DynWinRTValue.from_i32(7)]

    ref_void = weakref.ref(void_cb)
    ref_res = weakref.ref(res_cb)

    d_void = DynWinRtDelegate.create(iid_void, [], void_cb)
    d_res = DynWinRtDelegate.create_with_signature(iid_sig, sig_res, res_cb)
    alias_void = d_void.to_value().cast(iid_void)
    alias_res = d_res.to_value().cast(iid_sig)
    d_void.release()
    d_res.release()
    del void_cb, res_cb

    assert alias_void.invoke_delegate(iid_void, sig_void, []) == []
    assert alias_res.invoke_delegate(iid_sig, sig_res, [])[0].to_number() == 7
    assert ref_void() is not None and ref_res() is not None

    shutdown_python_callbacks()
    gc.collect()
    assert ref_void() is None and ref_res() is None

    for fn in (
        lambda: alias_void.invoke_delegate(iid_void, sig_void, []),
        lambda: alias_res.invoke_delegate(iid_sig, sig_res, []),
    ):
        try:
            fn()
        except OSError as err:
            assert err.winerror == -2147483629, err
        else:
            raise AssertionError("expected RO_E_CLOSED after shutdown")
    alias_void.release()
    alias_res.release()
print("delegate-shutdown-ok")
"""
    import subprocess

    result = subprocess.run(
        [sys.executable, "-B", "-c", script],
        capture_output=True,
        text=True,
        timeout=20,
    )
    assert result.returncode == 0, f"{result.stdout}\n{result.stderr}"
    assert "delegate-shutdown-ok" in result.stdout


def test_delegate_closures_are_collected_after_worker_thread_com_release(apartment):
    import gc
    import time
    import weakref

    # 1) Non-GIL ctypes Release for both create() and create_with_signature().
    iid_void = WinGUID.parse("13fd99ec-a997-4497-aabc-247345013f26")
    iid_sig = WinGUID.parse("2d8be91c-ac87-4a47-8376-17b9cc588fc9")
    sig_res = DynWinRTMethodSig().add_out(DynWinRTType.i32_type())

    def void_cb():
        return None

    def res_cb():
        return [DynWinRTValue.from_i32(9)]

    ref_void = weakref.ref(void_cb)
    ref_res = weakref.ref(res_cb)

    d_void = DynWinRtDelegate.create(iid_void, [], void_cb)
    d_res = DynWinRtDelegate.create_with_signature(iid_sig, sig_res, res_cb)
    del void_cb, res_cb

    for owner in (d_void, d_res):
        native = owner.to_value()
        owner.release()
        raw = native.as_raw()
        vtbl = ctypes.cast(raw, ctypes.POINTER(ctypes.POINTER(ctypes.c_void_p))).contents
        add_ref = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)(vtbl[1])
        release = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)(vtbl[2])
        add_ref(raw)
        native.release()
        # WINFUNCTYPE drops the GIL before calling COM Release on the last ref.
        assert release(raw) == 0

    gc.collect()
    assert ref_void() is None and ref_res() is None

    # 2) Real Windows ThreadPool worker-thread release after RunAsync completes.
    tp_iid = WinGUID.parse("b6bf67dd-84bd-44f8-ac1c-93ebcb9dba91")
    wih_iid = WinGUID.parse("1d1a8b8b-fa66-414f-9cbd-b65fc99d17fa")
    tp_iface = DynWinRTType.register_interface("IThreadPoolStaticsLeakCheck", tp_iid).add_method(
        "RunAsync",
        DynWinRTMethodSig()
        .add_in(DynWinRTType.delegate(wih_iid))
        .add_out(DynWinRTType.i_async_action()),
    )
    factory = DynWinRTValue.activation_factory("Windows.System.Threading.ThreadPool").cast(tp_iid)
    called = []

    def work(op):
        called.append(True)
        op.release()

    ref_work = weakref.ref(work)
    owner = DynWinRtDelegate.create(wih_iid, [DynWinRTType.i_async_action()], work)
    del work
    dv = owner.to_value()
    owner.release()
    op = tp_iface.method(6).invoke(factory, [dv])
    dv.release()
    op.wait()
    op.release()
    factory.release()
    deadline = time.monotonic() + 5.0
    while ref_work() is not None and time.monotonic() < deadline:
        gc.collect()
        time.sleep(0.02)
    assert called == [True]
    assert ref_work() is None, "ThreadPool worker-thread Release leaked Python delegate closure"


def test_delegate_create_and_create_with_signature_reject_reserved_iids(apartment):
    reserved = (
        "00000000-0000-0000-0000-000000000000",  # zeroed
        "00000000-0000-0000-c000-000000000046",  # IUnknown
        "af86e2e0-b12d-4c6a-9c5a-d7aa65101e90",  # IInspectable
        "94ea2b94-e9cc-49e0-c0ff-ee64ca8f5b90",  # IAgileObject
        "00000003-0000-0000-c000-000000000046",  # IMarshal
        "00000038-0000-0000-c000-000000000046",  # IWeakReferenceSource
        "00000037-0000-0000-c000-000000000046",  # IWeakReference
    )
    signature = DynWinRTMethodSig()
    for text in reserved:
        iid = WinGUID.parse(text)
        with pytest.raises(OSError, match="resolved delegate IID"):
            DynWinRtDelegate.create(iid, [], lambda: None)
        with pytest.raises(OSError, match="resolved delegate IID"):
            DynWinRtDelegate.create_with_signature(iid, signature, lambda: [])


def test_signature_delegate_released_output_reports_output_slot(apartment, monkeypatch):
    iid = WinGUID.parse("7f0a4b21-1f8e-4d5e-969f-6b19be317a4d")
    signature = DynWinRTMethodSig().add_out(DynWinRTType.object())
    reports = []
    monkeypatch.setattr(sys, "unraisablehook", reports.append)

    released = DynWinRTValue.from_hstring("temporary")
    released.release()

    owner = DynWinRtDelegate.create_with_signature(iid, signature, lambda: [released])
    native = owner.to_value()
    try:
        with pytest.raises(OSError):
            native.invoke_delegate(iid, signature, [])
        assert len(reports) == 1
        assert isinstance(reports[0].exc_value, RuntimeError)
        message = str(reports[0].exc_value)
        assert "output 0 of delegate callback outputs" in message, message
        assert "argument 0" not in message, message
    finally:
        native.release()
        owner.release()

