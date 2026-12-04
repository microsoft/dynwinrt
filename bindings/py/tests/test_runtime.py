# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

import dynwinrt
import pytest
from dynwinrt import DynWinRTType, DynWinRTValue, WinGUID, ro_initialize


def test_to_number():
    """to_number should work for all integer-like types."""
    assert DynWinRTValue.from_i32(42).to_number() == 42
    assert DynWinRTValue.from_bool(True).to_number() == 1
    assert DynWinRTValue.from_i8(-5).to_number() == -5
    assert DynWinRTValue.from_u8(200).to_number() == 200
    assert DynWinRTValue.from_i16(-1000).to_number() == -1000
    assert DynWinRTValue.from_u16(5000).to_number() == 5000
    assert DynWinRTValue.from_u32(0xFFFFFFFF).to_number() == 0xFFFFFFFF


def test_to_i64():
    assert DynWinRTValue.from_i64(9999999999).to_i64() == 9999999999
    assert DynWinRTValue.from_u64(12345).to_i64() == 12345
    assert DynWinRTValue.from_i32(42).to_i64() == 42


def test_unsigned_conversions_preserve_full_range():
    assert DynWinRTValue.from_u32(0xFFFFFFFF).to_u32() == 0xFFFFFFFF
    assert DynWinRTValue.from_u64(0xFFFFFFFFFFFFFFFF).to_u64() == 0xFFFFFFFFFFFFFFFF
    assert DynWinRTValue.from_u64(0xFFFFFFFFFFFFFFFF).to_int() == 0xFFFFFFFFFFFFFFFF
    with pytest.raises(RuntimeError, match="does not fit"):
        DynWinRTValue.from_u64(0xFFFFFFFFFFFFFFFF).to_i64()


@pytest.mark.parametrize(
    ("factory", "value", "expected"),
    [
        (DynWinRTValue.from_i8, -128, -128),
        (DynWinRTValue.from_i8, 127, 127),
        (DynWinRTValue.from_u8, 0, 0),
        (DynWinRTValue.from_u8, 255, 255),
        (DynWinRTValue.from_i16, -32768, -32768),
        (DynWinRTValue.from_i16, 32767, 32767),
        (DynWinRTValue.from_u16, 0, 0),
        (DynWinRTValue.from_u16, 0xFFFF, 0xFFFF),
    ],
)
def test_narrow_scalar_constructors_accept_boundaries(factory, value, expected):
    assert factory(value).to_int() == expected


@pytest.mark.parametrize(
    ("factory", "value"),
    [
        (DynWinRTValue.from_i8, -129),
        (DynWinRTValue.from_i8, 128),
        (DynWinRTValue.from_u8, -1),
        (DynWinRTValue.from_u8, 256),
        (DynWinRTValue.from_i16, -32769),
        (DynWinRTValue.from_i16, 32768),
        (DynWinRTValue.from_u16, -1),
        (DynWinRTValue.from_u16, 0x1_0000),
    ],
)
def test_narrow_scalar_constructors_reject_overflow(factory, value):
    with pytest.raises(OverflowError):
        factory(value)


def test_to_f64():
    assert DynWinRTValue.from_f64(3.14).to_f64() == 3.14
    assert abs(DynWinRTValue.from_f32(1.5).to_f64() - 1.5) < 0.01
    assert DynWinRTValue.from_i32(10).to_f64() == 10.0


def test_to_bool():
    assert DynWinRTValue.from_bool(True).to_bool() is True
    assert DynWinRTValue.from_bool(False).to_bool() is False
    assert DynWinRTValue.from_i32(0).to_bool() is False
    assert DynWinRTValue.from_i32(1).to_bool() is True


def test_enum_value_in_to_number():
    etype = DynWinRTType.enum_type("RuntimeEnum", ["X", "Y"], [10, 20])
    ev = DynWinRTValue.enum_value(etype, 20)
    assert ev.to_number() == 20
    assert ev.to_string() == "Y"


def _setup_uri_handles():
    factory_iid = WinGUID.parse("44A9796F-723E-4FDF-A218-033E75B0C084")
    uri_iid = WinGUID.parse("9E365E57-48B2-4160-956F-C7385120BBFC")

    factory_type = DynWinRTType.register_interface(
        "RuntimeGilUriFactory", factory_iid
    ).add_method(
        "CreateUri",
        dynwinrt.DynWinRTMethodSig()
        .add_in(DynWinRTType.hstring())
        .add_out(DynWinRTType.object()),
    )
    uri_type = DynWinRTType.register_interface("RuntimeGilUri", uri_iid)
    for name in (
        "get_AbsoluteUri",
        "get_DisplayUri",
        "get_Domain",
        "get_Extension",
        "get_Fragment",
        "get_Host",
        "get_Password",
        "get_Path",
        "get_Query",
    ):
        uri_type = uri_type.add_method(
            name, dynwinrt.DynWinRTMethodSig().add_out(DynWinRTType.hstring())
        )
    uri_type = uri_type.add_method(
        "get_QueryParsed", dynwinrt.DynWinRTMethodSig().add_out(DynWinRTType.object())
    )
    for name in ("get_RawUri", "get_SchemeName", "get_UserName"):
        uri_type = uri_type.add_method(
            name, dynwinrt.DynWinRTMethodSig().add_out(DynWinRTType.hstring())
        )
    uri_type = uri_type.add_method(
        "get_Port", dynwinrt.DynWinRTMethodSig().add_out(DynWinRTType.i32_type())
    )
    uri_type = uri_type.add_method(
        "get_Suspicious", dynwinrt.DynWinRTMethodSig().add_out(DynWinRTType.bool_type())
    )
    uri_type = uri_type.add_method(
        "Equals",
        dynwinrt.DynWinRTMethodSig()
        .add_in(DynWinRTType.object())
        .add_out(DynWinRTType.bool_type()),
    )
    uri_type = uri_type.add_method(
        "CombineUri",
        dynwinrt.DynWinRTMethodSig()
        .add_in(DynWinRTType.hstring())
        .add_out(DynWinRTType.object()),
    )

    factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri").cast(
        factory_iid
    )
    try:
        uri = (
            factory_type.method(6)
            .invoke(factory, [DynWinRTValue.from_hstring("https://example.com:8443/a/b")])
            .cast(uri_iid)
        )
    finally:
        factory.release()
    return (
        uri,
        uri_iid,
        uri_type.method_by_name("get_Host"),
        uri_type.method_by_name("get_Port"),
        uri_type.method_by_name("CombineUri"),
    )


def test_synchronous_winrt_calls_do_not_starve_background_python_thread():
    """Synchronous WinRT calls release the GIL so a waiting Python thread runs immediately."""
    import sys
    import threading
    import time

    def assert_releases_gil(label, fn):
        worker_ready = threading.Event()
        go = threading.Lock()
        go.acquire()
        worker_ran = False

        def worker():
            nonlocal worker_ran
            worker_ready.set()
            # Blocks in OS lock wait with GIL released; once main releases `go`
            # (without dropping the GIL), this thread blocks in take_gil().
            with go:
                pass
            worker_ran = True

        thread = threading.Thread(target=worker)
        thread.start()
        assert worker_ready.wait(timeout=5), f"{label}: worker did not start"
        # Let worker enter OS wait inside go.acquire() before raising switchinterval.
        time.sleep(0.01)

        old_interval = sys.getswitchinterval()
        ran_during_loop = False
        try:
            # With a 10s switchinterval, main will not voluntarily yield the GIL
            # inside the 2s loop below unless `fn()` explicitly detaches the GIL.
            sys.setswitchinterval(10.0)
            go.release()
            deadline = time.perf_counter() + 2.0
            while not worker_ran and time.perf_counter() < deadline:
                fn()
            # Capture before finally/join(), because thread.join() releases the GIL.
            ran_during_loop = worker_ran
        finally:
            sys.setswitchinterval(old_interval)
            thread.join(timeout=5)

        assert not thread.is_alive(), f"{label}: worker thread did not finish"
        assert ran_during_loop, f"{label}: held the Python GIL and starved waiting Python thread"

    with dynwinrt.RoApartment():
        uri, uri_iid, get_host, get_port, combine_uri = _setup_uri_handles()
        buf = DynWinRTValue.from_bytes(b"hello-winrt-gil")
        boxed = dynwinrt.to_winrt_object("boxed-gil-check")
        try:
            rel_arg = DynWinRTValue.from_hstring("sub/page")

            def call_combine():
                combined = combine_uri.invoke(uri, [rel_arg])
                combined.release()

            def call_cast():
                casted = uri.cast(uri_iid)
                casted.release()

            def call_box_unbox():
                raw = dynwinrt.to_winrt_object("boxed")
                try:
                    assert dynwinrt.unbox_object(raw) == "boxed"
                finally:
                    raw.release()

            assert_releases_gil("Uri.combine_uri (invoke)", call_combine)
            assert_releases_gil("Uri.host (get_string)", lambda: get_host.get_string(uri))
            assert_releases_gil("Uri.port (get_i32)", lambda: get_port.get_i32(uri))
            assert_releases_gil("Uri.cast (QI)", call_cast)
            assert_releases_gil("IBuffer.to_bytes", lambda: buf.to_bytes())
            assert_releases_gil("unbox_object", lambda: dynwinrt.unbox_object(boxed))
            assert_releases_gil("to_winrt_object/unbox_object", call_box_unbox)
        finally:
            boxed.release()
            buf.release()
            uri.release()


def test_concurrent_release_during_detached_calls_stays_safe():
    """Releasing an agile DynWinRTValue from another thread while detached never raises Already borrowed."""
    import threading

    with dynwinrt.RoApartment():
        uri, uri_iid, get_host, get_port, combine_uri = _setup_uri_handles()
        rel_arg = DynWinRTValue.from_hstring("sub/page")
        errors = []
        try:
            for _ in range(100):
                target = combine_uri.invoke(uri, [rel_arg]).cast(uri_iid)
                start = threading.Barrier(2)

                def releaser():
                    try:
                        start.wait(timeout=5)
                        target.release()
                    except BaseException as exc:
                        errors.append(exc)

                worker = threading.Thread(target=releaser)
                worker.start()
                start.wait(timeout=5)
                try:
                    for op in (
                        lambda: get_host.get_string(target),
                        lambda: get_port.get_i32(target),
                        lambda: combine_uri.invoke(target, [rel_arg]).release(),
                        lambda: target.cast(uri_iid).release(),
                        lambda: target.identity_raw(),
                    ):
                        try:
                            op()
                        except RuntimeError as exc:
                            # Expected once released; must never be a PyO3 borrow conflict.
                            assert "has been released" in str(exc), exc
                finally:
                    worker.join(timeout=5)
                    target.release()
            assert not errors, errors
        finally:
            uri.release()
