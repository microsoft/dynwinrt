# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Isolated regressions for zero-boilerplate lazy implicit MTA and optional scopes."""

import subprocess
import sys
import textwrap


def _run_child(script: str, *args: str, timeout: int = 45) -> str:
    result = subprocess.run(
        [sys.executable, "-B", "-X", "faulthandler", "-c", textwrap.dedent(script), *args],
        capture_output=True,
        text=True,
        timeout=timeout,
        check=False,
    )
    assert result.returncode == 0, (
        f"child exited 0x{result.returncode & 0xFFFFFFFF:08X}\n"
        f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}"
    )
    return result.stdout


def test_passive_import_and_zero_boilerplate_winrt():
    output = _run_child(r"""
        import ctypes
        import threading
        import weakref
        from dynwinrt import (
            DynWinRTMethodSig,
            DynWinRTType,
            DynWinRTValue,
            WinGUID,
            get_runtime_diagnostics,
            to_winrt_object,
            unbox_object,
        )
        from dynwinrt.dynwinrt import _managed_apartment_depth

        combase = ctypes.WinDLL("combase")
        combase.CoGetApartmentType.argtypes = [
            ctypes.POINTER(ctypes.c_int),
            ctypes.POINTER(ctypes.c_int),
        ]
        combase.CoGetApartmentType.restype = ctypes.c_long

        def apartment():
            apt, qual = ctypes.c_int(-1), ctypes.c_int(-1)
            hr = combase.CoGetApartmentType(ctypes.byref(apt), ctypes.byref(qual))
            return hr, apt.value, qual.value

        # Importing dynwinrt must stay passive.
        assert apartment()[0] == -2147221008  # CO_E_NOTINITIALIZED
        snapshot = get_runtime_diagnostics()
        assert all(type(n) is int and n == 0 for group in snapshot for n in group)
        assert get_runtime_diagnostics() == snapshot
        assert apartment()[0] == -2147221008
        assert _managed_apartment_depth() == 0

        iid_factory = WinGUID.parse("44A9796F-723E-4FDF-A218-033E75B0C084")
        iid_uri = WinGUID.parse("9E365E57-48B2-4160-956F-C7385120BBFC")
        factory_t = DynWinRTType.register_interface("ZeroBoilerplateUriFactory", iid_factory).add_method(
            "CreateUri",
            DynWinRTMethodSig().add_in(DynWinRTType.hstring()).add_out(DynWinRTType.object()),
        )
        uri_t = DynWinRTType.register_interface("ZeroBoilerplateUri", iid_uri).add_method(
            "get_AbsoluteUri", DynWinRTMethodSig().add_out(DynWinRTType.hstring())
        )

        factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri").cast(iid_factory)
        assert apartment() == (0, 1, 1)  # APTTYPE_MTA, APTTYPEQUALIFIER_IMPLICIT_MTA
        assert _managed_apartment_depth() == 0

        uri = factory_t.method(6).invoke(factory, [DynWinRTValue.from_hstring("https://example.com/ok")]).cast(iid_uri)
        assert uri_t.method(6).get_string(uri) == "https://example.com/ok"

        # Without projected_lifetime_scope(), CPython refcounting frees objects immediately.
        weak_uri = weakref.ref(uri)
        del uri
        assert weak_uri() is None

        buf = DynWinRTValue.from_bytes(b"zero-boilerplate")
        assert buf.to_bytes() == b"zero-boilerplate"
        assert unbox_object(to_winrt_object(123)) == 123

        worker_result = []

        def worker():
            w_factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri").cast(iid_factory)
            w_uri = factory_t.method(6).invoke(
                w_factory, [DynWinRTValue.from_hstring("https://example.com/worker")]
            ).cast(iid_uri)
            worker_result.append(uri_t.method(6).get_string(w_uri))

        thread = threading.Thread(target=worker)
        thread.start()
        thread.join(timeout=15)
        assert not thread.is_alive()
        assert worker_result == ["https://example.com/worker"]
        print("zero-boilerplate-ok", flush=True)
    """)
    assert "zero-boilerplate-ok" in output


def test_implicit_mta_allows_same_thread_sta_without_releasing_prior_agile_values():
    output = _run_child(r"""
        import ctypes
        from dynwinrt import (
            DynWinRTMethodSig,
            DynWinRTType,
            DynWinRTValue,
            RO_INIT_SINGLETHREADED,
            RoApartment,
            WinGUID,
        )

        combase = ctypes.WinDLL("combase")
        combase.CoGetApartmentType.argtypes = [
            ctypes.POINTER(ctypes.c_int),
            ctypes.POINTER(ctypes.c_int),
        ]
        combase.CoGetApartmentType.restype = ctypes.c_long

        def apartment():
            apt, qual = ctypes.c_int(-1), ctypes.c_int(-1)
            hr = combase.CoGetApartmentType(ctypes.byref(apt), ctypes.byref(qual))
            return hr, apt.value, qual.value

        iid_factory = WinGUID.parse("44A9796F-723E-4FDF-A218-033E75B0C084")
        iid_uri = WinGUID.parse("9E365E57-48B2-4160-956F-C7385120BBFC")
        factory_t = DynWinRTType.register_interface("StaTransitionUriFactory", iid_factory).add_method(
            "CreateUri",
            DynWinRTMethodSig().add_in(DynWinRTType.hstring()).add_out(DynWinRTType.object()),
        )
        uri_t = DynWinRTType.register_interface("StaTransitionUri", iid_uri).add_method(
            "get_AbsoluteUri", DynWinRTMethodSig().add_out(DynWinRTType.hstring())
        )

        factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri").cast(iid_factory)
        uri_before = factory_t.method(6).invoke(
            factory, [DynWinRTValue.from_hstring("https://example.com/before")]
        ).cast(iid_uri)
        assert apartment() == (0, 1, 1)

        with RoApartment(RO_INIT_SINGLETHREADED):
            hr, apt, _ = apartment()
            assert hr == 0 and apt in (0, 3), (hr, apt)
            assert uri_t.method(6).get_string(uri_before) == "https://example.com/before"
            uri_inside = factory_t.method(6).invoke(
                factory, [DynWinRTValue.from_hstring("https://example.com/inside")]
            ).cast(iid_uri)
            assert uri_t.method(6).get_string(uri_inside) == "https://example.com/inside"

        # Objects created inside RoApartment are drained; prior implicit-MTA agile objects remain live.
        assert uri_inside.is_released()
        assert not uri_before.is_released()
        assert apartment() == (0, 1, 1)
        assert uri_t.method(6).get_string(uri_before) == "https://example.com/before"
        print("sta-transition-ok", flush=True)
    """)
    assert "sta-transition-ok" in output


def test_explicit_mta_exit_preserves_worker_implicit_mta():
    output = _run_child(r"""
        import threading
        from dynwinrt import (
            DynWinRTValue,
            RO_INIT_MULTITHREADED,
            RO_INIT_SINGLETHREADED,
            RoApartment,
        )

        ready = threading.Event()
        proceed = threading.Event()
        errors = []

        def worker():
            try:
                first = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
                assert not first.is_null()
                ready.set()
                assert proceed.wait(10)
                second = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
                assert not second.is_null()
                assert first.identity_raw() != 0
            except BaseException as error:
                errors.append(error)
                ready.set()

        with RoApartment(RO_INIT_MULTITHREADED):
            thread = threading.Thread(target=worker)
            thread.start()
            assert ready.wait(10)
            assert not errors, errors

        # Main thread can still enter STA after leaving explicit MTA.
        with RoApartment(RO_INIT_SINGLETHREADED):
            pass

        proceed.set()
        thread.join(timeout=15)
        assert not thread.is_alive()
        assert not errors, errors
        print("mixed-mta-ok", flush=True)
    """)
    assert "mixed-mta-ok" in output


def test_zero_boilerplate_asyncio_and_unawaited_exit_do_not_crash(tmp_path):
    sample_file = tmp_path / "hello.txt"
    sample_file.write_text("implicit-mta-async", encoding="utf-8")
    output = _run_child(r"""
        import asyncio
        import sys
        from dynwinrt import DynWinRTMethodSig, DynWinRTType, DynWinRTValue, WinGUID
        from dynwinrt.dynwinrt import _DynWinRTAsync

        file_path = sys.argv[1]
        storage_iid = WinGUID.parse("FA3F6186-4214-428C-A64C-14C9AC7315EA")
        statics_iid = WinGUID.parse("5984C710-DAF2-43C8-8BB4-A4D3EACFD03F")
        storage_type = DynWinRTType.runtime_class(
            "Windows.Storage.StorageFile",
            DynWinRTType.interface(storage_iid),
        )
        statics = DynWinRTType.register_interface(
            "IStorageFileStaticsImplicitMta", statics_iid
        ).add_method(
            "GetFileFromPathAsync",
            DynWinRTMethodSig()
            .add_in(DynWinRTType.hstring())
            .add_out(DynWinRTType.i_async_operation(storage_type)),
        )

        async def main():
            factory = DynWinRTValue.activation_factory("Windows.Storage.StorageFile").cast(statics_iid)
            raw = statics.method(6).invoke(factory, [DynWinRTValue.from_hstring(file_path)])
            result = await _DynWinRTAsync(raw, lambda v: v)
            assert not result.is_null()

        asyncio.run(main())
        print("async-implicit-ok", flush=True)
    """, str(sample_file))
    assert "async-implicit-ok" in output

    # Forgotten in-flight async operation completing around interpreter exit must not hang/crash.
    output_forgotten = _run_child(r"""
        import asyncio
        import http.server
        import threading
        import time
        from dynwinrt import DynWinRTMethodSig, DynWinRTType, DynWinRTValue, WinGUID
        from dynwinrt.dynwinrt import _DynWinRTAsync

        class SlowHandler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                time.sleep(0.15)
                body = b"late"
                self.send_response(200)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                try:
                    self.wfile.write(body)
                except OSError:
                    pass

            def log_message(self, *_args):
                pass

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), SlowHandler)
        port = server.server_address[1]
        threading.Thread(target=server.serve_forever, daemon=True).start()

        u64 = DynWinRTType.u64_type()
        progress_stage = DynWinRTType.enum_type("Windows.Web.Http.HttpProgressStage")
        reference_u64 = DynWinRTType.parameterized(
            WinGUID.parse("61c17706-2d65-11e0-9ae8-d48564015472"),
            [u64],
        )
        http_progress = DynWinRTType.struct_type(
            "Windows.Web.Http.HttpProgress",
            [
                progress_stage,
                u64,
                reference_u64,
                u64,
                reference_u64,
                DynWinRTType.u32_type(),
            ],
        )
        uri_factory_iid = WinGUID.parse("44A9796F-723E-4FDF-A218-033E75B0C084")
        uri_iid = WinGUID.parse("9E365E57-48B2-4160-956F-C7385120BBFC")
        http_iid = WinGUID.parse("7FDA1151-3574-4880-A8BA-E6B1E0061F3D")
        uri_factory_t = DynWinRTType.register_interface("SlowUriFactory", uri_factory_iid).add_method(
            "CreateUri",
            DynWinRTMethodSig().add_in(DynWinRTType.hstring()).add_out(DynWinRTType.object()),
        )
        http_t = DynWinRTType.register_interface("SlowHttpClient", http_iid)
        for name in (
            "DeleteAsync",
            "GetAsync",
            "GetWithOptionAsync",
            "GetBufferAsync",
            "GetInputStreamAsync",
        ):
            http_t = http_t.add_method(name, DynWinRTMethodSig())
        http_t = http_t.add_method(
            "GetStringAsync",
            DynWinRTMethodSig()
            .add_in(DynWinRTType.object())
            .add_out(
                DynWinRTType.i_async_operation_with_progress(
                    DynWinRTType.hstring(),
                    http_progress,
                )
            ),
        )

        uri_factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri").cast(uri_factory_iid)
        uri = uri_factory_t.method(6).invoke(
            uri_factory, [DynWinRTValue.from_hstring(f"http://127.0.0.1:{port}/")]
        ).cast(uri_iid)
        client = DynWinRTValue.activation_factory("Windows.Web.Http.HttpClient").activate().cast(http_iid)
        raw_op = http_t.method_by_name("GetStringAsync").invoke(client, [uri])

        loop = asyncio.new_event_loop()
        asyncio.set_event_loop(loop)
        op = _DynWinRTAsync(raw_op, lambda v: v.to_string())

        async def start_and_abandon():
            # Start awaiting the WinRT async operation, then return without waiting for completion.
            task = asyncio.create_task(op)
            await asyncio.sleep(0.01)
            return task

        _abandoned_task = loop.run_until_complete(start_and_abandon())
        print("forgotten-async-exiting", flush=True)
    """)
    assert "forgotten-async-exiting" in output_forgotten


def test_zero_boilerplate_implementation_clean_exit():
    output = _run_child(r"""
        from dynwinrt import (
            DynWinRTImplementation,
            DynWinRTImplementationMethod,
            DynWinRTInterfacePlan,
            DynWinRTMethodSig,
            DynWinRTType,
            DynWinRTValue,
            WinGUID,
        )

        iid = WinGUID.parse("96369F54-8EB6-48F0-ABCE-C1B211E627C3")
        sig = DynWinRTMethodSig().add_out(DynWinRTType.hstring())
        iface = DynWinRTType.register_interface("ZeroBoilerplateIStringable", iid).add_method("ToString", sig)
        plan = DynWinRTInterfacePlan.create(
            "ZeroBoilerplateIStringable", iface, [DynWinRTImplementationMethod("ToString", 6, sig)]
        )
        owner = DynWinRTImplementation.create(
            [plan], lambda _i, _s, _a: [DynWinRTValue.from_hstring("implicit-impl")]
        )
        view = owner.to_value().cast(iid)
        assert iface.method(6).invoke(view, []).to_string() == "implicit-impl"
        # Intentionally leave owner and view live at module scope until interpreter exit.
        print("implicit-impl-ok", flush=True)
    """)
    assert "implicit-impl-ok" in output


def test_explicit_only_apartment_returns_to_uninitialized():
    output = _run_child(r"""
        import ctypes
        from dynwinrt import (
            DynWinRTArray,
            DynWinRTImplementation,
            DynWinRTImplementationMethod,
            DynWinRTInterfacePlan,
            DynWinRTMethodSig,
            DynWinRTStruct,
            DynWinRTType,
            DynWinRTValue,
            RO_INIT_MULTITHREADED,
            RO_INIT_SINGLETHREADED,
            RoApartment,
            WinGUID,
        )

        combase = ctypes.WinDLL("combase")
        combase.CoGetApartmentType.argtypes = [
            ctypes.POINTER(ctypes.c_int),
            ctypes.POINTER(ctypes.c_int),
        ]
        combase.CoGetApartmentType.restype = ctypes.c_long

        def assert_uninitialized():
            apt, qual = ctypes.c_int(-1), ctypes.c_int(-1)
            assert combase.CoGetApartmentType(ctypes.byref(apt), ctypes.byref(qual)) == -2147221008

        assert_uninitialized()
        i32_t = DynWinRTType.i32_type()
        hstring_t = DynWinRTType.hstring()
        object_t = DynWinRTType.object()
        obj_struct_t = DynWinRTType.struct_type("Tests.ExplicitOnlyObjectStruct", [object_t])
        stringable_iid = WinGUID.parse("96369F54-8EB6-48F0-ABCE-C1B211E627C3")
        to_string_sig = DynWinRTMethodSig().add_out(hstring_t)
        stringable_t = DynWinRTType.register_interface(
            "ExplicitOnlyIStringable", stringable_iid
        ).add_method("ToString", to_string_sig)
        stringable_plan = DynWinRTInterfacePlan.create(
            "ExplicitOnlyIStringable",
            stringable_t,
            [DynWinRTImplementationMethod("ToString", 6, to_string_sig)],
        )
        for model in (RO_INIT_SINGLETHREADED, RO_INIT_MULTITHREADED):
            with RoApartment(model):
                factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
                assert not factory.is_null()
                buf = DynWinRTValue.from_bytes(b"explicit")
                assert buf.to_bytes() == b"explicit"
                vec = DynWinRTValue.create_vector([DynWinRTValue.from_i32(1)], i32_t)
                assert not vec.is_null()
                mapping = DynWinRTValue.create_map(
                    [DynWinRTValue.from_hstring("k")],
                    [DynWinRTValue.from_i32(2)],
                    hstring_t,
                    i32_t,
                )
                assert not mapping.is_null()
                boxed = DynWinRTValue.box_reference(DynWinRTValue.from_i32(3), i32_t)
                assert not boxed.is_null()
                record = DynWinRTStruct.create(obj_struct_t)
                record.set_object(0, boxed)
                empty_arr = DynWinRTArray.from_object_values([], object_t)
                assert len(empty_arr) == 0
                impl_owner = DynWinRTImplementation.create(
                    [stringable_plan],
                    lambda _i, _s, _a: [DynWinRTValue.from_hstring("explicit-impl")],
                )
                impl_view = impl_owner.to_value().cast(stringable_iid)
                assert stringable_t.method(6).get_string(impl_view) == "explicit-impl"
            assert_uninitialized()
        print("explicit-only-uninit-ok", flush=True)
    """)
    assert "explicit-only-uninit-ok" in output


def test_pure_rust_com_producers_before_activation_factory_work_without_apartment_mismatch():
    output = _run_child(r"""
        import ctypes
        from dynwinrt import (
            DynWinRTArray,
            DynWinRTStruct,
            DynWinRTType,
            DynWinRTValue,
        )

        combase = ctypes.WinDLL("combase")
        combase.CoGetApartmentType.argtypes = [
            ctypes.POINTER(ctypes.c_int),
            ctypes.POINTER(ctypes.c_int),
        ]
        combase.CoGetApartmentType.restype = ctypes.c_long

        def apartment():
            apt, qual = ctypes.c_int(-1), ctypes.c_int(-1)
            hr = combase.CoGetApartmentType(ctypes.byref(apt), ctypes.byref(qual))
            return hr, apt.value, qual.value

        # Pure POD structs and scalar arrays must stay passive without initializing COM.
        assert apartment()[0] == -2147221008
        pod_t = DynWinRTType.struct_type("Tests.PassivePod", [DynWinRTType.i32_type()])
        pod = DynWinRTStruct.create(pod_t)
        pod.set_i32(0, 99)
        assert pod.get_i32(0) == 99
        scalar_arr = DynWinRTArray.from_values([DynWinRTValue.from_i32(7)], DynWinRTType.i32_type())
        assert scalar_arr.to_i32_list() == [7]
        assert apartment()[0] == -2147221008

        # Create every pure-Rust WinRT COM producer BEFORE any activation_factory call.
        i32_t = DynWinRTType.i32_type()
        hstring_t = DynWinRTType.hstring()
        object_t = DynWinRTType.object()
        obj_struct_t = DynWinRTType.struct_type("Tests.ImplicitMtaObjStruct", [object_t])

        vec = DynWinRTValue.create_vector([DynWinRTValue.from_i32(1)], i32_t)
        assert apartment() == (0, 1, 1)  # APTTYPE_MTA, APTTYPEQUALIFIER_IMPLICIT_MTA

        mapping = DynWinRTValue.create_map(
            [DynWinRTValue.from_hstring("k")],
            [DynWinRTValue.from_i32(2)],
            hstring_t,
            i32_t,
        )
        boxed = DynWinRTValue.box_reference(DynWinRTValue.from_i32(3), i32_t)
        record = DynWinRTStruct.create(obj_struct_t)
        empty_arr = DynWinRTArray.from_object_values([], object_t)

        # Trigger OS WinRT activation; thread remains in the same implicit MTA.
        factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
        assert not factory.is_null()
        assert apartment() == (0, 1, 1)

        # Non-agile pure-Rust COM objects remain usable, storable into the struct, and releasable.
        record.set_object(0, boxed)
        stored = record.get_object(0)
        assert stored.identity_raw() == boxed.identity_raw()
        stored.release()
        assert vec.identity_raw() != 0
        assert mapping.identity_raw() != 0
        assert len(empty_arr) == 0

        vec.release()
        mapping.release()
        boxed.release()
        record.release()
        empty_arr.release()
        factory.release()
        print("pure-rust-com-producers-ok", flush=True)
    """)
    assert "pure-rust-com-producers-ok" in output

    # Also test each COM-bearing producer individually as the VERY FIRST call in a fresh process.
    for case in ("map", "box_reference", "com_struct", "empty_com_array"):
        case_output = _run_child(r"""
            import ctypes
            import sys
            from dynwinrt import (
                DynWinRTArray,
                DynWinRTStruct,
                DynWinRTType,
                DynWinRTValue,
            )

            case = sys.argv[1]
            combase = ctypes.WinDLL("combase")
            combase.CoGetApartmentType.argtypes = [
                ctypes.POINTER(ctypes.c_int),
                ctypes.POINTER(ctypes.c_int),
            ]
            combase.CoGetApartmentType.restype = ctypes.c_long

            def apartment():
                apt, qual = ctypes.c_int(-1), ctypes.c_int(-1)
                hr = combase.CoGetApartmentType(ctypes.byref(apt), ctypes.byref(qual))
                return hr, apt.value, qual.value

            assert apartment()[0] == -2147221008
            i32_t = DynWinRTType.i32_type()
            hstring_t = DynWinRTType.hstring()
            object_t = DynWinRTType.object()
            obj_struct_t = DynWinRTType.struct_type("Tests.FirstCallObjStruct", [object_t])

            if case == "map":
                obj = DynWinRTValue.create_map(
                    [DynWinRTValue.from_hstring("k")],
                    [DynWinRTValue.from_i32(2)],
                    hstring_t,
                    i32_t,
                )
            elif case == "box_reference":
                obj = DynWinRTValue.box_reference(DynWinRTValue.from_i32(3), i32_t)
            elif case == "com_struct":
                obj = DynWinRTStruct.create(obj_struct_t)
            else:
                obj = DynWinRTArray.from_object_values([], object_t)

            assert apartment() == (0, 1, 1)
            factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
            assert not factory.is_null()
            if case == "com_struct":
                non_agile = DynWinRTValue.box_reference(DynWinRTValue.from_i32(9), i32_t)
                obj.set_object(0, non_agile)
                non_agile.release()
            obj.release()
            factory.release()
            print("first-call-ok", case, flush=True)
        """, case)
        assert f"first-call-ok {case}" in case_output


def test_unclosed_projected_lifetime_scope_releases_active_count_on_drop():
    output = _run_child(r"""
        from contextvars import copy_context
        import gc
        from dynwinrt import get_runtime_diagnostics, projected_lifetime_scope
        from dynwinrt.dynwinrt import _active_projected_scope_count

        assert _active_projected_scope_count() == 0
        with projected_lifetime_scope():
            assert _active_projected_scope_count() == 1
        assert _active_projected_scope_count() == 0

        ctx = copy_context()
        ctx.run(lambda: projected_lifetime_scope().__enter__())
        assert _active_projected_scope_count() == 1
        assert get_runtime_diagnostics().thread.active_projected_scopes == 1
        del ctx
        gc.collect()
        assert _active_projected_scope_count() == 0
        assert get_runtime_diagnostics().thread.active_projected_scopes == 0
        print("scope-del-fallback-ok", flush=True)
    """)
    assert "scope-del-fallback-ok" in output


def test_implementation_before_lazy_winrt_activation_preserves_apartment_ownership():
    output = _run_child(r"""
        import ctypes
        import threading
        from dynwinrt import (
            DynWinRTImplementation,
            DynWinRTImplementationMethod,
            DynWinRTInterfacePlan,
            DynWinRTMethodSig,
            DynWinRTType,
            DynWinRTValue,
            DynWinRtDelegate,
            RO_INIT_SINGLETHREADED,
            RoApartment,
            WinGUID,
        )

        combase = ctypes.WinDLL("combase")
        combase.CoGetApartmentType.argtypes = [
            ctypes.POINTER(ctypes.c_int),
            ctypes.POINTER(ctypes.c_int),
        ]
        combase.CoGetApartmentType.restype = ctypes.c_long

        def apartment():
            apt, qual = ctypes.c_int(-1), ctypes.c_int(-1)
            hr = combase.CoGetApartmentType(ctypes.byref(apt), ctypes.byref(qual))
            return hr, apt.value, qual.value

        assert apartment()[0] == -2147221008  # CO_E_NOTINITIALIZED

        stringable_iid = WinGUID.parse("96369F54-8EB6-48F0-ABCE-C1B211E627C3")
        to_string_sig = DynWinRTMethodSig().add_out(DynWinRTType.hstring())
        stringable_t = DynWinRTType.register_interface(
            "PreActivationIStringable", stringable_iid
        ).add_method("ToString", to_string_sig)
        plan = DynWinRTInterfacePlan.create(
            "PreActivationIStringable",
            stringable_t,
            [DynWinRTImplementationMethod("ToString", 6, to_string_sig)],
        )

        # Invalid creation calls must stay passive and leave COM uninitialized.
        for bad_call in (
            lambda: DynWinRTImplementation.create([], lambda *_a: []),
            lambda: DynWinRTImplementation.create([plan], None),
            lambda: DynWinRTImplementation.create([plan], lambda *_a: [], "bad\x00name"),
        ):
            try:
                bad_call()
            except (OSError, TypeError):
                pass
            else:
                raise AssertionError("expected invalid create() to fail")
        assert apartment()[0] == -2147221008

        # Create a delegate before any WinRT activation (remains agile across lazy activation).
        delegate_iid = WinGUID.parse("A6C4BAC0-51F8-4C57-AC3F-156DD1680C4F")
        delegate_sig = DynWinRTMethodSig().add_in(DynWinRTType.i32_type()).add_out(DynWinRTType.i32_type())
        delegate_owner = DynWinRtDelegate.create_with_signature(
            delegate_iid,
            delegate_sig,
            lambda x: [DynWinRTValue.from_i32(x.to_int() + 1)],
        )
        delegate_val = delegate_owner.to_value()

        # Create a non-agile WinRT implementation BEFORE any WinRT activation.
        owner = DynWinRTImplementation.create(
            [plan],
            lambda _i, _s, _a: [DynWinRTValue.from_hstring("before-and-after")],
        )
        assert apartment() == (0, 1, 1)  # APTTYPE_MTA, APTTYPEQUALIFIER_IMPLICIT_MTA

        raw_obj = owner.to_value()
        view = raw_obj.cast(stringable_iid)
        assert stringable_t.method(6).get_string(view) == "before-and-after"

        # Trigger lazy WinRT activation via Uri factory + CreateUri.
        uri_factory_iid = WinGUID.parse("44A9796F-723E-4FDF-A218-033E75B0C084")
        uri_iid = WinGUID.parse("9E365E57-48B2-4160-956F-C7385120BBFC")
        uri_factory_t = DynWinRTType.register_interface(
            "PreActivationUriFactory", uri_factory_iid
        ).add_method(
            "CreateUri",
            DynWinRTMethodSig().add_in(DynWinRTType.hstring()).add_out(DynWinRTType.object()),
        )
        uri_t = DynWinRTType.register_interface("PreActivationUri", uri_iid).add_method(
            "get_AbsoluteUri", DynWinRTMethodSig().add_out(DynWinRTType.hstring())
        )
        factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri").cast(uri_factory_iid)
        uri = uri_factory_t.method(6).invoke(
            factory, [DynWinRTValue.from_hstring("https://example.org")]
        ).cast(uri_iid)
        assert uri_t.method(6).get_string(uri) == "https://example.org/"
        assert apartment() == (0, 1, 1)

        # Prior implementation view, fresh view, and delegate MUST all keep working.
        assert stringable_t.method(6).get_string(view) == "before-and-after"
        view_after = owner.to_value().cast(stringable_iid)
        assert stringable_t.method(6).get_string(view_after) == "before-and-after"
        del_out = delegate_val.invoke_delegate(delegate_iid, delegate_sig, [DynWinRTValue.from_i32(41)])
        assert len(del_out) == 1 and del_out[0].to_int() == 42

        # Cross-thread enforcement must NOT be weakened.
        worker_errors = []

        def cross_thread():
            try:
                stringable_t.method(6).get_string(view)
            except RuntimeError as err:
                worker_errors.append(str(err))

        t = threading.Thread(target=cross_thread)
        t.start()
        t.join(timeout=15)
        assert not t.is_alive()
        assert len(worker_errors) == 1 and "owning COM apartment thread" in worker_errors[0], worker_errors

        # Cross-apartment enforcement (MTA -> STA on same thread) must NOT be weakened.
        with RoApartment(RO_INIT_SINGLETHREADED):
            try:
                stringable_t.method(6).get_string(view)
            except RuntimeError as err:
                assert "from MTA to STA" in str(err), str(err)
            else:
                raise AssertionError("expected STA call on implicit-MTA implementation to fail")

        # Back in implicit MTA after leaving STA: view is still usable.
        assert stringable_t.method(6).get_string(view) == "before-and-after"

        view_after.release()
        view.release()
        raw_obj.release()
        owner.dispose()
        delegate_val.release()
        delegate_owner.release()
        uri.release()
        factory.release()
        print("impl-before-activation-ok", flush=True)
    """)
    assert "impl-before-activation-ok" in output


def test_implementation_explicit_sta_and_external_uninit_enforcement():
    output = _run_child(r"""
        import ctypes
        import threading
        from dynwinrt import (
            DynWinRTImplementation,
            DynWinRTImplementationMethod,
            DynWinRTInterfacePlan,
            DynWinRTMethodSig,
            DynWinRTType,
            DynWinRTValue,
            RO_INIT_SINGLETHREADED,
            RoApartment,
            WinGUID,
        )

        combase = ctypes.WinDLL("combase")
        combase.CoGetApartmentType.argtypes = [
            ctypes.POINTER(ctypes.c_int),
            ctypes.POINTER(ctypes.c_int),
        ]
        combase.CoGetApartmentType.restype = ctypes.c_long
        ole32 = ctypes.WinDLL("ole32")
        ole32.CoInitializeEx.argtypes = [ctypes.c_void_p, ctypes.c_uint32]
        ole32.CoInitializeEx.restype = ctypes.c_long
        ole32.CoUninitialize.argtypes = []
        ole32.CoUninitialize.restype = None

        def apartment():
            apt, qual = ctypes.c_int(-1), ctypes.c_int(-1)
            hr = combase.CoGetApartmentType(ctypes.byref(apt), ctypes.byref(qual))
            return hr, apt.value, qual.value

        stringable_iid = WinGUID.parse("96369F54-8EB6-48F0-ABCE-C1B211E627C3")
        to_string_sig = DynWinRTMethodSig().add_out(DynWinRTType.hstring())
        stringable_t = DynWinRTType.register_interface(
            "ExplicitStaIStringable", stringable_iid
        ).add_method("ToString", to_string_sig)
        plan = DynWinRTInterfacePlan.create(
            "ExplicitStaIStringable",
            stringable_t,
            [DynWinRTImplementationMethod("ToString", 6, to_string_sig)],
        )

        assert apartment()[0] == -2147221008

        # 1. Explicit STA: ensure_winrt_apartment is a no-op, cross-thread is rejected,
        #    and leaving RoApartment drains objects and returns thread to uninitialized.
        with RoApartment(RO_INIT_SINGLETHREADED):
            hr, apt, _ = apartment()
            assert hr == 0 and apt in (0, 3), (hr, apt)
            sta_owner = DynWinRTImplementation.create(
                [plan],
                lambda _i, _s, _a: [DynWinRTValue.from_hstring("sta-only")],
            )
            hr, apt, _ = apartment()
            assert hr == 0 and apt in (0, 3), (hr, apt)
            sta_view = sta_owner.to_value().cast(stringable_iid)
            assert stringable_t.method(6).get_string(sta_view) == "sta-only"

            # Activation inside STA must not break STA implementation view.
            factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
            assert not factory.is_null()
            assert stringable_t.method(6).get_string(sta_view) == "sta-only"

            worker_errors = []

            def worker():
                try:
                    stringable_t.method(6).get_string(sta_view)
                except RuntimeError as err:
                    worker_errors.append(str(err))

            t = threading.Thread(target=worker)
            t.start()
            t.join(timeout=15)
            assert not t.is_alive()
            assert len(worker_errors) == 1 and "owning COM apartment thread" in worker_errors[0]

        assert sta_view.is_released()
        assert apartment()[0] == -2147221008

        # 2. External CoInitializeEx(STA) -> create -> CoUninitialize() -> to_value():
        #    to_value() must still ensure implicit MTA rather than recording Uninitialized.
        assert ole32.CoInitializeEx(None, 2) == 0  # COINIT_APARTMENTTHREADED
        ext_owner = DynWinRTImplementation.create(
            [plan],
            lambda _i, _s, _a: [DynWinRTValue.from_hstring("after-external-uninit")],
        )
        ole32.CoUninitialize()
        assert apartment()[0] == -2147221008

        ext_view = ext_owner.to_value().cast(stringable_iid)
        assert apartment() == (0, 1, 1)
        assert stringable_t.method(6).get_string(ext_view) == "after-external-uninit"
        uri_factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
        assert not uri_factory.is_null()
        assert stringable_t.method(6).get_string(ext_view) == "after-external-uninit"

        uri_factory.release()
        ext_view.release()
        ext_owner.dispose()
        print("impl-sta-and-uninit-ok", flush=True)
    """)
    assert "impl-sta-and-uninit-ok" in output
