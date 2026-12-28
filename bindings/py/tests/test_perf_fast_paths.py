# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Tests for Perf Wave P5 Python binding fast paths, UTF-16 bridge, lazy asyncio,
apartment-scoped activation factory cache, Rust weakref tracking, and fused wrapping."""

from __future__ import annotations

import asyncio
import gc
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import shutil
import subprocess
import sys
import textwrap
import threading
from types import SimpleNamespace
import weakref

import pytest

import dynwinrt as dw
from dynwinrt import (
    AsyncEventScope,
    DynWinRTImplementation,
    DynWinRTImplementationMethod,
    DynWinRTInterfacePlan,
    DynWinRTMethodSig,
    DynWinRTStruct,
    DynWinRTType,
    DynWinRTValue,
    DynWinRTArray,
    RO_INIT_SINGLETHREADED,
    RoApartment,
    WinGUID,
    projected_lifetime_scope,
)
from dynwinrt.dynwinrt import (
    _dynwinrt_projected_from_native,
    _dynwinrt_projected_from_native_exact,
)

IID_IURI_FACTORY = WinGUID.parse("44a9796f-723e-4fdf-a218-033e75b0c084")
IID_IURI_ESCAPE_STATICS = WinGUID.parse("c1d432ba-c824-4452-a7fd-512bc3bbe9a1")
IID_IURI = WinGUID.parse("9e365e57-48b2-4160-956f-c7385120bbfc")
IID_IURI_CANONICAL = WinGUID.parse("758d9661-221c-480f-a339-50656673f46f")
IID_IPROPERTY_VALUE_STATICS = WinGUID.parse("629bdbc8-d932-4ff4-96b9-8d96c5c1e858")
IID_IPROPERTY_VALUE = WinGUID.parse("4bd682dd-7554-40e9-9a9b-82654ede7e62")
IID_IBUFFER_FACTORY = WinGUID.parse("71af914d-c10f-484b-bc50-14bc623b3a27")
IID_IBUFFER = WinGUID.parse("905a0fe0-bc53-11df-8c49-001e4fc686da")


def _run_subprocess(code: str) -> str:
    result = subprocess.run(
        [sys.executable, "-B", "-c", textwrap.dedent(code)],
        capture_output=True,
        text=True,
        timeout=60,
        check=False,
    )
    assert result.returncode == 0, (
        f"subprocess exited with {result.returncode}\n"
        f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}"
    )
    return result.stdout


# ======================================================================
# 1. Lazy import asyncio
# ======================================================================


def test_import_dynwinrt_and_sync_calls_do_not_load_asyncio():
    out = _run_subprocess(
        """
        import sys
        import dynwinrt as dw

        assert "asyncio" not in sys.modules, "import dynwinrt eagerly imported asyncio"
        assert dw.inspect_error(ValueError()).code == "ERR_UNKNOWN"

        iid_fac = dw.WinGUID.parse("44a9796f-723e-4fdf-a218-033e75b0c084")
        iid_uri = dw.WinGUID.parse("9e365e57-48b2-4160-956f-c7385120bbfc")
        fac_t = dw.DynWinRTType.register_interface("ILazyAsyncUriFac", iid_fac).add_method(
            "CreateUri",
            dw.DynWinRTMethodSig().add_in(dw.DynWinRTType.hstring()).add_out(dw.DynWinRTType.object()),
        )
        with dw.RoApartment(), dw.projected_lifetime_scope():
            fac = dw.DynWinRTValue._cached_activation_factory("Windows.Foundation.Uri", iid_fac)
            uri = fac_t.method(6).invoke_hstring(fac, "https://example.com/")
            assert not uri.is_null()
        assert "asyncio" not in sys.modules, "sync WinRT calls imported asyncio"
        print("OK")
        """
    )
    assert out.strip() == "OK"


def test_lazy_asyncio_still_works_for_async_event_scope_and_winrt_coroutines():
    out = _run_subprocess(
        """
        import sys
        import typing
        import dynwinrt

        assert "asyncio" not in sys.modules
        assert "AsyncEventScope" in dynwinrt.__all__
        assert "AsyncEventScope" in dir(dynwinrt)

        from dynwinrt import AsyncEventScope
        import asyncio

        hints = typing.get_type_hints(AsyncEventScope.__init__)
        assert hints["loop"] is asyncio.AbstractEventLoop, hints
        assert hints["return"] is type(None), hints
        print("OK")
        """
    )
    assert out.strip() == "OK"

    async def _run() -> None:
        loop = asyncio.get_running_loop()
        async with AsyncEventScope(loop=loop) as events:
            unsubscribed = []

            def subscribe(_cb):
                return lambda: unsubscribed.append(True)

            async def handler():
                pass

            stop = events.subscribe(subscribe, handler)
            stop()
            assert unsubscribed == [True]

    asyncio.run(_run())


# ======================================================================
# 2. Direct UTF-16 PyUnicode <-> HSTRING bridge
# ======================================================================


UTF16_TEST_STRINGS = [
    "",
    "a",
    "https://example.com:8080/path?q=1#frag",
    "caf\u00e9 na\u00efve \u00ff",  # Latin-1 (1BYTE_KIND)
    "a\x00b\x00\x00c",  # embedded NULs (1BYTE_KIND)
    "你好世界\x00テスト\u2603",  # BMP CJK + NUL + symbol (2BYTE_KIND)
    "\ufeffleading BOM BMP",  # leading U+FEFF (2BYTE_KIND)
    "hello 😀🚀🎉\x00world",  # astral emoji + NUL (4BYTE_KIND)
    "\ufeff😀 leading BOM astral",  # leading U+FEFF + astral (4BYTE_KIND)
    "x" * 255,
    "x" * 256,
    "x" * 257,
    "x" * 600,
    "\u00e9" * 600,
    "中" * 600,
    "😀" * 127,
    "😀" * 128,
    "😀" * 129,
    "😀" * 600,
]


@pytest.mark.parametrize("text", UTF16_TEST_STRINGS)
def test_utf16_direct_roundtrip_value_struct_and_array(text: str):
    v = DynWinRTValue.from_hstring(text)
    assert v.to_string() == text
    assert str(v) == text

    st_t = DynWinRTType.struct_type("Tests.P5Utf16Struct", [DynWinRTType.hstring()])
    st = DynWinRTStruct.create(st_t)
    st.set_hstring(0, text)
    assert st.get_hstring(0) == text

    arr = DynWinRTArray.from_string_values([text, "tail"])
    assert arr.to_string_list() == [text, "tail"]


def test_utf16_lone_surrogate_lossy_decode():
    v = DynWinRTValue.from_hstring("\ud800")
    assert v.to_string() == "\ufffd"


# ======================================================================
# 3. Complete DynWinRTMethodHandle fast-path surface
# ======================================================================


def test_fast_getters_setters_typed_invokes_and_on_iid_against_real_winrt():
    uri_fac_t = (
        DynWinRTType.register_interface("IP5UriFactory", IID_IURI_FACTORY)
        .add_method(
            "CreateUri",
            DynWinRTMethodSig()
            .add_in(DynWinRTType.hstring())
            .add_out(DynWinRTType.object()),
        )
        .add_method(
            "CreateWithRelativeUri",
            DynWinRTMethodSig()
            .add_in(DynWinRTType.hstring())
            .add_in(DynWinRTType.hstring())
            .add_out(DynWinRTType.object()),
        )
    )
    uri_escape_t = (
        DynWinRTType.register_interface("IP5UriEscapeStatics", IID_IURI_ESCAPE_STATICS)
        .add_method(
            "UnescapeComponent",
            DynWinRTMethodSig()
            .add_in(DynWinRTType.hstring())
            .add_out(DynWinRTType.hstring()),
        )
        .add_method(
            "EscapeComponent",
            DynWinRTMethodSig()
            .add_in(DynWinRTType.hstring())
            .add_out(DynWinRTType.hstring()),
        )
    )
    uri_t = DynWinRTType.register_interface("IP5Uri", IID_IURI)
    for name, typ in [
        ("get_AbsoluteUri", DynWinRTType.hstring()),
        ("get_DisplayUri", DynWinRTType.hstring()),
        ("get_Domain", DynWinRTType.hstring()),
        ("get_Extension", DynWinRTType.hstring()),
        ("get_Fragment", DynWinRTType.hstring()),
        ("get_Host", DynWinRTType.hstring()),
        ("get_Password", DynWinRTType.hstring()),
        ("get_Path", DynWinRTType.hstring()),
        ("get_Query", DynWinRTType.hstring()),
        ("get_QueryParsed", DynWinRTType.object()),
        ("get_RawUri", DynWinRTType.hstring()),
        ("get_SchemeName", DynWinRTType.hstring()),
        ("get_UserName", DynWinRTType.hstring()),
        ("get_Port", DynWinRTType.i32_type()),
        ("get_Suspicious", DynWinRTType.bool_type()),
    ]:
        uri_t = uri_t.add_method(name, DynWinRTMethodSig().add_out(typ))
    uri_t = uri_t.add_method(
        "Equals",
        DynWinRTMethodSig()
        .add_in(DynWinRTType.interface(IID_IURI))
        .add_out(DynWinRTType.bool_type()),
    )

    uri_canon_t = DynWinRTType.register_interface(
        "IP5UriCanonical", IID_IURI_CANONICAL
    ).add_method(
        "get_AbsoluteCanonicalUri",
        DynWinRTMethodSig().add_out(DynWinRTType.hstring()),
    )

    buf_fac_t = DynWinRTType.register_interface(
        "IP5BufferFactory", IID_IBUFFER_FACTORY
    ).add_method(
        "Create",
        DynWinRTMethodSig()
        .add_in(DynWinRTType.u32_type())
        .add_out(DynWinRTType.object()),
    )
    buf_t = (
        DynWinRTType.register_interface("IP5Buffer", IID_IBUFFER)
        .add_method("get_Capacity", DynWinRTMethodSig().add_out(DynWinRTType.u32_type()))
        .add_method("get_Length", DynWinRTMethodSig().add_out(DynWinRTType.u32_type()))
        .add_method("put_Length", DynWinRTMethodSig().add_in(DynWinRTType.u32_type()))
    )

    pv_statics_t = DynWinRTType.register_interface(
        "IP5PropertyValueStatics", IID_IPROPERTY_VALUE_STATICS
    )
    for name, in_t in [
        ("CreateEmpty", None),
        ("CreateUInt8", DynWinRTType.u8_type()),
        ("CreateInt16", DynWinRTType.i16_type()),
        ("CreateUInt16", DynWinRTType.u16_type()),
        ("CreateInt32", DynWinRTType.i32_type()),
        ("CreateUInt32", DynWinRTType.u32_type()),
        ("CreateInt64", DynWinRTType.i64_type()),
        ("CreateUInt64", DynWinRTType.u64_type()),
        ("CreateSingle", DynWinRTType.f32_type()),
        ("CreateDouble", DynWinRTType.f64_type()),
        ("CreateChar16", DynWinRTType.char16()),
        ("CreateBoolean", DynWinRTType.bool_type()),
        ("CreateString", DynWinRTType.hstring()),
        ("CreateInspectable", DynWinRTType.object()),
    ]:
        sig = DynWinRTMethodSig()
        if in_t is not None:
            sig = sig.add_in(in_t)
        pv_statics_t = pv_statics_t.add_method(name, sig.add_out(DynWinRTType.object()))

    pv_t = DynWinRTType.register_interface("IP5PropertyValue", IID_IPROPERTY_VALUE)
    for name, out_t in [
        ("get_Type", DynWinRTType.i32_type()),
        ("get_IsNumericScalar", DynWinRTType.bool_type()),
        ("GetUInt8", DynWinRTType.u8_type()),
        ("GetInt16", DynWinRTType.i16_type()),
        ("GetUInt16", DynWinRTType.u16_type()),
        ("GetInt32", DynWinRTType.i32_type()),
        ("GetUInt32", DynWinRTType.u32_type()),
        ("GetInt64", DynWinRTType.i64_type()),
        ("GetUInt64", DynWinRTType.u64_type()),
        ("GetSingle", DynWinRTType.f32_type()),
        ("GetDouble", DynWinRTType.f64_type()),
        ("GetChar16", DynWinRTType.char16()),
        ("GetBoolean", DynWinRTType.bool_type()),
        ("GetString", DynWinRTType.hstring()),
    ]:
        pv_t = pv_t.add_method(name, DynWinRTMethodSig().add_out(out_t))

    with RoApartment(), projected_lifetime_scope():
        # Uri: invoke_hstring, invoke_2_hstring, invoke_hstring_to_str, invoke_obj_to_bool, get_string_on_iid
        uri_fac = DynWinRTValue._cached_activation_factory(
            "Windows.Foundation.Uri", IID_IURI_FACTORY
        )
        u1 = uri_fac_t.method(6).invoke_hstring(
            uri_fac, "https://example.com:8080/a/b?k=v"
        ).cast(IID_IURI)
        u2 = uri_fac_t.method(7).invoke_2_hstring(
            uri_fac, "https://example.com:8080/a/", "b?k=v"
        ).cast(IID_IURI)
        u3 = uri_fac_t.method(6).invoke_hstring(
            uri_fac, "https://other.example.com/"
        ).cast(IID_IURI)

        assert uri_t.method(11).get_string(u1) == "example.com"
        assert uri_t.method(19).get_i32(u1) == 8080
        assert uri_t.method(20).get_bool(u1) is False
        assert not uri_t.method(15).get_obj(u1).is_null()
        with projected_lifetime_scope():
            parsed = uri_t.method(15).get_obj_or_none(u1)
            assert parsed is not None and not parsed.is_null()
        assert parsed.is_released()
        with pytest.raises(RuntimeError, match="released"):
            uri_t.method(15).get_obj_or_none(parsed)
        assert uri_t.method(21).invoke_obj_to_bool(u1, u2) is True
        assert uri_t.method(21).invoke_obj_to_bool(u1, u3) is False
        assert (
            uri_canon_t.method(6).get_string_on_iid(u1, IID_IURI_CANONICAL)
            == "https://example.com:8080/a/b?k=v"
        )
        assert (
            uri_t.method(15).get_obj_on_iid(u1, IID_IURI).is_null() is False
        )
        # IID mismatch fails closed
        with pytest.raises(RuntimeError, match="does not match"):
            uri_canon_t.method(6).get_string_on_iid(u1, IID_IURI)

        esc_fac = DynWinRTValue._cached_activation_factory(
            "Windows.Foundation.Uri", IID_IURI_ESCAPE_STATICS
        )
        assert (
            uri_escape_t.method(7).invoke_hstring_to_str(esc_fac, "hello world 😀")
            == "hello%20world%20%F0%9F%98%80"
        )

        # Buffer: invoke_u32, get_u32, set_u32, get_u32_on_iid
        buf_fac = DynWinRTValue._cached_activation_factory(
            "Windows.Storage.Streams.Buffer", IID_IBUFFER_FACTORY
        )
        buf = buf_fac_t.method(6).invoke_u32(buf_fac, 64).cast(IID_IBUFFER)
        assert buf_t.method(6).get_u32(buf) == 64
        assert buf_t.method(7).get_u32(buf) == 0
        buf_t.method(8).set_u32(buf, 32)
        assert buf_t.method(7).get_u32(buf) == 32
        assert buf_t.method(7).get_u32_on_iid(buf, IID_IBUFFER) == 32

        # PropertyValue: invoke_{i32,u32,f64,bool,hstring,obj} + get_{i32,u32,i64,u64,f32,f64,bool,string} + *_on_iid
        pv_fac = DynWinRTValue._cached_activation_factory(
            "Windows.Foundation.PropertyValue", IID_IPROPERTY_VALUE_STATICS
        )
        pv_i32 = pv_statics_t.method(10).invoke_i32(pv_fac, -42)
        assert pv_t.method(11).get_i32_on_iid(pv_i32, IID_IPROPERTY_VALUE) == -42
        assert pv_t.method(11).get_i32(pv_i32.cast(IID_IPROPERTY_VALUE)) == -42

        pv_u32 = pv_statics_t.method(11).invoke_u32(pv_fac, 3_000_000_000)
        assert pv_t.method(12).get_u32_on_iid(pv_u32, IID_IPROPERTY_VALUE) == 3_000_000_000

        pv_i64 = pv_statics_t.method(12).invoke(pv_fac, [DynWinRTValue.from_i64(-(1 << 50))])
        assert pv_t.method(13).get_i64(pv_i64.cast(IID_IPROPERTY_VALUE)) == -(1 << 50)

        pv_u64 = pv_statics_t.method(13).invoke(pv_fac, [DynWinRTValue.from_u64(1 << 62)])
        assert pv_t.method(14).get_u64(pv_u64.cast(IID_IPROPERTY_VALUE)) == (1 << 62)

        pv_f32 = pv_statics_t.method(14).invoke(pv_fac, [DynWinRTValue.from_f32(1.5)])
        assert pv_t.method(15).get_f32(pv_f32.cast(IID_IPROPERTY_VALUE)) == pytest.approx(1.5)

        pv_f64 = pv_statics_t.method(15).invoke_f64(pv_fac, 3.1415926535)
        assert pv_t.method(16).get_f64_on_iid(pv_f64, IID_IPROPERTY_VALUE) == pytest.approx(
            3.1415926535
        )
        assert pv_t.method(16).get_f64(pv_f64.cast(IID_IPROPERTY_VALUE)) == pytest.approx(
            3.1415926535
        )

        pv_bool = pv_statics_t.method(17).invoke_bool(pv_fac, True)
        assert pv_t.method(18).get_bool_on_iid(pv_bool, IID_IPROPERTY_VALUE) is True

        pv_str = pv_statics_t.method(18).invoke_hstring(pv_fac, "hello 😀\x00utf16")
        assert pv_t.method(19).get_string_on_iid(pv_str, IID_IPROPERTY_VALUE) == "hello 😀\x00utf16"

        pv_obj = pv_statics_t.method(19).invoke_obj(pv_fac, u1)
        assert pv_obj.identity_raw() == u1.identity_raw()

        def bind(slot):
            return pv_statics_t.method(slot).bind_factory(
                "Windows.Foundation.PropertyValue", IID_IPROPERTY_VALUE_STATICS
            )

        assert bind(6).get_obj().is_null()
        assert bind(6).get_obj_or_none() is None
        assert pv_statics_t.method(6).get_obj_or_none(pv_fac) is None
        assert dw.unbox_object(bind(10).invoke_i32(-42)) == -42
        assert dw.unbox_object(bind(11).invoke_u32(3_000_000_000)) == 3_000_000_000
        assert dw.unbox_object(bind(15).invoke_f64(3.25)) == 3.25
        assert dw.unbox_object(bind(17).invoke_bool(True)) is True
        assert bind(19).invoke_obj(u1).identity_raw() == u1.identity_raw()
        value = DynWinRTValue.from_i64(1 << 40)
        assert dw.unbox_object(bind(12).invoke([value])) == 1 << 40
        result, = bind(12).invoke_all([value])
        assert dw.unbox_object(result) == 1 << 40
        value.release()
        with pytest.raises(RuntimeError, match="released"):
            bind(12).invoke([value])

        create = uri_fac_t.method(6).bind_factory("Windows.Foundation.Uri", IID_IURI_FACTORY)
        relative = uri_fac_t.method(7).bind_factory("Windows.Foundation.Uri", IID_IURI_FACTORY)
        one = create.invoke_hstring("https://example.com/a/b").cast(IID_IURI)
        two = relative.invoke_2_hstring("https://example.com/a/", "b").cast(IID_IURI)
        assert uri_t.method(21).invoke_obj_to_bool(one, two)
        with pytest.raises(RuntimeError, match="does not match"):
            uri_fac_t.method(6).bind_factory("Windows.Foundation.Uri", IID_IURI_ESCAPE_STATICS)


def test_bound_factory_validates_accessor_signatures_before_dispatch():
    iid = WinGUID.parse("9f1d091b-d586-4913-9b6a-a9bd2dc12874")
    currency = DynWinRTType.register_interface("ICurrencyIdentifiersStatics", iid).add_method(
        "get_AED", DynWinRTMethodSig().add_out(DynWinRTType.hstring())
    ).method(6).bind_factory("Windows.Globalization.CurrencyIdentifiers", iid)
    with RoApartment():
        assert currency.get_string() == "AED"
        for suffix in ("i32", "u32", "i64", "u64", "f32", "f64", "bool", "obj"):
            with pytest.raises(OSError):
                getattr(currency, "get_" + suffix)()
            value = DynWinRTValue.from_i32(1) if suffix == "obj" else True
            with pytest.raises(OSError):
                getattr(currency, "set_" + suffix)(value)
        with pytest.raises(OSError):
            currency.set_hstring("bad")
        with pytest.raises(OSError):
            currency.set_string("bad")
        assert currency.get_string() == "AED"

    async def check_preflight():
        released = DynWinRTValue.from_i32(1)
        released.release()
        with projected_lifetime_scope():
            for call, arg in (
                (currency.invoke, [released]),
                (currency.invoke_all, [released]),
                (currency.invoke_obj, released),
                (currency.invoke_obj_to_bool, released),
                (currency.set_obj, released),
            ):
                # The scope error must precede even an invalid input pin.
                with pytest.raises(RuntimeError, match="different thread"):
                    await asyncio.to_thread(call, arg)

    asyncio.run(check_preflight())


@pytest.mark.parametrize("warm", [False, True])
def test_bound_factory_rejects_foreign_scope_before_write(storage_sdk, tmp_path, warm):
    path = tmp_path / "scope.txt"
    path.write_text("original", encoding="utf-8")
    write = storage_sdk.PathIO.write_text_async

    async def write_local(text):
        with projected_lifetime_scope():
            await write(str(path), text)

    async def exercise():
        asyncio.get_running_loop().set_default_executor(ThreadPoolExecutor(max_workers=1))
        if warm:
            await asyncio.to_thread(lambda: asyncio.run(write_local("original")))
        with projected_lifetime_scope():
            with pytest.raises(RuntimeError, match="different thread"):
                await asyncio.to_thread(write, str(path), "changed")
        # A mistakenly dispatched async write can finish after the caller raises.
        await asyncio.sleep(0.1)
        assert path.read_text(encoding="utf-8-sig") == "original"
        with projected_lifetime_scope(), pytest.raises(RuntimeError, match="different thread"):
            await asyncio.to_thread(storage_sdk.Uri.escape_component, "a b")
        await write_local("owner")
        assert path.read_text(encoding="utf-8-sig") == "owner"

    asyncio.run(exercise())


def test_bound_factory_reuses_metadata_across_apartments_and_retries_failures():
    method = DynWinRTType.register_interface(
        "IP5UriEscapeStatics", IID_IURI_ESCAPE_STATICS
    ).add_method(
        "UnescapeComponent",
        DynWinRTMethodSig().add_in(DynWinRTType.hstring()).add_out(DynWinRTType.hstring()),
    ).method(6)
    unescape = method.bind_factory("Windows.Foundation.Uri", IID_IURI_ESCAPE_STATICS)
    missing = method.bind_factory("Tests.MissingClass", IID_IURI_ESCAPE_STATICS)
    barrier = threading.Barrier(4, timeout=30)

    def worker(index):
        for mode in (RO_INIT_SINGLETHREADED, dw.RO_INIT_MULTITHREADED, RO_INIT_SINGLETHREADED):
            with RoApartment(mode):
                barrier.wait()
                for _ in range(20):
                    assert unescape.invoke_hstring_to_str(f"a%20{index}") == f"a {index}"

    with ThreadPoolExecutor(max_workers=4) as pool:
        list(pool.map(worker, range(4)))
    with RoApartment():
        for _ in range(2):
            with pytest.raises(OSError):
                missing.invoke_hstring_to_str("test")
        assert unescape.invoke_hstring_to_str("a%20b") == "a b"


def test_all_fast_setters_and_released_arg_rejection():
    iid = WinGUID.parse("6f0a5c11-4422-4a91-9e10-9a1b2c3d4e5f")
    methods_spec = [
        ("put_Str", 6, DynWinRTMethodSig().add_in(DynWinRTType.hstring())),
        ("put_Bool", 7, DynWinRTMethodSig().add_in(DynWinRTType.bool_type())),
        ("put_I32", 8, DynWinRTMethodSig().add_in(DynWinRTType.i32_type())),
        ("put_U32", 9, DynWinRTMethodSig().add_in(DynWinRTType.u32_type())),
        ("put_I64", 10, DynWinRTMethodSig().add_in(DynWinRTType.i64_type())),
        ("put_U64", 11, DynWinRTMethodSig().add_in(DynWinRTType.u64_type())),
        ("put_F32", 12, DynWinRTMethodSig().add_in(DynWinRTType.f32_type())),
        ("put_F64", 13, DynWinRTMethodSig().add_in(DynWinRTType.f64_type())),
        ("put_Obj", 14, DynWinRTMethodSig().add_in(DynWinRTType.object())),
    ]
    iface = DynWinRTType.register_interface("IP5AllSetters", iid)
    plan_methods = []
    for name, slot, sig in methods_spec:
        iface = iface.add_method(name, sig)
        plan_methods.append(DynWinRTImplementationMethod(name, slot, sig))

    recorded: dict[int, object] = {}

    def on_call(_iface_idx: int, slot: int, args: list[DynWinRTValue]) -> list[DynWinRTValue]:
        v = args[0]
        if slot == 6:
            recorded[slot] = v.to_string()
        elif slot == 7:
            recorded[slot] = v.to_bool()
        elif slot == 8:
            recorded[slot] = v.to_number()
        elif slot == 9:
            recorded[slot] = v.to_u32()
        elif slot == 10:
            recorded[slot] = v.to_i64()
        elif slot == 11:
            recorded[slot] = v.to_u64()
        elif slot in (12, 13):
            recorded[slot] = v.to_f64()
        elif slot == 14:
            recorded[slot] = None if v.is_null() else v.identity_raw()
        return []

    plan = DynWinRTInterfacePlan.create("IP5AllSetters", iface, plan_methods)
    with DynWinRTImplementation.create([plan], on_call) as impl:
        obj = impl.to_value().cast(iid)
        iface.method(6).set_hstring(obj, "hello 😀\x00中")
        iface.method(7).set_bool(obj, True)
        iface.method(8).set_i32(obj, -12345)
        iface.method(9).set_u32(obj, 3_500_000_000)
        iface.method(10).set_i64(obj, -(1 << 55))
        iface.method(11).set_u64(obj, (1 << 63) + 7)
        iface.method(12).set_f32(obj, 2.5)
        iface.method(13).set_f64(obj, -9.25)
        iface.method(14).set_obj(obj, DynWinRTValue.null_value())

        assert recorded[6] == "hello 😀\x00中"
        assert recorded[7] is True
        assert recorded[8] == -12345
        assert recorded[9] == 3_500_000_000
        assert recorded[10] == -(1 << 55)
        assert recorded[11] == (1 << 63) + 7
        assert recorded[12] == pytest.approx(2.5)
        assert recorded[13] == pytest.approx(-9.25)
        assert recorded[14] is None

        # Released argument must fail closed before native dispatch.
        released = DynWinRTValue.from_hstring("gone")
        released.release()
        with pytest.raises(RuntimeError, match="released"):
            iface.method(14).set_obj(obj, released)
        obj.release()


def test_unbound_method_handle_rejects_raw_async_receiver_before_dispatch(tmp_path):
    iid_storage_file = WinGUID.parse("fa3f6186-4214-428c-a64c-14c9ac7315ea")
    iid_storage_statics = WinGUID.parse("5984c710-daf2-43c8-8bb4-a4d3eacfd03f")
    iid_async_info = WinGUID.parse("00000036-0000-0000-c000-000000000046")

    storage_type = DynWinRTType.runtime_class(
        "Windows.Storage.StorageFile",
        DynWinRTType.interface(iid_storage_file),
    )
    statics = DynWinRTType.register_interface(
        "IP5UnboundAsyncGuardStatics", iid_storage_statics
    ).add_method(
        "GetFileFromPathAsync",
        DynWinRTMethodSig()
        .add_in(DynWinRTType.hstring())
        .add_out(DynWinRTType.i_async_operation(storage_type)),
    )
    bound_async_info = DynWinRTType.register_interface(
        "IP5BoundAsyncInfo", iid_async_info
    ).add_method(
        "get_Id", DynWinRTMethodSig().add_out(DynWinRTType.u32_type())
    )

    unbound_get_u32 = DynWinRTMethodSig().add_out(DynWinRTType.u32_type())._bind_slot(6)
    unbound_get_i32 = DynWinRTMethodSig().add_out(DynWinRTType.i32_type())._bind_slot(6)
    unbound_get_str = DynWinRTMethodSig().add_out(DynWinRTType.hstring())._bind_slot(6)
    unbound_get_bool = DynWinRTMethodSig().add_out(DynWinRTType.bool_type())._bind_slot(6)
    unbound_get_f64 = DynWinRTMethodSig().add_out(DynWinRTType.f64_type())._bind_slot(6)
    unbound_get_obj = DynWinRTMethodSig().add_out(DynWinRTType.object())._bind_slot(6)
    unbound_set_i32 = DynWinRTMethodSig().add_in(DynWinRTType.i32_type())._bind_slot(6)
    unbound_set_str = DynWinRTMethodSig().add_in(DynWinRTType.hstring())._bind_slot(6)
    unbound_set_obj = DynWinRTMethodSig().add_in(DynWinRTType.object())._bind_slot(6)
    unbound_inv_str = (
        DynWinRTMethodSig()
        .add_in(DynWinRTType.hstring())
        .add_out(DynWinRTType.object())
        ._bind_slot(6)
    )
    unbound_inv_2str = (
        DynWinRTMethodSig()
        .add_in(DynWinRTType.hstring())
        .add_in(DynWinRTType.hstring())
        .add_out(DynWinRTType.object())
        ._bind_slot(6)
    )
    unbound_inv_str_str = (
        DynWinRTMethodSig()
        .add_in(DynWinRTType.hstring())
        .add_out(DynWinRTType.hstring())
        ._bind_slot(6)
    )
    unbound_inv_i32 = (
        DynWinRTMethodSig()
        .add_in(DynWinRTType.i32_type())
        .add_out(DynWinRTType.object())
        ._bind_slot(6)
    )
    unbound_inv_obj = (
        DynWinRTMethodSig()
        .add_in(DynWinRTType.object())
        .add_out(DynWinRTType.object())
        ._bind_slot(6)
    )
    unbound_inv_obj_bool = (
        DynWinRTMethodSig()
        .add_in(DynWinRTType.object())
        .add_out(DynWinRTType.bool_type())
        ._bind_slot(6)
    )

    with RoApartment(), projected_lifetime_scope():
        factory = DynWinRTValue._cached_activation_factory(
            "Windows.Storage.StorageFile", iid_storage_statics
        )
        op = statics.method(6).invoke_hstring(factory, str(tmp_path / "missing.txt"))
        released_arg = DynWinRTValue.from_i32(1)
        released_arg.release()
        try:
            for call in (
                lambda: unbound_get_u32.get_u32(op),
                lambda: unbound_get_i32.get_i32(op),
                lambda: unbound_get_str.get_string(op),
                lambda: unbound_get_bool.get_bool(op),
                lambda: unbound_get_f64.get_f64(op),
                lambda: unbound_get_obj.get_obj(op),
                lambda: unbound_set_i32.set_i32(op, 1),
                lambda: unbound_set_str.set_hstring(op, "x"),
                lambda: unbound_set_obj.set_obj(op, released_arg),
                lambda: unbound_inv_str.invoke_hstring(op, "x"),
                lambda: unbound_inv_2str.invoke_2_hstring(op, "x", "y"),
                lambda: unbound_inv_str_str.invoke_hstring_to_str(op, "x"),
                lambda: unbound_inv_i32.invoke_i32(op, 1),
                lambda: unbound_inv_obj.invoke_obj(op, released_arg),
                lambda: unbound_inv_obj_bool.invoke_obj_to_bool(op, released_arg),
            ):
                with pytest.raises(TypeError, match="unbound MethodHandle"):
                    call()

            # Explicit IID via get_*_on_iid and bound interface handles remain valid.
            op_id_on_iid = unbound_get_u32.get_u32_on_iid(op, iid_async_info)
            op_id_bound = bound_async_info.method(6).get_u32(op)
            assert op_id_on_iid == op_id_bound
        finally:
            op.cancel()
            op.wait_terminal(5.0)


# ======================================================================
# 4. Apartment-scoped activation factory cache lifecycle
# ======================================================================


def test_cached_activation_factory_survives_sta_cycles_and_release_isolation():
    errors: list[BaseException] = []

    def worker() -> None:
        try:
            for _cycle in range(5):
                with RoApartment(RO_INIT_SINGLETHREADED):
                    f1 = DynWinRTValue._cached_activation_factory(
                        "Windows.Foundation.Uri", IID_IURI_FACTORY
                    )
                    f2 = DynWinRTValue._cached_activation_factory(
                        "Windows.Foundation.Uri", IID_IURI_FACTORY
                    )
                    assert f1.identity_raw() == f2.identity_raw()
                    # Releasing caller's handle must not invalidate cache or f2.
                    f1.release()
                    assert not f2.is_released()
                    f3 = DynWinRTValue._cached_activation_factory(
                        "Windows.Foundation.Uri", IID_IURI_FACTORY
                    )
                    assert f3.identity_raw() == f2.identity_raw()
                    # Nested STA apartment shares cache and leaves cleanly.
                    with RoApartment(RO_INIT_SINGLETHREADED):
                        f4 = DynWinRTValue._cached_activation_factory(
                            "Windows.Foundation.Uri", IID_IURI_FACTORY
                        )
                        assert f4.identity_raw() == f2.identity_raw()
                        f4.release()
                    f3.release()
                    f2.release()
        except BaseException as exc:  # noqa: BLE001
            errors.append(exc)

    threads = [threading.Thread(target=worker) for _ in range(4)]
    for t in threads:
        t.start()
    for t in threads:
        t.join(timeout=30)
        assert not t.is_alive()
    assert not errors, errors


def test_cached_activation_factory_does_not_cache_failures_and_tears_down_cleanly():
    out = _run_subprocess(
        """
        import dynwinrt as dw

        iid_fac = dw.WinGUID.parse("44a9796f-723e-4fdf-a218-033e75b0c084")
        bogus_iid = dw.WinGUID.parse("11111111-2222-3333-4444-555555555555")

        # Invalid class / invalid IID must fail and not poison cache.
        for cls_name, iid in [("No.Such.Class.P5", iid_fac), ("Windows.Foundation.Uri", bogus_iid)]:
            try:
                dw.DynWinRTValue._cached_activation_factory(cls_name, iid)
            except OSError:
                pass
            else:
                raise AssertionError("expected OSError for invalid factory lookup")

        # Implicit MTA cache populate + clean process exit (atexit clears cache).
        f = dw.DynWinRTValue._cached_activation_factory("Windows.Foundation.Uri", iid_fac)
        assert not f.is_null()
        f.release()
        print("OK")
        """
    )
    assert out.strip() == "OK"


# ======================================================================
# 5. Rust weakref tracking compaction + fused _dynwinrt_projected_from_native_exact
# ======================================================================


def test_rust_weakref_scope_tracking_compacts_temporaries_and_drains_live():
    with RoApartment(), projected_lifetime_scope() as scope:
        refs = []
        for _ in range(250):
            temp = DynWinRTValue._cached_activation_factory(
                "Windows.Foundation.Uri", IID_IURI_FACTORY
            )
            refs.append(weakref.ref(temp))
            del temp
        gc.collect()
        assert all(r() is None for r in refs)
        assert not scope._native_refs

        kept = DynWinRTValue._cached_activation_factory(
            "Windows.Foundation.Uri", IID_IURI_FACTORY
        )
        assert id(kept) in scope._native_refs
    assert kept.is_released()
    assert not scope._native_refs


def test_weak_registry_reregistration_preserves_lifo_order_in_scope_and_apartment():
    from dynwinrt.dynwinrt import _dynwinrt_track_native

    class _Tracked:
        def __init__(self, label: str, log: list[str]) -> None:
            self.label = label
            self.log = log

        def release(self) -> None:
            self.log.append(self.label)

    # ProjectedLifetimeScope: A, B, A -> reverse drain must be B, A.
    scope_log: list[str] = []
    a = _Tracked("A", scope_log)
    b = _Tracked("B", scope_log)
    with projected_lifetime_scope() as scope:
        scope.track_native(a)
        scope.track_native(b)
        scope.track_native(a)
    assert scope_log == ["B", "A"]

    # RoApartment: A, B, A -> reverse drain must be B, A.
    apt_log: list[str] = []
    errors: list[BaseException] = []

    def worker() -> None:
        try:
            a2 = _Tracked("A", apt_log)
            b2 = _Tracked("B", apt_log)
            with RoApartment(RO_INIT_SINGLETHREADED):
                _dynwinrt_track_native(a2)
                _dynwinrt_track_native(b2)
                _dynwinrt_track_native(a2)
        except BaseException as exc:  # noqa: BLE001
            errors.append(exc)

    t = threading.Thread(target=worker)
    t.start()
    t.join(timeout=15)
    assert not t.is_alive() and not errors, errors
    assert apt_log == ["B", "A"]


def test_weak_registry_failed_retry_reentrant_insert_and_linear_5000_drain():
    from dynwinrt.dynwinrt import _dynwinrt_track_native

    # 1. Failed release retry + reentrant insert during drain.
    events: list[str] = []
    spawned: list[object] = []

    class _FlakyOwner:
        def __init__(self) -> None:
            self.attempts = 0

        def release(self) -> None:
            self.attempts += 1
            if self.attempts == 1:
                events.append("flaky-fail")
                raise RuntimeError("transient release error")
            events.append("flaky-ok")

    class _SpawningOwner:
        def release(self) -> None:
            events.append("spawner")
            child = _ChildOwner()
            spawned.append(child)
            _dynwinrt_track_native(child)

    class _ChildOwner:
        def release(self) -> None:
            events.append("child")

    errors: list[BaseException] = []

    def worker() -> None:
        try:
            apt = RoApartment(RO_INIT_SINGLETHREADED)
            apt.__enter__()
            flaky = _FlakyOwner()
            spawner = _SpawningOwner()
            _dynwinrt_track_native(flaky)
            _dynwinrt_track_native(spawner)
            with pytest.raises(RuntimeError, match="transient release error"):
                apt.close()
            # spawner released & removed, flaky failed & remained, child spawned & queued.
            apt.close()
        except BaseException as exc:  # noqa: BLE001
            errors.append(exc)

    t = threading.Thread(target=worker)
    t.start()
    t.join(timeout=15)
    assert not t.is_alive() and not errors, errors
    assert events == ["spawner", "flaky-fail", "child", "flaky-ok"]

    # 2. Linear O(N) drain for 5,000 owners in both scope and apartment.
    order: list[int] = []

    class _IndexedOwner:
        def __init__(self, idx: int) -> None:
            self.idx = idx

        def release(self) -> None:
            order.append(self.idx)

    count = 5000
    owners = [_IndexedOwner(i) for i in range(count)]
    with projected_lifetime_scope() as scope:
        for owner in owners:
            scope.track_native(owner)
    assert len(order) == count
    assert order[0] == count - 1 and order[-1] == 0
    assert order == list(reversed(range(count)))

    apt_order: list[int] = []

    class _AptIndexedOwner:
        def __init__(self, idx: int) -> None:
            self.idx = idx

        def release(self) -> None:
            apt_order.append(self.idx)

    apt_errors: list[BaseException] = []

    def apt_worker() -> None:
        try:
            apt_owners = [_AptIndexedOwner(i) for i in range(count)]
            with RoApartment(RO_INIT_SINGLETHREADED):
                for owner in apt_owners:
                    _dynwinrt_track_native(owner)
        except BaseException as exc:  # noqa: BLE001
            apt_errors.append(exc)

    t2 = threading.Thread(target=apt_worker)
    t2.start()
    t2.join(timeout=15)
    assert not t2.is_alive() and not apt_errors, apt_errors
    assert apt_order == list(reversed(range(count)))


def test_release_projected_snapshots_distinct_owners_before_reverse_release():
    calls = []
    first = SimpleNamespace(release=lambda: calls.append("first"))
    second = SimpleNamespace(release=lambda: calls.append("second"))

    def release_owner():
        wrapper._obj = wrapper._collection_obj = None
        calls.append("owner")

    wrapper = SimpleNamespace(
        _obj=first,
        _collection_obj=second,
        _observable_obj=first,
        _element_factory_implementation=SimpleNamespace(
            release=lambda: pytest.fail("must prefer owner release"),
            _release_apartment_owner=release_owner,
        ),
        release=lambda: pytest.fail("must not release the wrapper too"),
    )
    dw.release_projected(value=wrapper)
    assert calls == ["owner", "second", "first"]


def test_release_projected_propagates_lookup_and_release_errors():
    calls = []

    class Wrapper:
        _obj = SimpleNamespace(release=lambda: calls.append("released"))

        @property
        def _observable_obj(self):
            raise ValueError("lookup")

    with pytest.raises(ValueError, match="lookup"):
        dw.release_projected(Wrapper())

    def fail():
        raise RuntimeError("release failed")

    wrapper = SimpleNamespace(
        _obj=Wrapper._obj, _observable_obj=SimpleNamespace(release=fail)
    )
    with pytest.raises(RuntimeError, match="release failed"):
        dw.release_projected(wrapper)
    assert not calls
    with pytest.raises(
        TypeError, match=r"^release_projected requires a generated projected wrapper\.$"
    ):
        dw.release_projected(SimpleNamespace(_obj=None, release=False))


@pytest.mark.parametrize("wrapped", [False, True])
def test_release_projected_native_owners_are_idempotent(wrapped):
    value = DynWinRTValue.from_i32(42)
    array = DynWinRTArray.from_string_values(["item"])
    struct = DynWinRTStruct.create(
        DynWinRTType.struct_type("Tests.ReleaseStruct", [DynWinRTType.i32_type()])
    )
    targets = (
        [SimpleNamespace(_obj=value, _collection_obj=array, _observable_obj=struct)]
        if wrapped else [value, array, struct]
    )
    for target in targets:
        dw.release_projected(target)
        dw.release_projected(target)
    assert value.is_released() and array.is_released() and struct.is_released()


def test_projected_from_native_exact_wraps_caches_tracks_and_fails_closed():
    uri_fac_t = DynWinRTType.register_interface(
        "IP5ExactUriFactory", IID_IURI_FACTORY
    ).add_method(
        "CreateUri",
        DynWinRTMethodSig()
        .add_in(DynWinRTType.hstring())
        .add_out(DynWinRTType.object()),
    )

    class _ExactUri:
        _dynwinrt_full_name = "Windows.Foundation.Uri"

    with RoApartment(), projected_lifetime_scope() as scope:
        fac = DynWinRTValue._cached_activation_factory(
            "Windows.Foundation.Uri", IID_IURI_FACTORY
        )
        raw1 = uri_fac_t.method(6).invoke_hstring(fac, "https://example.com/exact")
        views = []

        class _RejectView:
            def __setattr__(self, name, value):
                if name == "_collection_obj":
                    views.append(value)
                    raise ValueError("rejected view")
                super().__setattr__(name, value)

        with pytest.raises(ValueError, match="rejected view"):
            _dynwinrt_projected_from_native_exact(_RejectView, raw1, collection_iid=IID_IURI)
        assert views[0].is_released() and not raw1.is_released()

        w1 = _dynwinrt_projected_from_native_exact(_ExactUri, raw1, closable=True)
        assert isinstance(w1, _ExactUri)
        assert w1._obj is raw1
        assert w1._closed is False
        assert w1._dynwinrt_native_ready is True
        # Promoted from _native_refs to _registry.
        assert id(raw1) not in scope._native_refs
        assert id(raw1) in scope._registry

        # Second handle to the same COM object hits identity cache and releases redundant handle.
        raw2 = raw1.cast(IID_IURI)
        w2 = _dynwinrt_projected_from_native_exact(_ExactUri, raw2)
        assert w2 is w1
        assert raw2.is_released()
        assert not raw1.is_released()

        cached = weakref.ref(w1)
        del w1, w2
        gc.collect()
        assert cached() is None
        replacement = _dynwinrt_projected_from_native_exact(_ExactUri, raw1)
        assert replacement._obj is raw1
        assert _dynwinrt_projected_from_native_exact(_ExactUri, raw1) is replacement
        assert not raw1.is_released()

        # Fail closed on null, scalar, and released values.
        with pytest.raises(RuntimeError):
            _dynwinrt_projected_from_native_exact(_ExactUri, DynWinRTValue.null_value())
        with pytest.raises(RuntimeError):
            _dynwinrt_projected_from_native_exact(_ExactUri, DynWinRTValue.from_i32(7))
        with pytest.raises(RuntimeError):
            _dynwinrt_projected_from_native_exact(_ExactUri, raw2)

    assert raw1.is_released()
    assert not scope._native_refs


def test_p5_typing_stubs_pass_strict_mypy_and_pyright(tmp_path):
    positive = tmp_path / "positive.py"
    positive.write_text(
        textwrap.dedent(
            """
            from dynwinrt import DynWinRTMethodHandle, DynWinRTValue, WinGUID

            def use_fast_paths(
                m: DynWinRTMethodHandle,
                obj: DynWinRTValue,
                iid: WinGUID,
            ) -> None:
                _s: str = m.get_string(obj)
                _i32: int = m.get_i32(obj)
                _u32: int = m.get_u32(obj)
                _i64: int = m.get_i64(obj)
                _u64: int = m.get_u64(obj)
                _f32: float = m.get_f32(obj)
                _f64: float = m.get_f64(obj)
                _b: bool = m.get_bool(obj)
                _o: DynWinRTValue = m.get_obj(obj)
                _maybe: DynWinRTValue | None = m.get_obj_or_none(obj)

                _s2: str = m.get_string_on_iid(obj, iid)
                _i32_2: int = m.get_i32_on_iid(obj, iid)
                _u32_2: int = m.get_u32_on_iid(obj, iid)
                _b2: bool = m.get_bool_on_iid(obj, iid)
                _f64_2: float = m.get_f64_on_iid(obj, iid)
                _o2: DynWinRTValue = m.get_obj_on_iid(obj, iid)

                m.set_hstring(obj, "abc")
                m.set_bool(obj, True)
                m.set_i32(obj, -1)
                m.set_u32(obj, 1)
                m.set_i64(obj, -2)
                m.set_u64(obj, 2)
                m.set_f32(obj, 1.5)
                m.set_f64(obj, 2.5)
                m.set_obj(obj, obj)

                _v1: DynWinRTValue = m.invoke_hstring(obj, "a")
                _v2: DynWinRTValue = m.invoke_2_hstring(obj, "a", "b")
                _s3: str = m.invoke_hstring_to_str(obj, "a")
                _v3: DynWinRTValue = m.invoke_i32(obj, 1)
                _v4: DynWinRTValue = m.invoke_u32(obj, 2)
                _v5: DynWinRTValue = m.invoke_f64(obj, 3.0)
                _v6: DynWinRTValue = m.invoke_bool(obj, False)
                _v7: DynWinRTValue = m.invoke_obj(obj, obj)
                _b3: bool = m.invoke_obj_to_bool(obj, obj)
                _fac: DynWinRTValue = DynWinRTValue._cached_activation_factory("Windows.Foundation.Uri", iid)
                bound = m.bind_factory("Windows.Foundation.Uri", iid)
                _maybe_bound: DynWinRTValue | None = bound.get_obj_or_none()
                _raw: DynWinRTValue = bound.invoke_hstring("https://example.com")
                _text: str = bound.invoke_hstring_to_str("a b")
            """
        ),
        encoding="utf-8",
    )
    negative = tmp_path / "negative.py"
    negative.write_text(
        textwrap.dedent(
            """
            from dynwinrt import DynWinRTMethodHandle, DynWinRTValue, WinGUID

            def bad_calls(m: DynWinRTMethodHandle, obj: DynWinRTValue, iid: WinGUID) -> None:
                m.set_hstring(obj, 123)
                m.get_string_on_iid(obj, "not-a-guid")
                m.invoke_2_hstring(obj, "only-one")
                m.bind_factory("Windows.Foundation.Uri", iid).get_obj(obj)
                _required: DynWinRTValue = m.get_obj_or_none(obj)
                _required_bound: DynWinRTValue = m.bind_factory("Windows.Foundation.Uri", iid).get_obj_or_none()
                DynWinRTValue._cached_activation_factory("Windows.Foundation.Uri", "not-a-guid")
            """
        ),
        encoding="utf-8",
    )

    pos_mypy = subprocess.run(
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
    assert pos_mypy.returncode == 0, pos_mypy.stdout + pos_mypy.stderr

    neg_mypy = subprocess.run(
        [
            sys.executable,
            "-m",
            "mypy",
            "--strict",
            "--no-incremental",
            "--cache-dir",
            str(tmp_path / "mypy-cache"),
            str(negative),
        ],
        capture_output=True,
        text=True,
        timeout=60,
    )
    assert neg_mypy.returncode == 1, neg_mypy.stdout + neg_mypy.stderr
    assert neg_mypy.stdout.count("error:") == 7, neg_mypy.stdout

    pyright_bin = Path(sys.executable).with_name("pyright.exe")
    pyright_cmd = str(pyright_bin) if pyright_bin.is_file() else shutil.which("pyright")
    if pyright_cmd:
        pos_pyright = subprocess.run(
            [pyright_cmd, "--pythonpath", sys.executable, str(positive)],
            capture_output=True,
            text=True,
            timeout=60,
        )
        assert pos_pyright.returncode == 0, pos_pyright.stdout + pos_pyright.stderr

        neg_pyright = subprocess.run(
            [pyright_cmd, "--pythonpath", sys.executable, str(negative)],
            capture_output=True,
            text=True,
            timeout=60,
        )
        assert neg_pyright.returncode == 1, neg_pyright.stdout + neg_pyright.stderr
        assert "7 errors" in neg_pyright.stdout, neg_pyright.stdout
