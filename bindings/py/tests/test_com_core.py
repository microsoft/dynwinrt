# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Comprehensive tests for W7-1 Python Classic COM core runtime (`dynwinrt.com`,
`dynwinrt.com.abi`, and `dynwinrt.com.unsafe`) using live stock-Windows COM servers (no mocks)."""

from __future__ import annotations

import ctypes
import gc
import subprocess
import sys
import threading
import uuid
from pathlib import Path
from typing import Any

import pytest

import dynwinrt
from dynwinrt import DynWinRTMethodSig, DynWinRTType, DynWinRTValue, WinGUID
import dynwinrt.com as com
import dynwinrt.com.abi as com_abi
import dynwinrt.com.unsafe as com_unsafe
from dynwinrt.com import (
    CLSCTX_ALL,
    CLSCTX_INPROC_HANDLER,
    CLSCTX_INPROC_SERVER,
    CLSCTX_LOCAL_SERVER,
    CLSCTX_REMOTE_SERVER,
    COINIT_APARTMENTTHREADED,
    COINIT_MULTITHREADED,
    ComApartment,
    from_capsule,
    from_winrt,
    get_error_info,
    initialize_com,
    project_as,
    to_capsule,
    to_winrt,
    uninitialize_com,
)
from dynwinrt.com.abi import (
    DynComInterface,
    DynComMethodHandle,
    DynComMethodSig,
    DynComType,
    DynComValue,
    co_create_instance,
    co_get_class_object,
    co_get_malloc,
    create_error_info,
    projection_iid,
    register_projection,
    set_error_info,
)

# Stock-Windows Classic COM CLSIDs & IIDs
IID_IUNKNOWN = "00000000-0000-0000-C000-000000000046"
IID_ICLASS_FACTORY = "00000001-0000-0000-C000-000000000046"
IID_IMALLOC = "00000002-0000-0000-C000-000000000046"
IID_ICREATE_ERROR_INFO = "22F03340-547D-101B-8E65-08002B2BD119"
IID_IERROR_INFO = "1CF2B120-547D-101B-8E65-08002B2BD119"

CLSID_SHELL_LINK = "00021401-0000-0000-C000-000000000046"
IID_ISHELL_LINK_W = "000214F9-0000-0000-C000-000000000046"

CLSID_TASKBAR_LIST = "56FDF344-FD6D-11D0-958A-006097C9A090"
IID_ITASKBAR_LIST = "56FDF342-FD6D-11D0-958A-006097C9A090"
IID_ITASKBAR_LIST3 = "EA1AFB91-9E28-4B86-90E9-9E9F8A5EEFAF"

IID_IURI_FACTORY = "44A9796F-723E-4FDF-A218-033E75B0C084"
IID_IURI = "9E365E57-48B2-4160-956F-C7385120BBFC"

RPC_E_CHANGED_MODE = -2147417850  # 0x80010106
E_NOINTERFACE = -2147467262  # 0x80004002
REGDB_E_CLASSNOTREG = -2147221164  # 0x80040154
CO_E_NOTINITIALIZED = -2147221008  # 0x800401F0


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
    ptr_size = ctypes.sizeof(ctypes.c_void_p)
    addref_addr = ctypes.c_void_p.from_address(vtable_ptr + 1 * ptr_size).value
    release_addr = ctypes.c_void_p.from_address(vtable_ptr + 2 * ptr_size).value
    assert addref_addr and release_addr
    proto = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)
    addref = proto(addref_addr)
    release = proto(release_addr)
    addref(raw_ptr)
    return int(release(raw_ptr))


def _capsule_raw_ptr(cap: Any, name: bytes = b"dynwinrt.com.IUnknown") -> int:
    get_ptr = ctypes.pythonapi.PyCapsule_GetPointer
    get_ptr.argtypes = [ctypes.py_object, ctypes.c_char_p]
    get_ptr.restype = ctypes.c_void_p
    ptr = get_ptr(cap, name)
    assert ptr
    return int(ptr)


# ======================================================================
# 1. Strict WinRT root isolation & export partitioning
# ======================================================================


def test_winrt_root_has_zero_com_leakage():
    root_all = set(dynwinrt.__all__)
    native_all = set(dynwinrt.dynwinrt.__all__)

    forbidden = {
        "_com",
        "com",
        "ComApartment",
        "COINIT_MULTITHREADED",
        "COINIT_APARTMENTTHREADED",
        "CLSCTX_INPROC_SERVER",
        "CLSCTX_ALL",
        "initialize_com",
        "uninitialize_com",
        "co_create_instance",
        "co_get_class_object",
        "co_get_malloc",
        "create_error_info",
        "get_error_info",
        "get_running_object_table",
        "co_get_object",
        "set_error_info",
        "DynComType",
        "DynComMethodSig",
        "DynComInterface",
        "DynComMethodHandle",
        "DynComValue",
        "to_capsule",
        "from_capsule",
        "from_winrt",
        "to_winrt",
        "register_projection",
        "projection_iid",
    }
    assert root_all.isdisjoint(forbidden)
    assert native_all.isdisjoint(forbidden)
    assert not any(name.startswith(("DynCom", "ComApartment", "COINIT_", "CLSCTX_")) for name in root_all)

    # DynWinRTValue must not grow a COM sidecar surface.
    assert not hasattr(DynWinRTValue, "to_com_value")
    assert not hasattr(DynWinRTValue, "from_com_value")
    assert not hasattr(DynWinRTValue, "bind_com_apartment")

    # Tier 1 Safe surface (`dynwinrt.com`) must exclude ABI and unsafe primitives.
    com_all = set(com.__all__)
    abi_all = set(com_abi.__all__)
    unsafe_all = set(com_unsafe.__all__)

    assert "get_error_info" in com_all
    assert "get_error_info" in abi_all
    assert com.get_error_info is com_abi.get_error_info
    for name in ("get_running_object_table", "co_get_object"):
        assert name in com_all and name in abi_all
        assert getattr(com, name) is getattr(com_abi, name)

    for abi_name in (
        "DynComType",
        "DynComMethodSig",
        "DynComInterface",
        "DynComMethodHandle",
        "DynComValue",
        "co_create_instance",
        "co_get_class_object",
        "co_get_malloc",
        "create_error_info",
        "set_error_info",
        "register_projection",
        "projection_iid",
    ):
        assert abi_name not in com_all
        assert abi_name in abi_all
        assert abi_name not in unsafe_all

    # `dynwinrt.com.abi` must not bloat by re-exporting safe `dynwinrt.com` value types.
    for safe_only_name in (
        "ComApartment",
        "COINIT_MULTITHREADED",
        "CLSCTX_INPROC_SERVER",
        "initialize_com",
        "uninitialize_com",
        "project_as",
        "to_capsule",
        "from_capsule",
        "from_winrt",
        "to_winrt",
    ):
        assert safe_only_name in com_all
        assert safe_only_name not in abi_all
        assert safe_only_name not in unsafe_all

    # `dynwinrt.com.unsafe` holds strictly unsafe primitives only.
    assert unsafe_all == {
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
    assert root_all.isdisjoint(unsafe_all)
    assert native_all.isdisjoint(unsafe_all)
    assert com_all.isdisjoint(unsafe_all)
    assert abi_all.isdisjoint(unsafe_all)
    assert "DynComRawDispatchState" not in unsafe_all

    # `dynwinrt.com` runtime and stub files must never import `dynwinrt.com.unsafe`.
    com_pkg_dir = Path(com.__file__).resolve().parent
    for fname in ("__init__.py", "__init__.pyi"):
        text = (com_pkg_dir / fname).read_text(encoding="utf-8")
        assert "com.unsafe" not in text, f"dynwinrt.com/{fname} must not import dynwinrt.com.unsafe"


def test_com_constants_values():
    assert COINIT_MULTITHREADED == 0x0
    assert COINIT_APARTMENTTHREADED == 0x2
    assert CLSCTX_INPROC_SERVER == 0x1
    assert CLSCTX_INPROC_HANDLER == 0x2
    assert CLSCTX_LOCAL_SERVER == 0x4
    assert CLSCTX_REMOTE_SERVER == 0x10
    assert CLSCTX_ALL == 0x17


# ======================================================================
# 2. ComApartment, initialize_com / uninitialize_com, drain & affinity
# ======================================================================


def test_com_apartment_mta_sta_nested_and_changed_mode():
    def worker() -> None:
        # Default is MTA
        apt_default = ComApartment()
        assert apt_default.apartment_type == COINIT_MULTITHREADED
        assert not apt_default.is_active

        with apt_default as entered:
            assert entered is apt_default
            assert apt_default.is_active
            # Nested MTA succeeds
            with ComApartment(COINIT_MULTITHREADED) as nested:
                assert nested.is_active
                # Conflicting STA inside MTA raises OSError(RPC_E_CHANGED_MODE)
                with pytest.raises(OSError) as exc_info:
                    with ComApartment(COINIT_APARTMENTTHREADED):
                        pass
                assert exc_info.value.winerror == RPC_E_CHANGED_MODE
            assert not nested.is_active
            assert apt_default.is_active

        assert not apt_default.is_active
        # Explicit close() is idempotent
        apt_default.close()
        apt_default.close()

        # After MTA closes on this fresh thread, STA can be entered cleanly
        with ComApartment(COINIT_APARTMENTTHREADED) as sta:
            assert sta.apartment_type == COINIT_APARTMENTTHREADED
            assert sta.is_active
            with pytest.raises(OSError) as exc_info:
                with ComApartment(COINIT_MULTITHREADED):
                    pass
            assert exc_info.value.winerror == RPC_E_CHANGED_MODE
            # Explicit early close inside `with` works and __exit__ is idempotent
            sta.close()
            assert not sta.is_active
        assert not sta.is_active

    _run_in_thread(worker)


def test_com_apartment_drains_owned_values_on_outermost_exit():
    def worker() -> None:
        leaked_ref: list[DynComValue] = []
        with ComApartment(COINIT_APARTMENTTHREADED):
            malloc_outer = co_get_malloc()
            leaked_ref.append(malloc_outer)
            with ComApartment(COINIT_APARTMENTTHREADED):
                malloc_inner = co_get_malloc()
                leaked_ref.append(malloc_inner)
            # Inner nested exit must NOT drain values while outer apartment is still active
            assert not malloc_outer.is_released()
            assert not malloc_inner.is_released()
        # Outermost exit must drain all apartment-owned COM values before CoUninitialize
        assert leaked_ref[0].is_released()
        assert leaked_ref[1].is_released()
        with pytest.raises(RuntimeError, match="released"):
            leaked_ref[0].cast(IID_IUNKNOWN)

    _run_in_thread(worker)


def test_com_apartment_and_value_reject_cross_thread_use():
    def worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED) as apt:
            malloc = co_get_malloc()

            # Closing ComApartment from another thread is rejected
            def bad_close() -> None:
                with pytest.raises(RuntimeError, match="OS thread"):
                    apt.close()

            _run_in_thread(bad_close)
            assert apt.is_active

            # Using or releasing an apartment-bound DynComValue from another thread is rejected
            def bad_use() -> None:
                with ComApartment(COINIT_MULTITHREADED):
                    with pytest.raises(RuntimeError, match="owning COM apartment thread"):
                        malloc.cast(IID_IUNKNOWN)
                    with pytest.raises(RuntimeError, match="owning COM apartment thread"):
                        malloc.release()

            _run_in_thread(bad_use)
            assert not malloc.is_released()
            # Still usable on its owner thread
            unk = malloc.cast(IID_IUNKNOWN)
            unk.release()
            malloc.release()

    _run_in_thread(worker)


def test_initialize_com_and_uninitialize_com_balanced():
    def worker() -> None:
        with pytest.raises(RuntimeError, match="initialize_com"):
            uninitialize_com()

        initialize_com(COINIT_APARTMENTTHREADED)
        val = co_get_malloc()
        assert not val.is_released()
        uninitialize_com()
        assert val.is_released()

        with pytest.raises(RuntimeError, match="initialize_com"):
            uninitialize_com()

    _run_in_thread(worker)


def test_com_apartment_validates_apartment_type_strictly():
    for bad in (True, False, None, "mta", 0.0):
        with pytest.raises(TypeError):
            ComApartment(bad)  # type: ignore[arg-type]
        with pytest.raises(TypeError):
            initialize_com(bad)  # type: ignore[arg-type]

    for bad_int in (1, -1, 3, 0x10, 1 << 80):
        with pytest.raises(ValueError):
            ComApartment(bad_int)
        with pytest.raises(ValueError):
            initialize_com(bad_int)


# ======================================================================
# 3. co_get_malloc() -> IMalloc (direct pointer, usize, i32, void)
# ======================================================================


def test_imalloc_direct_pointer_usize_i32_and_void_conventions():
    def worker() -> None:
        imalloc = (
            DynComInterface.register_iunknown("IMalloc", IID_IMALLOC)
            .add_method_at(
                3,
                "Alloc",
                DynComMethodSig()
                .add_in(DynComType.usize_type())
                .direct(DynComType.data_pointer()),
            )
            .add_method_at(
                5,
                "Free",
                DynComMethodSig()
                .add_in(DynComType.data_pointer())
                .void_return(),
            )
            .add_method_at(
                6,
                "GetSize",
                DynComMethodSig()
                .add_in(DynComType.data_pointer())
                .direct(DynComType.usize_type()),
            )
            .add_method_at(
                7,
                "DidAlloc",
                DynComMethodSig()
                .add_in(DynComType.data_pointer())
                .direct(DynComType.i32()),
            )
            .add_method_at(
                8,
                "HeapMinimize",
                DynComMethodSig().direct(DynComType.void_type()),
            )
        )
        assert imalloc.name == "IMalloc"
        assert imalloc.iid.to_string().upper() == IID_IMALLOC

        m_alloc = imalloc.method(3)
        m_free = imalloc.method(5)
        m_get_size = imalloc.method(6)
        m_did_alloc = imalloc.method(7)
        m_minimize = imalloc.method(8)

        with ComApartment(COINIT_MULTITHREADED):
            with co_get_malloc() as malloc:
                block = m_alloc.invoke(malloc, [DynComValue.from_usize(128)])
                assert block is not None
                ptr_addr = block.to_pointer()
                assert ptr_addr != 0

                did_alloc = m_did_alloc.invoke(malloc, [block])
                assert did_alloc is not None
                assert did_alloc.to_int() == 1

                size = m_get_size.invoke(malloc, [DynComValue.from_data_pointer(ptr_addr)])
                assert size is not None
                assert size.to_int() >= 128

                assert m_free.invoke(malloc, [block]) is None
                assert m_minimize.invoke(malloc) is None
                assert m_minimize.invoke_all(malloc) == []

            assert malloc.is_released()

    _run_in_thread(worker)


# ======================================================================
# 4. create_error_info / set_error_info / get_error_info + IErrorInfo
# ======================================================================


def test_error_info_roundtrip_and_rich_oserror_propagation():
    def worker() -> None:
        icreate = (
            DynComInterface.register_iunknown("ICreateErrorInfo", IID_ICREATE_ERROR_INFO)
            .add_method_at(3, "SetGUID", DynComMethodSig().add_in(DynComType.refguid()))
            .add_method_at(4, "SetSource", DynComMethodSig().add_in(DynComType.pwstr()))
            .add_method_at(5, "SetDescription", DynComMethodSig().add_in(DynComType.pwstr()))
            .add_method_at(7, "SetHelpContext", DynComMethodSig().add_in(DynComType.u32()))
        )
        ierror = (
            DynComInterface.register_iunknown("IErrorInfo", IID_IERROR_INFO)
            .add_method_at(3, "GetGUID", DynComMethodSig().add_out(DynComType.guid()))
            .add_method_at(4, "GetSource", DynComMethodSig().add_out(DynComType.bstr()))
            .add_method_at(5, "GetDescription", DynComMethodSig().add_out(DynComType.bstr()))
            .add_method_at(7, "GetHelpContext", DynComMethodSig().add_out(DynComType.u32()))
        )

        test_guid = uuid.UUID("12345678-9abc-def0-1234-56789abcdef0")
        with ComApartment(COINIT_MULTITHREADED):
            # Ensure clean TLS slot first
            set_error_info(None)
            assert get_error_info() is None

            with create_error_info() as cei:
                icreate.method(3).invoke(cei, [DynComValue.from_refguid(test_guid)])
                icreate.method(4).invoke(cei, [DynComValue.from_pwstr("DynWinRT.TestSource")])
                icreate.method(5).invoke(
                    cei, [DynComValue.from_pwstr("Rich COM error description")]
                )
                icreate.method(7).invoke(cei, [DynComValue.from_u32(77)])

                with cei.query_interface(IID_IERROR_INFO) as ei:
                    set_error_info(ei)

            fetched = get_error_info()
            assert fetched is not None
            # GetErrorInfo clears TLS slot
            assert get_error_info() is None

            with fetched:
                got_guid = ierror.method(3).invoke(fetched)
                got_source = ierror.method(4).invoke(fetched)
                got_desc = ierror.method(5).invoke(fetched)
                got_ctx = ierror.method(7).invoke(fetched)

                assert got_guid is not None
                assert uuid.UUID(got_guid.to_guid().to_string()) == test_guid
                assert got_source is not None and got_source.to_str() == "DynWinRT.TestSource"
                assert (
                    got_desc is not None
                    and got_desc.to_str() == "Rich COM error description"
                )
                assert got_ctx is not None and got_ctx.to_int() == 77

                # Now place IErrorInfo back on TLS and trigger a failing COM call
                # that does not overwrite TLS IErrorInfo (CoCreateInstance with
                # an unregistered CLSID) to verify rich OSError propagation.
                set_error_info(fetched)
                bogus_clsid = "11111111-2222-3333-4444-555555555555"
                with pytest.raises(OSError) as exc_info:
                    co_create_instance(bogus_clsid, IID_IUNKNOWN)
                assert exc_info.value.winerror == REGDB_E_CLASSNOTREG
                info = dynwinrt.inspect_error(exc_info.value)
                assert info.surface == "com" and info.code == "ERR_CLASS_NOT_REGISTERED"
                assert info.hresult == REGDB_E_CLASSNOTREG and info.hresult_hex == "0x80040154"
                assert info.remediation == exc_info.value.dynwinrt_remediation
                assert r"HKCR\CLSID" in info.remediation
                assert all(arch in info.remediation for arch in ("x64", "ARM64", "x86"))
                assert "Windows App SDK" not in info.remediation
                assert "init_winappsdk" not in str(exc_info.value)
                assert str(exc_info.value).count(info.remediation) == 1
                assert "DynWinRT.TestSource" in str(exc_info.value)
                assert "Rich COM error description" in str(exc_info.value)

    _run_in_thread(worker)


def test_unregistered_class_hint_on_detached_com_calls():
    def worker() -> None:
        iface = DynComInterface.register_iunknown(
            "IRegistrationFailure", "72cf502d-863a-4449-adb5-718ece0a9b99"
        ).add_method_at(3, "Fail", DynComMethodSig())
        with (
            ComApartment(COINIT_MULTITHREADED),
            com_abi.create_sink_handle(iface, lambda slot: REGDB_E_CLASSNOTREG) as sink,
            sink.to_value() as receiver,
        ):
            method = iface.method(3)
            for call in (method.invoke, method.invoke_all, method.invoke_void_hr):
                with pytest.raises(OSError) as exc_info:
                    call(receiver)
                info = dynwinrt.inspect_error(exc_info.value)
                assert info.surface == "com" and info.hresult == REGDB_E_CLASSNOTREG
                assert info.remediation and r"HKCR\CLSID" in info.remediation
                assert all(arch in info.remediation for arch in ("x64", "ARM64", "x86"))
                assert str(exc_info.value).count(info.remediation) == 1
                assert "Windows App SDK" not in str(exc_info.value)

    _run_in_thread(worker)


def test_unregistered_winrt_class_keeps_component_guidance():
    with pytest.raises(OSError) as exc_info:
        dynwinrt.DynWinRTValue.activation_factory("DynWinRT.Tests.NonExistentClass")
    info = dynwinrt.inspect_error(exc_info.value)
    assert info.surface == "winrt" and info.hresult == REGDB_E_CLASSNOTREG
    assert "init_winappsdk" in info.remediation
    assert str(exc_info.value).count(info.remediation) == 1
    assert "add_component_dll_directory" in str(exc_info.value)


# ======================================================================
# 5. IShellLinkW, IClassFactory, ITaskbarList3, project_as & WinRT bridge
# ======================================================================


def test_moniker_binding_rejects_truncation_and_reports_native_failure():
    with ComApartment(COINIT_MULTITHREADED):
        with pytest.raises(OSError) as err:
            com.co_get_object(f"clsid:{CLSID_SHELL_LINK}\0suffix", IID_IUNKNOWN)
        assert err.value.winerror == -2147024809  # E_INVALIDARG
        with pytest.raises(OSError) as err:
            com_abi.co_get_object("clsid:not-a-guid", IID_IUNKNOWN)
        assert err.value.winerror < 0


def test_shell_link_class_factory_and_semantic_hresult():
    def worker() -> None:
        ishell_link = (
            DynComInterface.register_iunknown("IShellLinkW", IID_ISHELL_LINK_W)
            .add_method_at(
                6,
                "GetDescription",
                DynComMethodSig()
                .add_in(DynComType.data_pointer())
                .add_in(DynComType.i32()),
            )
            .add_method_at(
                7,
                "SetDescription",
                DynComMethodSig().add_in(DynComType.pwstr()).semantic_hresult(),
            )
            .add_method_at(
                12,
                "GetHotkey",
                DynComMethodSig().add_out(DynComType.u16()).semantic_hresult(),
            )
            .add_method_at(13, "SetHotkey", DynComMethodSig().add_in(DynComType.u16()))
            .add_method_at(14, "GetShowCmd", DynComMethodSig().add_out(DynComType.i32()))
            .add_method_at(15, "SetShowCmd", DynComMethodSig().add_in(DynComType.i32()))
        )
        iclass_factory = DynComInterface.register_iunknown(
            "IClassFactory", IID_ICLASS_FACTORY
        ).add_method_at(
            3,
            "CreateInstance",
            DynComMethodSig()
            .add_nullable_in(DynComType.com_object())
            .add_in(DynComType.refiid())
            .add_out(DynComType.owned_com_pointer()),
        )

        with ComApartment(COINIT_APARTMENTTHREADED):
            # Test co_create_instance accepting str, uuid.UUID, and WinGUID
            with co_create_instance(
                uuid.UUID(CLSID_SHELL_LINK),
                WinGUID.parse(IID_ISHELL_LINK_W),
                CLSCTX_INPROC_SERVER,
            ) as link:
                # semantic_hresult returns HRESULT DynComValue
                hr_val = ishell_link.method(7).invoke(
                    link, [DynComValue.from_pwstr("Hello Classic COM — 你好!")]
                )
                assert hr_val is not None
                assert hr_val.to_hresult() == 0

                buf = DynComValue.alloc_buffer(512)
                ishell_link.method(6).invoke(link, [buf, DynComValue.from_i32(256)])
                assert buf.read_utf16() == "Hello Classic COM — 你好!"

                ishell_link.method(13).invoke(link, [DynComValue.from_u16(0x0241)])
                # Multiple results (semantic HRESULT + out u16): invoke() fails closed,
                # invoke_all() returns both values in order.
                with pytest.raises(RuntimeError, match="invoke_all"):
                    ishell_link.method(12).invoke(link)
                hotkey_res = ishell_link.method(12).invoke_all(link)
                assert len(hotkey_res) == 2
                assert hotkey_res[0].to_hresult() == 0
                assert hotkey_res[1].to_int() == 0x0241

                ishell_link.method(15).invoke(link, [DynComValue.from_i32(3)])
                show_cmd = ishell_link.method(14).invoke(link)
                assert show_cmd is not None and show_cmd.to_int() == 3

                # try_cast returns None on E_NOINTERFACE
                assert link.try_cast("11111111-2222-3333-4444-555555555555") is None

            # Test co_get_class_object + IClassFactory::CreateInstance
            with co_get_class_object(CLSID_SHELL_LINK, IID_ICLASS_FACTORY) as factory:
                created = iclass_factory.method(3).invoke(
                    factory,
                    [
                        DynComValue.null_value(),
                        DynComValue.from_refiid(IID_ISHELL_LINK_W),
                    ],
                )
                assert created is not None and not created.is_null()
                with created:
                    ishell_link.method(15).invoke(created, [DynComValue.from_i32(7)])
                    got = ishell_link.method(14).invoke(created)
                    assert got is not None and got.to_int() == 7

    _run_in_thread(worker)


def test_taskbar_list3_handle_value_and_base_interface():
    def worker() -> None:
        itaskbar3 = (
            DynComInterface.register_iunknown("ITaskbarList3", IID_ITASKBAR_LIST3)
            .add_base_interface(IID_ITASKBAR_LIST)
            .add_method_at(3, "HrInit", DynComMethodSig())
            .add_method_at(
                9,
                "SetProgressValue",
                DynComMethodSig()
                .add_in(DynComType.handle_value())
                .add_in(DynComType.u64())
                .add_in(DynComType.u64())
                .semantic_hresult(),
            )
        )
        with ComApartment(COINIT_APARTMENTTHREADED):
            with co_create_instance(
                CLSID_TASKBAR_LIST, IID_ITASKBAR_LIST3, CLSCTX_INPROC_SERVER
            ) as taskbar:
                # HrInit initializes TaskbarList3; SetProgressValue with HWND=0 exercises
                # handle_value + u64 ABI without requiring a visible top-level window.
                try:
                    itaskbar3.method(3).invoke(taskbar)
                except OSError:
                    # Headless sessions without an Explorer shell taskbar may fail HrInit.
                    return
                # Required handle_value parameter fails closed on NULL HWND=0 before dispatch.
                with pytest.raises(OSError, match="cannot be null"):
                    itaskbar3.method(9).invoke(
                        taskbar,
                        [
                            DynComValue.from_handle(0),
                            DynComValue.from_u64(50),
                            DynComValue.from_u64(100),
                        ],
                    )
                desktop_hwnd = int(ctypes.windll.user32.GetDesktopWindow())
                assert desktop_hwnd != 0
                hr = itaskbar3.method(9).invoke(
                    taskbar,
                    [
                        DynComValue.from_handle(desktop_hwnd),
                        DynComValue.from_u64(50),
                        DynComValue.from_u64(100),
                    ],
                )
                assert hr is not None
                assert isinstance(hr.to_hresult(), int)

    _run_in_thread(worker)


def test_project_as_registry_and_winrt_com_bridge():
    class ProjectedShellLink:
        _obj: DynComValue

    class ProjectedUriCom:
        _obj: DynComValue

    class UnregisteredInterface:
        _obj: DynComValue

    register_projection(ProjectedShellLink, IID_ISHELL_LINK_W)
    register_projection(ProjectedUriCom, uuid.UUID(IID_IURI))
    assert projection_iid(ProjectedShellLink).to_string().upper() == IID_ISHELL_LINK_W

    # Duplicate registration fails closed
    with pytest.raises(TypeError, match="already registered"):
        register_projection(ProjectedShellLink, IID_ISHELL_LINK_W)

    def worker() -> None:
        # IUriRuntimeClass vtable: 6=AbsoluteUri, 7=DisplayUri, 8=Domain,
        # 9=Extension, 10=Fragment, 11=Host.
        iuri_com = DynComInterface.register_iinspectable("IUriRuntimeClass", IID_IURI).add_method_at(
            11, "get_Host", DynComMethodSig().add_out(DynComType.hstring())
        )
        iuri_factory_winrt = DynWinRTType.register_interface(
            "IUriRuntimeClassFactory_ComBridge", WinGUID.parse(IID_IURI_FACTORY)
        ).add_method(
            "CreateUri",
            DynWinRTMethodSig()
            .add_in(DynWinRTType.hstring())
            .add_out(DynWinRTType.object()),
        )
        iuri_winrt = DynWinRTType.register_interface(
            "IUriRuntimeClass_ComBridge", WinGUID.parse(IID_IURI)
        ).add_method(
            "get_AbsoluteUri", DynWinRTMethodSig().add_out(DynWinRTType.hstring())
        )

        with ComApartment(COINIT_MULTITHREADED):
            # 1. project_as from DynComValue and from existing COM wrapper
            raw_link = co_create_instance(CLSID_SHELL_LINK, IID_IUNKNOWN)
            projected = project_as(raw_link, ProjectedShellLink)
            assert isinstance(projected, ProjectedShellLink)
            assert isinstance(projected._obj, DynComValue)
            # Independent +1 reference: releasing source keeps projected live
            raw_link.release()
            assert not projected._obj.is_released()
            projected2 = project_as(projected, ProjectedShellLink)
            projected._obj.release()
            assert not projected2._obj.is_released()
            projected2._obj.release()

            # 2. WinRT -> Classic COM -> WinRT round-trip with Windows.Foundation.Uri
            factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri").cast(
                WinGUID.parse(IID_IURI_FACTORY)
            )
            uri_winrt = iuri_factory_winrt.method(6).invoke(
                factory, [DynWinRTValue.from_hstring("https://example.com/com-bridge")]
            )
            try:
                com_uri = from_winrt(uri_winrt)
                com_uri_iface = com_uri.cast(IID_IURI)
                host_val = iuri_com.method(11).invoke(com_uri_iface)
                assert host_val is not None and host_val.to_str() == "example.com"

                # project_as also accepts DynWinRTValue directly and a wrapper with _obj
                proj_from_winrt = project_as(uri_winrt, ProjectedUriCom)
                host_val2 = iuri_com.method(11).invoke(proj_from_winrt._obj)
                assert host_val2 is not None and host_val2.to_str() == "example.com"

                class FakeWinRtWrapper:
                    def __init__(self, obj: DynWinRTValue) -> None:
                        self._obj = obj

                proj_from_wrapper = project_as(FakeWinRtWrapper(uri_winrt), ProjectedUriCom)
                host_val3 = iuri_com.method(11).invoke(proj_from_wrapper._obj)
                assert host_val3 is not None and host_val3.to_str() == "example.com"

                # Bridge COM -> WinRT back via to_winrt() and DynComValue.to_winrt_value()
                roundtripped_winrt = to_winrt(com_uri_iface)
                assert isinstance(roundtripped_winrt, DynWinRTValue)
                # Releasing COM values leaves the bridged WinRT value alive
                com_uri.release()
                com_uri_iface.release()
                proj_from_winrt._obj.release()
                proj_from_wrapper._obj.release()

                abs_uri = iuri_winrt.method(6).invoke(
                    roundtripped_winrt.cast(WinGUID.parse(IID_IURI)), []
                )
                assert abs_uri.to_string() == "https://example.com/com-bridge"
                roundtripped_winrt.release()
            finally:
                uri_winrt.release()
                factory.release()

            # 3. project_as fail-closed negative checks
            with pytest.raises(TypeError):
                project_as(0x1234, ProjectedShellLink)
            with pytest.raises(TypeError):
                project_as(None, ProjectedShellLink)
            with pytest.raises(TypeError):
                project_as(DynComValue.from_i32(42), ProjectedShellLink)
            with pytest.raises(TypeError):
                project_as(co_get_malloc(), UnregisteredInterface)
            with pytest.raises(TypeError):
                from_winrt(DynWinRTValue.from_i32(7))
            with pytest.raises(TypeError):
                to_winrt(DynComValue.from_i32(7))

    _run_in_thread(worker)


# ======================================================================
# 6. F01 PyCapsule interop (to_capsule / from_capsule)
# ======================================================================


def test_pycapsule_roundtrip_refcounts_adopt_and_gc():
    def worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            link = co_create_instance(CLSID_SHELL_LINK, IID_ISHELL_LINK_W)
            # 1. to_capsule adds +1 ref
            cap = to_capsule(link)
            raw_ptr = _capsule_raw_ptr(cap)
            rc_with_cap = _iunknown_refcount(raw_ptr)
            assert rc_with_cap >= 2

            # 2. Borrowed from_capsule (adopt=False) adds +1 ref and leaves capsule valid
            borrowed = from_capsule(cap)
            assert _iunknown_refcount(raw_ptr) == rc_with_cap + 1
            borrowed.release()
            assert _iunknown_refcount(raw_ptr) == rc_with_cap

            # 3. Failed QI with adopt=True must leave capsule intact!
            with pytest.raises(OSError) as exc_info:
                from_capsule(cap, iid="11111111-2222-3333-4444-555555555555", adopt=True)
            assert exc_info.value.winerror == E_NOINTERFACE
            assert _iunknown_refcount(raw_ptr) == rc_with_cap

            # 4. Successful adopt=True transfers ownership (net refcount delta == 0)
            #    and disarms the capsule against double-adoption and GC double-release.
            adopted = from_capsule(cap, adopt=True)
            assert _iunknown_refcount(raw_ptr) == rc_with_cap
            with pytest.raises(ValueError, match="consumed or adopted"):
                from_capsule(cap)
            del cap
            gc.collect()
            # Adopted value still holds its reference after capsule GC
            assert _iunknown_refcount(raw_ptr) == rc_with_cap
            adopted.release()
            assert _iunknown_refcount(raw_ptr) == rc_with_cap - 1

            # 5. Unadopted capsule GC cleanly releases its +1 ref
            cap_gc = to_capsule(link)
            assert _iunknown_refcount(raw_ptr) == rc_with_cap
            del cap_gc
            gc.collect()
            assert _iunknown_refcount(raw_ptr) == rc_with_cap - 1

            # 6. Custom capsule name validation & mismatch rejection
            custom_cap = to_capsule(link, name="my.custom.IShellLinkW")
            with pytest.raises(ValueError, match="invalid or its name does not match"):
                from_capsule(custom_cap)
            with pytest.raises(ValueError, match="invalid or its name does not match"):
                from_capsule(custom_cap, name="wrong.name")
            qi_adopted = from_capsule(
                custom_cap,
                iid=IID_ISHELL_LINK_W,
                name="my.custom.IShellLinkW",
                adopt=True,
            )
            assert not qi_adopted.is_null()
            qi_adopted.release()

            # 7. Cross-thread import of our apartment-bound capsule fails closed
            cap_thread = to_capsule(link)

            def foreign_import() -> None:
                with ComApartment(COINIT_MULTITHREADED):
                    with pytest.raises(RuntimeError, match="different thread or COM apartment"):
                        from_capsule(cap_thread)

            _run_in_thread(foreign_import)
            del cap_thread
            gc.collect()

            # 8. Negative validation
            with pytest.raises(ValueError, match="empty"):
                to_capsule(link, name="")
            with pytest.raises(ValueError, match="NUL"):
                to_capsule(link, name="bad\0name")
            with pytest.raises(TypeError):
                to_capsule(12345)
            with pytest.raises(TypeError):
                from_capsule("not-a-capsule")  # type: ignore[arg-type]

            link.release()
            with pytest.raises(RuntimeError, match="released"):
                to_capsule(link)

    _run_in_thread(worker)


def test_from_capsule_rejects_uninitialized_thread():
    # Tests requiring a truly uninitialized COM apartment must run in a fresh
    # process because earlier WinRT tests retain a process-wide implicit MTA.
    script = (
        "import ctypes, dynwinrt.com as com\n"
        "new_cap = ctypes.pythonapi.PyCapsule_New\n"
        "new_cap.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_void_p]\n"
        "new_cap.restype = ctypes.py_object\n"
        "dummy = new_cap(0x1000, b'dynwinrt.com.IUnknown', None)\n"
        "try:\n"
        "    com.from_capsule(dummy)\n"
        "except OSError as exc:\n"
        f"    assert exc.winerror == {CO_E_NOTINITIALIZED}, exc\n"
        "else:\n"
        "    raise AssertionError('expected CO_E_NOTINITIALIZED OSError')\n"
    )
    result = subprocess.run(
        [sys.executable, "-c", script],
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert result.returncode == 0, result.stdout + result.stderr


# ======================================================================
# 7. Scalar/boundary/negative validation & fail-closed checks
# ======================================================================


def test_strict_scalar_validation_overflow_and_bool_rejection():
    # bool must be rejected everywhere an integer/handle/float is expected
    int_factories = [
        DynComValue.from_i8,
        DynComValue.from_u8,
        DynComValue.from_i16,
        DynComValue.from_u16,
        DynComValue.from_i32,
        DynComValue.from_u32,
        DynComValue.from_i64,
        DynComValue.from_u64,
        DynComValue.from_isize,
        DynComValue.from_usize,
        DynComValue.from_hresult,
        DynComValue.from_handle,
        DynComValue.from_data_pointer,
        DynComValue.alloc_buffer,
        DynComValue.from_f32,
        DynComValue.from_f64,
    ]
    for factory in int_factories:
        with pytest.raises(TypeError):
            factory(True)
        with pytest.raises(TypeError):
            factory(False)

    # Non-bool rejected for bool / win32_bool
    with pytest.raises(TypeError):
        DynComValue.from_bool(1)  # type: ignore[arg-type]
    with pytest.raises(TypeError):
        DynComValue.from_win32_bool(1)  # type: ignore[arg-type]
    assert DynComValue.from_bool(True).to_bool() is True
    assert DynComValue.from_win32_bool(True).to_bool() is True
    assert DynComValue.from_win32_bool(False).to_int() == 0

    # Integer overflow -> OverflowError
    with pytest.raises(OverflowError):
        DynComValue.from_i8(128)
    with pytest.raises(OverflowError):
        DynComValue.from_u8(-1)
    with pytest.raises(OverflowError):
        DynComValue.from_i16(32768)
    with pytest.raises(OverflowError):
        DynComValue.from_u16(65536)
    with pytest.raises(OverflowError):
        DynComValue.from_i32(1 << 31)
    with pytest.raises(OverflowError):
        DynComValue.from_u32(1 << 32)
    with pytest.raises(OverflowError):
        DynComValue.from_i64(1 << 63)
    with pytest.raises(OverflowError):
        DynComValue.from_u64(-1)
    with pytest.raises(OverflowError):
        DynComValue.from_handle(-1)
    with pytest.raises(OverflowError):
        DynComValue.from_handle(1 << 64)

    # SupportsIndex works for custom index types
    class CustomHandle:
        def __index__(self) -> int:
            return 0x1234

    assert DynComValue.from_handle(CustomHandle()).to_handle() == 0x1234

    # Embedded NUL & non-ASCII validation for PWSTR / PSTR
    with pytest.raises(ValueError, match="NUL"):
        DynComValue.from_pwstr("abc\0def")
    with pytest.raises(ValueError, match="NUL"):
        DynComValue.from_pstr("abc\0def")
    with pytest.raises(ValueError, match="ASCII"):
        DynComValue.from_pstr("你好")
    assert DynComValue.from_pwstr("hello").to_str() == "hello"
    assert DynComValue.from_pstr("ascii").to_str() == "ascii"
    assert DynComValue.from_pwstr(None).is_null()
    assert DynComValue.from_pstr(None).is_null()
    assert DynComValue.from_bstr(None).to_bstr() is None
    assert DynComValue.from_bstr("hi").to_bstr() == "hi"
    assert DynComValue.from_hstring("winrt").to_str() == "winrt"

    # char16 strict validation
    assert DynComValue.from_char16("A").to_char16() == "A"
    for bad_c in ("", "AB", "\U0001F600"):
        with pytest.raises(ValueError):
            DynComValue.from_char16(bad_c)

    # from_bytes snapshots mutable bytearray instead of aliasing Python memory
    mutable = bytearray(b"ABCD")
    snap = DynComValue.from_bytes(mutable)
    mutable[:] = b"ZZZZ"
    assert snap.to_bytes() == b"ABCD"

    # clsctx validation
    with pytest.raises(TypeError):
        co_create_instance(CLSID_SHELL_LINK, IID_IUNKNOWN, True)
    with pytest.raises(ValueError):
        co_create_instance(CLSID_SHELL_LINK, IID_IUNKNOWN, 0)
    with pytest.raises(OverflowError):
        co_create_instance(CLSID_SHELL_LINK, IID_IUNKNOWN, 1 << 32)


def test_signature_and_interface_fail_closed():
    # void_type cannot be used as a parameter
    with pytest.raises(ValueError, match="void_type"):
        DynComMethodSig().add_in(DynComType.void_type())
    with pytest.raises(ValueError, match="void_type"):
        DynComMethodSig().add_out(DynComType.void_type())
    with pytest.raises(ValueError, match="void_type"):
        DynComMethodSig().add_in_out(DynComType.void_type())

    # Unsupported direct return types fail closed with ValueError (never panic)
    for non_direct in (
        DynComType.guid(),
        DynComType.bstr(),
        DynComType.hstring(),
        DynComType.com_object(),
        DynComType.interface_type(IID_IUNKNOWN),
    ):
        with pytest.raises(ValueError, match="direct native return"):
            DynComMethodSig().direct(non_direct)

    # Vtable slot bounds and duplicate slot checks
    iface = DynComInterface.register_iunknown("ITest", IID_ISHELL_LINK_W)
    with pytest.raises(OSError):
        iface.add_method_at(2, "BadSlot", DynComMethodSig())
    with pytest.raises(TypeError):
        iface.add_method_at(True, "BoolSlot", DynComMethodSig())  # type: ignore[arg-type]
    iface = iface.add_method_at(3, "Slot3", DynComMethodSig())
    with pytest.raises(OSError):
        iface.add_method_at(3, "DupSlot3", DynComMethodSig())

    insp = DynComInterface.register_iinspectable("IInspTest", IID_IURI)
    with pytest.raises(OSError):
        insp.add_method_at(5, "BeforeSlot6", DynComMethodSig())

    # Managed COM objects cannot be exported as raw integer pointer via to_pointer()
    def check_pointer_rejection() -> None:
        with ComApartment(COINIT_MULTITHREADED):
            with co_get_malloc() as m:
                with pytest.raises(TypeError, match="to_capsule"):
                    m.to_pointer()

    _run_in_thread(check_pointer_rejection)


def test_com_packages_mypy_strict_positive_and_negative(tmp_path: Path):
    positive = tmp_path / "com_positive.py"
    positive.write_text(
        """
from __future__ import annotations
import uuid
import dynwinrt.com as com
import dynwinrt.com.abi as com_abi

class DummyIface:
    _obj: com_abi.DynComValue

com_abi.register_projection(DummyIface, uuid.UUID("00000000-0000-0000-c000-000000000046"))

with com.ComApartment(com.COINIT_MULTITHREADED) as apt:
    _active: bool = apt.is_active
    _kind: int = apt.apartment_type
    _err: com_abi.DynComValue | None = com.get_error_info()
    _rot: com_abi.DynComValue = com.get_running_object_table()
    _factory: com_abi.DynComValue = com_abi.co_get_object("clsid:00021401-0000-0000-c000-000000000046", uuid.UUID("00000001-0000-0000-c000-000000000046"))
    val: com_abi.DynComValue = com_abi.co_get_malloc()
    with val as owned:
        cap = com.to_capsule(owned)
        restored: com_abi.DynComValue = com.from_capsule(cap, adopt=True)
        projected: DummyIface = com.project_as(restored, DummyIface)
        winrt_val = com.to_winrt(restored)
        back = com.from_winrt(winrt_val)
        _ = (projected, back, _err)
""".strip()
        + "\n",
        encoding="utf-8",
    )
    negative = tmp_path / "com_negative.py"
    negative.write_text(
        """
from __future__ import annotations
import dynwinrt.com as com
import dynwinrt.com.abi as com_abi
import dynwinrt.com.unsafe as com_unsafe

com.ComApartment("bad")  # type: ignore[arg-type]
com.co_get_object("name", 42)  # type: ignore[arg-type]
com_abi.get_running_object_table(1)  # type: ignore[call-arg]
com_abi.DynComValue.from_bool(1)  # type: ignore[arg-type]
com_abi.DynComValue.from_i32("nope")  # type: ignore[arg-type]
com.from_capsule(123)  # type: ignore[arg-type]
_leak = com.DynComType  # type: ignore[attr-defined]
_leak_unsafe = com_unsafe.DynComType  # type: ignore[attr-defined]
""".strip()
        + "\n",
        encoding="utf-8",
    )

    for py_ver in ("3.12", "3.13"):
        result = subprocess.run(
            [
                sys.executable,
                "-m",
                "mypy",
                "--strict",
                "--warn-unused-ignores",
                "--python-version",
                py_ver,
                "--no-incremental",
                "--cache-dir",
                str(tmp_path / f"mypy_cache_{py_ver}"),
                str(positive),
                str(negative),
            ],
            capture_output=True,
            text=True,
            timeout=60,
        )
        assert result.returncode == 0, f"mypy {py_ver}:\n" + result.stdout + result.stderr

    # Also verify pyright in strict mode across Python 3.12 and 3.13 when installed.
    pyright_exe = Path(sys.executable).parent / "pyright.exe"
    if pyright_exe.is_file():
        pyright_config = tmp_path / "pyrightconfig.json"
        pyright_config.write_text(
            '{"typeCheckingMode": "strict", "reportUnnecessaryTypeIgnoreComment": true}\n',
            encoding="utf-8",
        )
        pyright_negative = tmp_path / "com_pyright_negative.py"
        pyright_negative.write_text(
            """
from __future__ import annotations
import dynwinrt.com as com
import dynwinrt.com.abi as com_abi
import dynwinrt.com.unsafe as com_unsafe

com.ComApartment("bad")  # pyright: ignore[reportArgumentType]
com.co_get_object("name", 42)  # pyright: ignore[reportArgumentType]
com_abi.get_running_object_table(1)  # pyright: ignore[reportCallIssue]
com_abi.DynComValue.from_bool(1)  # pyright: ignore[reportArgumentType]
com_abi.DynComValue.from_i32("nope")  # pyright: ignore[reportArgumentType]
com.from_capsule(123)  # pyright: ignore[reportArgumentType]
com.DynComType  # pyright: ignore[reportAttributeAccessIssue, reportUnknownMemberType]
com_unsafe.DynComType  # pyright: ignore[reportAttributeAccessIssue, reportUnknownMemberType]
""".strip()
            + "\n",
            encoding="utf-8",
        )
        for py_ver in ("3.12", "3.13"):
            pr = subprocess.run(
                [
                    str(pyright_exe),
                    "-p",
                    str(pyright_config),
                    "--pythonversion",
                    py_ver,
                    "--pythonpath",
                    sys.executable,
                    str(positive),
                    str(pyright_negative),
                ],
                capture_output=True,
                text=True,
                timeout=60,
            )
            assert pr.returncode == 0, f"pyright {py_ver}:\n" + pr.stdout + pr.stderr


def test_pycapsule_consumed_sentinel_blocks_reimport_and_concurrent_adopt():
    def worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            link = co_create_instance(CLSID_SHELL_LINK, IID_ISHELL_LINK_W)
            # Reserved adopted name is unconditionally rejected by to_capsule & from_capsule
            with pytest.raises(ValueError, match="reserved"):
                to_capsule(link, name="dynwinrt.com.adopted")

            cap = to_capsule(link)
            orig_ptr = _capsule_raw_ptr(cap)
            adopted = from_capsule(cap, adopt=True)
            # Pointer inside consumed capsule must be overwritten with sentinel (not orig_ptr)
            sentinel_ptr = _capsule_raw_ptr(cap, name=b"dynwinrt.com.adopted")
            assert sentinel_ptr != orig_ptr

            # Attempting to re-import using the reserved adopted name fails closed
            with pytest.raises(ValueError, match="reserved"):
                from_capsule(cap, name="dynwinrt.com.adopted", adopt=False)
            with pytest.raises(ValueError, match="reserved"):
                from_capsule(cap, name="dynwinrt.com.adopted", adopt=True)

            # Foreign ctypes capsule adoption also overwrites pointer with sentinel & blocks re-import
            addref_cap = to_capsule(link)
            raw_for_foreign = _capsule_raw_ptr(addref_cap)
            # Transfer +1 ref into a foreign capsule created directly via CPython C API
            # (first borrow via AddRef using ctypes vtable slot 1 so foreign owns its own +1)
            vtable_ptr = ctypes.c_void_p.from_address(raw_for_foreign).value
            assert vtable_ptr
            addref_addr = ctypes.c_void_p.from_address(
                vtable_ptr + ctypes.sizeof(ctypes.c_void_p)
            ).value
            assert addref_addr
            ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)(addref_addr)(raw_for_foreign)
            del addref_cap
            gc.collect()

            new_cap = ctypes.pythonapi.PyCapsule_New
            new_cap.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_void_p]
            new_cap.restype = ctypes.py_object
            foreign = new_cap(raw_for_foreign, b"foreign.com.IUnknown", None)

            rc_before = _iunknown_refcount(raw_for_foreign)
            adopted_foreign = from_capsule(foreign, name="foreign.com.IUnknown", adopt=True)
            assert _iunknown_refcount(raw_for_foreign) == rc_before
            assert _capsule_raw_ptr(foreign, name=b"dynwinrt.com.adopted") != raw_for_foreign
            with pytest.raises(ValueError):
                from_capsule(foreign, name="foreign.com.IUnknown", adopt=True)
            with pytest.raises(ValueError, match="reserved"):
                from_capsule(foreign, name="dynwinrt.com.adopted", adopt=False)

            adopted_foreign.release()
            adopted.release()
            link.release()

        # Concurrent multi-threaded adoption on one foreign capsule: at most one winner
        with ComApartment(COINIT_MULTITHREADED):
            factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri").cast(
                WinGUID.parse(IID_IURI_FACTORY)
            )
            iuri_factory = DynWinRTType.register_interface(
                "IUriFactory_Race", WinGUID.parse(IID_IURI_FACTORY)
            ).add_method(
                "CreateUri",
                DynWinRTMethodSig()
                .add_in(DynWinRTType.hstring())
                .add_out(DynWinRTType.object()),
            )
            uri = iuri_factory.method(6).invoke(
                factory, [DynWinRTValue.from_hstring("https://example.com/race")]
            )
            probe = to_capsule(uri)
            uri_ptr = _capsule_raw_ptr(probe)
            vtable_ptr = ctypes.c_void_p.from_address(uri_ptr).value
            assert vtable_ptr
            addref_addr = ctypes.c_void_p.from_address(
                vtable_ptr + ctypes.sizeof(ctypes.c_void_p)
            ).value
            assert addref_addr
            ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)(addref_addr)(uri_ptr)
            del probe
            gc.collect()

            new_cap = ctypes.pythonapi.PyCapsule_New
            new_cap.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_void_p]
            new_cap.restype = ctypes.py_object
            race_cap = new_cap(uri_ptr, b"race.com.IUnknown", None)

            barrier = threading.Barrier(4)
            winners: list[bool] = []
            lock = threading.Lock()

            def racer() -> None:
                with ComApartment(COINIT_MULTITHREADED):
                    barrier.wait(timeout=10)
                    try:
                        val = from_capsule(
                            race_cap, iid=IID_IURI, name="race.com.IUnknown", adopt=True
                        )
                        val.release()
                        with lock:
                            winners.append(True)
                    except (ValueError, RuntimeError):
                        with lock:
                            winners.append(False)

            threads = [threading.Thread(target=racer) for _ in range(4)]
            for t in threads:
                t.start()
            for t in threads:
                t.join(timeout=15)
            assert winners.count(True) == 1
            assert winners.count(False) == 3

            # Concurrent foreign borrow (adopt=False) vs adopt (adopt=True) race:
            # at most one adopter wins, borrowers either succeed cleanly or get
            # ValueError/RuntimeError, and final refcount returns to exact baseline.
            base_rc = _iunknown_refcount(uri_ptr)
            for _ in range(10):
                ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)(addref_addr)(uri_ptr)
                mixed_cap = new_cap(uri_ptr, b"mixed.com.IUnknown", None)
                mixed_barrier = threading.Barrier(6)
                adopt_wins = 0
                mixed_lock = threading.Lock()

                def mixed_worker(do_adopt: bool) -> None:
                    nonlocal adopt_wins
                    with ComApartment(COINIT_MULTITHREADED):
                        mixed_barrier.wait(timeout=10)
                        try:
                            v = from_capsule(
                                mixed_cap,
                                iid=IID_IURI,
                                name="mixed.com.IUnknown",
                                adopt=do_adopt,
                            )
                            v.release()
                            if do_adopt:
                                with mixed_lock:
                                    adopt_wins += 1
                        except (ValueError, RuntimeError):
                            pass

                mixed_threads = [
                    threading.Thread(target=mixed_worker, args=(i < 2,))
                    for i in range(6)
                ]
                for t in mixed_threads:
                    t.start()
                for t in mixed_threads:
                    t.join(timeout=15)
                # At most one adopter may win; if concurrent borrowers held readers > 0
                # while all adopters attempted entry, both adopters properly failed closed
                # and the capsule remains intact for final adoption.
                assert adopt_wins in (0, 1)
                if adopt_wins == 0:
                    leftover = from_capsule(
                        mixed_cap, iid=IID_IURI, name="mixed.com.IUnknown", adopt=True
                    )
                    leftover.release()
                assert _iunknown_refcount(uri_ptr) == base_rc

            uri.release()
            factory.release()

    _run_in_thread(worker)


def test_foreign_thread_drop_drains_com_ref_and_apartment_drains_capsules():
    def worker() -> None:
        # 1. Foreign-thread GC of DynComValue enqueues release back to owner thread
        with ComApartment(COINIT_APARTMENTTHREADED):
            link = co_create_instance(CLSID_SHELL_LINK, IID_ISHELL_LINK_W)
            alias = link.cast(IID_ISHELL_LINK_W)
            probe_cap = to_capsule(link)
            raw_ptr = _capsule_raw_ptr(probe_cap)
            del probe_cap
            gc.collect()

            rc_with_alias = _iunknown_refcount(raw_ptr)
            assert rc_with_alias == 2

            holder: list[Any] = [alias]
            del alias

            def drop_on_foreign_thread() -> None:
                holder.clear()
                gc.collect()

            _run_in_thread(drop_on_foreign_thread)

            # Trigger owner-thread COM drain via a normal COM entrypoint
            tmp = co_get_malloc()
            tmp.release()
            assert _iunknown_refcount(raw_ptr) == 1
            link.release()

        # 2. Unconsumed PyCapsule tracked by ComApartment is released on apartment exit
        #    and fails closed if imported later.
        with ComApartment(COINIT_MULTITHREADED):
            factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri").cast(
                WinGUID.parse(IID_IURI_FACTORY)
            )
            iuri_factory = DynWinRTType.register_interface(
                "IUriFactory_CapDrain", WinGUID.parse(IID_IURI_FACTORY)
            ).add_method(
                "CreateUri",
                DynWinRTMethodSig()
                .add_in(DynWinRTType.hstring())
                .add_out(DynWinRTType.object()),
            )
            uri = iuri_factory.method(6).invoke(
                factory, [DynWinRTValue.from_hstring("https://example.com/cap-drain")]
            )

            probe = to_capsule(uri)
            uri_ptr = _capsule_raw_ptr(probe)
            del probe
            gc.collect()
            base_rc = _iunknown_refcount(uri_ptr)

            # Run an STA on a child thread holding an unconsumed capsule to the agile URI
            surviving_caps: list[Any] = []

            def sta_with_unconsumed_capsule() -> None:
                with ComApartment(COINIT_APARTMENTTHREADED):
                    cap = to_capsule(uri)
                    surviving_caps.append(cap)
                    assert _iunknown_refcount(uri_ptr) == base_rc + 1
                # Immediately on STA exit (before calling from_capsule), C-API
                # PyCapsule_IsValid / PyCapsule_GetPointer must see the invalidated
                # header (not the freed pointer), and refcount must already have dropped!
                assert _iunknown_refcount(uri_ptr) == base_rc
                is_valid = ctypes.pythonapi.PyCapsule_IsValid
                is_valid.argtypes = [ctypes.py_object, ctypes.c_char_p]
                is_valid.restype = ctypes.c_int
                assert is_valid(surviving_caps[0], b"dynwinrt.com.IUnknown") == 0

                get_name = ctypes.pythonapi.PyCapsule_GetName
                get_name.argtypes = [ctypes.py_object]
                get_name.restype = ctypes.c_char_p
                assert get_name(surviving_caps[0]) == b"dynwinrt.com.adopted"
                assert _capsule_raw_ptr(surviving_caps[0], name=b"dynwinrt.com.adopted") != uri_ptr

                with ComApartment(COINIT_APARTMENTTHREADED):
                    with pytest.raises(ValueError, match="consumed or adopted"):
                        from_capsule(surviving_caps[0])

            _run_in_thread(sta_with_unconsumed_capsule)
            surviving_caps.clear()
            gc.collect()
            assert _iunknown_refcount(uri_ptr) == base_rc
            uri.release()
            factory.release()

    _run_in_thread(worker)


def test_unified_sta_epoch_across_winrt_and_com_bridge():
    def worker() -> None:
        # 1. Sequential ComApartment(STA) blocks: non-agile to_winrt() alias from STA #1
        #    is drained on STA #1 exit and rejected in STA #2.
        with ComApartment(COINIT_APARTMENTTHREADED):
            link = co_create_instance(CLSID_SHELL_LINK, IID_ISHELL_LINK_W)
            bridged_winrt = to_winrt(link)
            assert not bridged_winrt.is_released()

        assert bridged_winrt.is_released()
        with ComApartment(COINIT_APARTMENTTHREADED):
            with pytest.raises(RuntimeError, match="released"):
                bridged_winrt.cast(WinGUID.parse(IID_IUNKNOWN))

        # 2. Sequential RoApartment(STA) blocks: DynComValue created inside Ro STA #1
        #    is drained on Ro STA #1 exit and rejected in Ro STA #2.
        with dynwinrt.RoApartment(dynwinrt.RO_INIT_SINGLETHREADED):
            com_link = co_create_instance(CLSID_SHELL_LINK, IID_ISHELL_LINK_W)
            assert not com_link.is_released()

        assert com_link.is_released()
        with dynwinrt.RoApartment(dynwinrt.RO_INIT_SINGLETHREADED):
            with pytest.raises(RuntimeError, match="released"):
                com_link.cast(IID_IUNKNOWN)

    _run_in_thread(worker)


def test_scratch_buffer_exclusive_lease_rejects_same_call_aliasing():
    def worker() -> None:
        # IShellLinkW::GetPath(LPWSTR pszFile, int cch, WIN32_FIND_DATAW* pfd, DWORD fFlags)
        # Passing the same scratch buffer for both pointer slots must fail closed before dispatch.
        ishell_link = DynComInterface.register_iunknown(
            "IShellLinkW_AliasCheck", IID_ISHELL_LINK_W
        ).add_method_at(
            3,
            "GetPath",
            DynComMethodSig()
            .add_in(DynComType.data_pointer())
            .add_in(DynComType.i32())
            .add_in(DynComType.data_pointer())
            .add_in(DynComType.u32()),
        )
        with ComApartment(COINIT_APARTMENTTHREADED):
            with co_create_instance(CLSID_SHELL_LINK, IID_ISHELL_LINK_W) as link:
                buf = DynComValue.alloc_buffer(600)
                with pytest.raises(RuntimeError, match="alias it twice"):
                    ishell_link.method(3).invoke(
                        link,
                        [
                            buf,
                            DynComValue.from_i32(260),
                            buf,
                            DynComValue.from_u32(0),
                        ],
                    )
                # Buffer remains usable after rejected call
                assert len(buf.to_bytes()) == 600

    _run_in_thread(worker)


def test_projection_registry_rejects_metaclass_equality_spoofing():
    class LegitimateComClass:
        _obj: DynComValue

    register_projection(LegitimateComClass, IID_ISHELL_LINK_W)

    class SpoofMeta(type):
        def __eq__(cls, other: object) -> bool:
            return True

        def __hash__(cls) -> int:
            return hash(LegitimateComClass)

    class SpoofedClass(metaclass=SpoofMeta):
        _obj: DynComValue

    assert SpoofedClass == LegitimateComClass
    assert hash(SpoofedClass) == hash(LegitimateComClass)

    with pytest.raises(TypeError, match="registered generated safe COM interface"):
        projection_iid(SpoofedClass)

    def worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            with co_create_instance(CLSID_SHELL_LINK, IID_ISHELL_LINK_W) as link:
                with pytest.raises(TypeError, match="registered generated safe COM interface"):
                    project_as(link, SpoofedClass)

    _run_in_thread(worker)


def test_capsule_destructor_preserves_active_python_exception():
    def worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            with co_create_instance(CLSID_SHELL_LINK, IID_ISHELL_LINK_W) as link:
                probe = to_capsule(link)
                raw_ptr = _capsule_raw_ptr(probe)
                del probe
                gc.collect()
                base_rc = _iunknown_refcount(raw_ptr)

                # Calling int(to_capsule(link)) drops the temporary PyCapsule (refcount 1 -> 0)
                # inside CPython's C CALL error-unwinding path WHILE TypeError is pending on
                # the thread state; if com_capsule_destructor cleared the pending exception,
                # CPython would raise SystemError instead of TypeError.
                with pytest.raises(TypeError):
                    int(to_capsule(link))  # type: ignore[call-overload]
                assert _iunknown_refcount(raw_ptr) == base_rc

                def raise_while_unwinding() -> None:
                    _cap = to_capsule(link)
                    raise KeyError("preserve-me")

                with pytest.raises(KeyError, match="preserve-me"):
                    raise_while_unwinding()
                gc.collect()
                assert _iunknown_refcount(raw_ptr) == base_rc

    _run_in_thread(worker)


def test_owned_string_and_guid_storage_rejects_same_call_aliasing():
    def worker() -> None:
        ishell_link = DynComInterface.register_iunknown(
            "IShellLinkW_StorageAlias", IID_ISHELL_LINK_W
        ).add_method_at(
            3,
            "GetPath",
            DynComMethodSig()
            .add_in(DynComType.pwstr())
            .add_in(DynComType.i32())
            .add_in(DynComType.pwstr())
            .add_in(DynComType.u32()),
        )
        with ComApartment(COINIT_APARTMENTTHREADED):
            with co_create_instance(CLSID_SHELL_LINK, IID_ISHELL_LINK_W) as link:
                pw = DynComValue.from_pwstr("abc")
                with pytest.raises(RuntimeError, match="alias it twice"):
                    ishell_link.method(3).invoke(
                        link, [pw, DynComValue.from_i32(4), pw, DynComValue.from_u32(0)]
                    )
                assert pw.to_str() == "abc"

                ps = DynComValue.from_pstr("abc")
                with pytest.raises(RuntimeError, match="alias it twice"):
                    ishell_link.method(3).invoke(
                        link, [ps, DynComValue.from_i32(4), ps, DynComValue.from_u32(0)]
                    )
                assert ps.to_str() == "abc"

                rg = DynComValue.from_refguid(IID_ISHELL_LINK_W)
                with pytest.raises(RuntimeError, match="alias it twice"):
                    ishell_link.method(3).invoke(
                        link, [rg, DynComValue.from_i32(4), rg, DynComValue.from_u32(0)]
                    )
                assert rg.to_guid().to_string().upper() == IID_ISHELL_LINK_W

    _run_in_thread(worker)


def test_concurrent_foreign_drop_during_apartment_exit_has_zero_leaks():
    def worker() -> None:
        with ComApartment(COINIT_MULTITHREADED):
            factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri").cast(
                WinGUID.parse(IID_IURI_FACTORY)
            )
            iuri_factory = DynWinRTType.register_interface(
                "IUriFactory_StressDrop", WinGUID.parse(IID_IURI_FACTORY)
            ).add_method(
                "CreateUri",
                DynWinRTMethodSig()
                .add_in(DynWinRTType.hstring())
                .add_out(DynWinRTType.object()),
            )
            uri = iuri_factory.method(6).invoke(
                factory, [DynWinRTValue.from_hstring("https://example.com/stress-drop")]
            )
            probe = to_capsule(uri)
            uri_ptr = _capsule_raw_ptr(probe)
            del probe
            gc.collect()
            base_rc = _iunknown_refcount(uri_ptr)

            # Stress-test dropping apartment-owned DynComValues and PyCapsules on a
            # foreign thread concurrently with ComApartment.__exit__ (without joining
            # the foreign thread before exit!).
            for _ in range(25):
                def sta_owner() -> None:
                    barrier = threading.Barrier(2)
                    foreign_thread: threading.Thread | None = None
                    with ComApartment(COINIT_APARTMENTTHREADED):
                        handles = [from_winrt(uri) for _ in range(4)]
                        caps = [to_capsule(uri) for _ in range(4)]

                        def foreign_dropper(items: list[Any], cap_items: list[Any]) -> None:
                            barrier.wait(timeout=10)
                            items.clear()
                            cap_items.clear()
                            gc.collect()

                        foreign_thread = threading.Thread(
                            target=foreign_dropper, args=(handles, caps)
                        )
                        foreign_thread.start()
                        # Drop owner's Python references so only foreign_thread holds them,
                        # then race ComApartment.__exit__ directly against foreign_dropper!
                        del handles
                        del caps
                        barrier.wait(timeout=10)
                    assert foreign_thread is not None
                    foreign_thread.join(timeout=15)

                _run_in_thread(sta_owner)
                assert _iunknown_refcount(uri_ptr) == base_rc

            uri.release()
            factory.release()

    _run_in_thread(worker)


def test_cotaskmem_wide_string_vs_generic_cotaskmem_pointer_live():
    IID_ISHELL_ITEM = "43826D1E-E718-42EE-BC55-A1E261C37BFE"
    SIGDN_FILESYSPATH = 0x80058000

    class _GUID(ctypes.Structure):
        _fields_ = [
            ("Data1", ctypes.c_uint32),
            ("Data2", ctypes.c_uint16),
            ("Data3", ctypes.c_uint16),
            ("Data4", ctypes.c_ubyte * 8),
        ]

    def worker() -> None:
        ishell_item_wide = DynComInterface.register_iunknown(
            "IShellItem_Wide", IID_ISHELL_ITEM
        ).add_method_at(
            5,
            "GetDisplayName",
            DynComMethodSig()
            .add_in(DynComType.u32())
            .add_out(DynComType.co_task_mem_wide_string()),
        )
        ishell_item_generic = DynComInterface.register_iunknown(
            "IShellItem_Generic", IID_ISHELL_ITEM
        ).add_method_at(
            5,
            "GetDisplayName",
            DynComMethodSig()
            .add_in(DynComType.u32())
            .add_out(DynComType.co_task_mem_pointer()),
        )

        with ComApartment(COINIT_APARTMENTTHREADED):
            iid_bytes = uuid.UUID(IID_ISHELL_ITEM).bytes_le
            riid = _GUID.from_buffer_copy(iid_bytes)
            ppv = ctypes.c_void_p()
            shell32 = ctypes.windll.shell32
            shell32.SHCreateItemFromParsingName.argtypes = [
                ctypes.c_wchar_p,
                ctypes.c_void_p,
                ctypes.POINTER(_GUID),
                ctypes.POINTER(ctypes.c_void_p),
            ]
            shell32.SHCreateItemFromParsingName.restype = ctypes.c_long
            hr = shell32.SHCreateItemFromParsingName(
                r"C:\Windows", None, ctypes.byref(riid), ctypes.byref(ppv)
            )
            assert hr == 0 and ppv.value

            new_cap = ctypes.pythonapi.PyCapsule_New
            new_cap.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_void_p]
            new_cap.restype = ctypes.py_object
            cap = new_cap(ppv.value, b"shell.IShellItem", None)

            with from_capsule(cap, name="shell.IShellItem", adopt=True) as item:
                # CoTaskMemWideString decodes via to_str() and read_utf16()
                wide_val = ishell_item_wide.method(5).invoke(
                    item, [DynComValue.from_u32(SIGDN_FILESYSPATH)]
                )
                assert wide_val is not None
                with wide_val:
                    assert wide_val.to_str().lower() == r"c:\windows"
                    assert wide_val.read_utf16().lower() == r"c:\windows"

                # Generic CoTaskMemPointer exposes pointer & frees cleanly, but rejects to_str/read_utf16
                generic_val = ishell_item_generic.method(5).invoke(
                    item, [DynComValue.from_u32(SIGDN_FILESYSPATH)]
                )
                assert generic_val is not None
                with generic_val:
                    assert generic_val.to_pointer() != 0
                    with pytest.raises(TypeError):
                        generic_val.to_str()
                    with pytest.raises(TypeError):
                        generic_val.read_utf16()

    _run_in_thread(worker)


def test_quiescent_final_teardown_drains_cross_registry_spawns():
    def worker() -> None:
        # 1. ComApartment exit: a WinRT apartment owner whose teardown spawns a new
        #    Classic COM IShellLinkW must trigger a follow-up COM drain pass before
        #    CoUninitialize() completes.
        spawned_com: list[DynComValue] = []

        class WinRtTeardownHook:
            def _release_apartment_owner(self) -> None:
                spawned_com.append(co_create_instance(CLSID_SHELL_LINK, IID_ISHELL_LINK_W))

        with ComApartment(COINIT_APARTMENTTHREADED):
            hook = WinRtTeardownHook()
            dynwinrt.dynwinrt._dynwinrt_track_native(hook)
        assert len(spawned_com) == 1
        assert spawned_com[0].is_released()

        # 2. RoApartment exit: a WinRT teardown hook that spawns a Classic COM object
        #    and bridges it back into WinRT must drain BOTH before RoUninitialize().
        spawned_pair: list[Any] = []

        class RoTeardownHook:
            def _release_apartment_owner(self) -> None:
                com_link = co_create_instance(CLSID_SHELL_LINK, IID_ISHELL_LINK_W)
                winrt_alias = to_winrt(com_link)
                spawned_pair.extend([com_link, winrt_alias])

        with dynwinrt.RoApartment(dynwinrt.RO_INIT_SINGLETHREADED):
            hook2 = RoTeardownHook()
            dynwinrt.dynwinrt._dynwinrt_track_native(hook2)
        assert len(spawned_pair) == 2
        assert spawned_pair[0].is_released()
        assert spawned_pair[1].is_released()

    _run_in_thread(worker)


def test_concurrent_interface_add_method_at_and_lookup_preserves_contracts():
    IID_ISHELL_ITEM = "43826D1E-E718-42EE-BC55-A1E261C37BFE"
    SIGDN_FILESYSPATH = 0x80058000

    class _GUID(ctypes.Structure):
        _fields_ = [
            ("Data1", ctypes.c_uint32),
            ("Data2", ctypes.c_uint16),
            ("Data3", ctypes.c_uint16),
            ("Data4", ctypes.c_ubyte * 8),
        ]

    def worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            iid_bytes = uuid.UUID(IID_ISHELL_ITEM).bytes_le
            riid = _GUID.from_buffer_copy(iid_bytes)
            ppv = ctypes.c_void_p()
            shell32 = ctypes.windll.shell32
            shell32.SHCreateItemFromParsingName.argtypes = [
                ctypes.c_wchar_p,
                ctypes.c_void_p,
                ctypes.POINTER(_GUID),
                ctypes.POINTER(ctypes.c_void_p),
            ]
            shell32.SHCreateItemFromParsingName.restype = ctypes.c_long
            hr = shell32.SHCreateItemFromParsingName(
                r"C:\Windows", None, ctypes.byref(riid), ctypes.byref(ppv)
            )
            assert hr == 0 and ppv.value
            new_cap = ctypes.pythonapi.PyCapsule_New
            new_cap.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_void_p]
            new_cap.restype = ctypes.py_object
            cap = new_cap(ppv.value, b"shell.IShellItem.race", None)

            with from_capsule(cap, name="shell.IShellItem.race", adopt=True) as item:
                sig = (
                    DynComMethodSig()
                    .add_in(DynComType.u32())
                    .add_out(DynComType.co_task_mem_wide_string())
                )
                for _ in range(15):
                    iface = DynComInterface.register_iunknown("IShellItem_Race", IID_ISHELL_ITEM)
                    barrier = threading.Barrier(3)
                    observed: list[DynComMethodHandle] = []
                    obs_lock = threading.Lock()

                    def reader() -> None:
                        barrier.wait(timeout=10)
                        while True:
                            try:
                                handle = iface.method(5)
                            except RuntimeError:
                                continue
                            with obs_lock:
                                observed.append(handle)
                            return

                    readers = [threading.Thread(target=reader) for _ in range(2)]
                    for t in readers:
                        t.start()
                    barrier.wait(timeout=10)
                    iface.add_method_at(5, "GetDisplayName", sig)
                    for t in readers:
                        t.join(timeout=15)

                    assert len(observed) == 2
                    for handle in observed:
                        val = handle.invoke(item, [DynComValue.from_u32(SIGDN_FILESYSPATH)])
                        assert val is not None
                        with val:
                            # If contract lookup had raced empty, to_str() would raise TypeError!
                            assert val.to_str().lower() == r"c:\windows"

    _run_in_thread(worker)


def test_custom_named_capsule_retains_context_until_dealloc():
    def worker() -> None:
        get_ctx = ctypes.pythonapi.PyCapsule_GetContext
        get_ctx.argtypes = [ctypes.py_object]
        get_ctx.restype = ctypes.c_void_p

        get_name = ctypes.pythonapi.PyCapsule_GetName
        get_name.argtypes = [ctypes.py_object]
        get_name.restype = ctypes.c_char_p

        with ComApartment(COINIT_MULTITHREADED):
            with co_get_malloc() as malloc:
                cap = to_capsule(malloc, name="custom.Lifetime.PyCapsule")
                orig_ctx = get_ctx(cap)
                assert orig_ctx is not None and orig_ctx != 0

                with from_capsule(cap, name="custom.Lifetime.PyCapsule", adopt=True):
                    # Context (owning custom name CString) stays attached until cap is GC'd.
                    assert get_ctx(cap) == orig_ctx
                    assert get_name(cap) == b"dynwinrt.com.adopted"
                    assert "dynwinrt.com.adopted" in repr(cap)

                del cap
                gc.collect()

    _run_in_thread(worker)


def test_proxy_impersonation_pins_apartment_during_client_security_query():
    def worker() -> None:
        iunknown = uuid.UUID(IID_IUNKNOWN).bytes_le
        client_security = uuid.UUID("0000013D-0000-0000-C000-000000000046").bytes_le
        refs = 1
        close_errors: list[str] = []
        query_fn = ctypes.WINFUNCTYPE(
            ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p, ctypes.POINTER(ctypes.c_void_p)
        )
        ref_fn = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)

        class VTable(ctypes.Structure):
            _fields_ = [("QueryInterface", query_fn), ("AddRef", ref_fn), ("Release", ref_fn)]

        def query(this: int, iid: int, out: Any) -> int:
            requested = ctypes.string_at(iid, 16)
            if requested == iunknown:
                out[0] = this
                add_ref(this)
                return 0
            out[0] = None
            if requested == client_security:
                try:
                    apartment.close()
                except RuntimeError as exc:
                    close_errors.append(str(exc))
            return E_NOINTERFACE

        def add_ref(this: int) -> int:
            nonlocal refs
            refs += 1
            return refs

        def release(this: int) -> int:
            nonlocal refs
            refs -= 1
            return refs

        vtable = VTable(query_fn(query), ref_fn(add_ref), ref_fn(release))
        obj = ctypes.pointer(vtable)
        with ComApartment(COINIT_APARTMENTTHREADED) as apartment:
            with com_unsafe.borrow_com_pointer(ctypes.addressof(obj), IID_IUNKNOWN) as proxy:
                with pytest.raises(OSError) as failure:
                    com.set_proxy_impersonation(proxy)
                assert failure.value.winerror == E_NOINTERFACE
                assert len(close_errors) == 1
                assert "in flight" in close_errors[0]
                assert apartment.is_active
                with proxy.query_interface(IID_IUNKNOWN) as view:
                    assert not view.is_null()
        assert refs == 1
        assert not apartment.is_active

    _run_in_thread(worker)


def test_com_apartment_reentrant_close_fails_closed_immediately():
    def worker() -> None:
        reentrant_errors: list[BaseException] = []
        apt = ComApartment(COINIT_MULTITHREADED)
        apt.__enter__()

        class _ReentrantHook:
            def __init__(self) -> None:
                self.triggered = False

            def _release_apartment_owner(self) -> None:
                if not self.triggered:
                    self.triggered = True
                    try:
                        apt.close()
                    except BaseException as exc:  # noqa: BLE001
                        reentrant_errors.append(exc)
                        raise

        hook = _ReentrantHook()
        registry = dynwinrt.dynwinrt._dynwinrt_apartment_registry()
        registry[id(hook)] = hook

        with pytest.raises(RuntimeError, match="reenter"):
            apt.close()

        assert len(reentrant_errors) == 1
        assert isinstance(reentrant_errors[0], RuntimeError)
        # Registry hook is now a no-op on retry; apartment closes cleanly.
        assert apt.is_active
        apt.close()
        assert not apt.is_active

    _run_in_thread(worker)


def test_uninitialized_thread_error_info_helpers_preserve_tls():
    # Run in a fresh subprocess so no prior test has initialized an implicit MTA.
    script = """
import ctypes
import uuid
import dynwinrt.com as com
import dynwinrt.com.abi as com_abi

CO_E_NOTINITIALIZED = -2147221008
IID_IERROR_INFO = "1CF2B120-547D-101B-8E65-08002B2BD119"

oleaut32 = ctypes.WinDLL("oleaut32")
oleaut32.CreateErrorInfo.argtypes = [ctypes.POINTER(ctypes.c_void_p)]
oleaut32.CreateErrorInfo.restype = ctypes.c_long
oleaut32.SetErrorInfo.argtypes = [ctypes.c_uint32, ctypes.c_void_p]
oleaut32.SetErrorInfo.restype = ctypes.c_long
cei = ctypes.c_void_p()
assert oleaut32.CreateErrorInfo(ctypes.byref(cei)) == 0 and cei.value

try:
    vtable = ctypes.c_void_p.from_address(cei.value).value
    assert vtable
    qi_fn = ctypes.WINFUNCTYPE(
        ctypes.c_long, ctypes.c_void_p, ctypes.c_void_p, ctypes.POINTER(ctypes.c_void_p)
    )(ctypes.c_void_p.from_address(vtable).value)
    iid_bytes = uuid.UUID(IID_IERROR_INFO).bytes_le
    ei = ctypes.c_void_p()
    assert qi_fn(cei.value, iid_bytes, ctypes.byref(ei)) == 0 and ei.value
    try:
        assert oleaut32.SetErrorInfo(0, ei.value) == 0

        for fn in (
            com.get_error_info,
            com_abi.get_error_info,
            com_abi.co_get_malloc,
            com.get_running_object_table,
            lambda: com.co_get_object("clsid:not-a-guid", "00000000-0000-0000-c000-000000000046"),
            com_abi.create_error_info,
        ):
            try:
                fn()
            except OSError as exc:
                assert exc.winerror == CO_E_NOTINITIALIZED, (fn, exc)
            else:
                raise AssertionError(f"{fn} succeeded on uninitialized thread")

        with com.ComApartment(com.COINIT_MULTITHREADED):
            preserved = com.get_error_info()
            assert preserved is not None, "TLS IErrorInfo was popped on uninitialized thread"
            preserved.release()
    finally:
        release_fn = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)(
            ctypes.c_void_p.from_address(
                ctypes.c_void_p.from_address(ei.value).value
                + 2 * ctypes.sizeof(ctypes.c_void_p)
            ).value
        )
        release_fn(ei.value)
finally:
    release_fn = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)(
        ctypes.c_void_p.from_address(
            ctypes.c_void_p.from_address(cei.value).value
            + 2 * ctypes.sizeof(ctypes.c_void_p)
        ).value
    )
    release_fn(cei.value)
"""
    result = subprocess.run(
        [sys.executable, "-c", script],
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert result.returncode == 0, result.stdout + result.stderr


def test_com_apartment_repr_allowed_cross_thread():
    def worker() -> None:
        with ComApartment(COINIT_MULTITHREADED) as apt:
            other_repr = _run_in_thread(lambda: repr(apt))
            assert "ComApartment(" in other_repr
            assert "active=true" in other_repr

    _run_in_thread(worker)


def test_wheel_contains_com_typing_metadata():
    package_dir = Path(dynwinrt.__file__).parent
    assert (package_dir / "com" / "__init__.py").is_file()
    assert (package_dir / "com" / "__init__.pyi").is_file()
    assert (package_dir / "com" / "_projection.py").is_file()
    assert (package_dir / "com" / "unsafe" / "__init__.py").is_file()
    assert (package_dir / "com" / "unsafe" / "__init__.pyi").is_file()


def test_com_method_handle_scalar_fast_paths_live_and_fail_closed():
    def worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            # 1. Live IShellLinkW scalar getters & setters (u16, i32)
            shell_iface = (
                DynComInterface.register_iunknown("IShellLinkW", IID_ISHELL_LINK_W)
                .add_method_at(12, "GetHotkey", DynComMethodSig().add_out(DynComType.u16()))
                .add_method_at(13, "SetHotkey", DynComMethodSig().add_in(DynComType.u16()))
                .add_method_at(14, "GetShowCmd", DynComMethodSig().add_out(DynComType.i32()))
                .add_method_at(15, "SetShowCmd", DynComMethodSig().add_in(DynComType.i32()))
            )
            with co_create_instance(CLSID_SHELL_LINK, IID_ISHELL_LINK_W, CLSCTX_INPROC_SERVER) as link:
                m_get_hk = shell_iface.method(12)
                m_set_hk = shell_iface.method(13)
                m_get_sc = shell_iface.method(14)
                m_set_sc = shell_iface.method(15)

                m_set_hk.invoke_u16_void(link, 0x0241)
                assert m_get_hk.get_u16(link) == 0x0241
                m_set_sc.invoke_i32_void(link, 3)
                assert m_get_sc.get_i32(link) == 3

                # Fail-closed mismatches on live handles
                with pytest.raises(ValueError):
                    m_get_sc.get_u32(link)
                with pytest.raises(ValueError):
                    m_get_sc.get_win32_bool(link)
                with pytest.raises(ValueError):
                    m_set_sc.invoke_u32_void(link, 3)
                with pytest.raises(TypeError):
                    m_set_sc.invoke_i32_void(link, True)  # type: ignore[arg-type]
                with pytest.raises(OverflowError):
                    m_set_hk.invoke_u16_void(link, 0x10000)

            # 2. Live IMalloc::HeapMinimize() (0-in, 0-out, void return)
            malloc_iface = DynComInterface.register_iunknown(
                "IMalloc", IID_IMALLOC
            ).add_method_at(8, "HeapMinimize", DynComMethodSig().void_return())
            with co_get_malloc() as malloc:
                m_min = malloc_iface.method(8)
                assert m_min.invoke_void(malloc) is None
                with pytest.raises(ValueError):
                    m_min.invoke_void_hr(malloc)

            # 3. Live IStream via CreateStreamOnHGlobal: revert (void_hr), commit (u32_void),
            #    set_size (u64_void), seek (scalar2 -> u64), plus rich IErrorInfo on failure!
            ole32 = ctypes.WinDLL("ole32")
            ole32.CreateStreamOnHGlobal.argtypes = [
                ctypes.c_void_p,
                ctypes.c_int,
                ctypes.POINTER(ctypes.c_void_p),
            ]
            ole32.CreateStreamOnHGlobal.restype = ctypes.c_long
            raw_ptr = ctypes.c_void_p()
            assert ole32.CreateStreamOnHGlobal(None, 1, ctypes.byref(raw_ptr)) == 0
            new_cap = ctypes.pythonapi.PyCapsule_New
            new_cap.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_void_p]
            new_cap.restype = ctypes.py_object
            cap = new_cap(raw_ptr, b"ole32.IStream", None)

            iid_istream = "0000000c-0000-0000-c000-000000000046"
            stream_iface = (
                DynComInterface.register_iunknown("IStream", iid_istream)
                .add_method_at(
                    5,
                    "Seek",
                    DynComMethodSig()
                    .add_in(DynComType.i64())
                    .add_in(DynComType.u32())
                    .add_out(DynComType.u64()),
                )
                .add_method_at(6, "SetSize", DynComMethodSig().add_in(DynComType.u64()))
                .add_method_at(8, "Commit", DynComMethodSig().add_in(DynComType.u32()))
                .add_method_at(9, "Revert", DynComMethodSig())
            )
            icreate = (
                DynComInterface.register_iunknown("ICreateErrorInfo", IID_ICREATE_ERROR_INFO)
                .add_method_at(4, "SetSource", DynComMethodSig().add_in(DynComType.pwstr()))
                .add_method_at(5, "SetDescription", DynComMethodSig().add_in(DynComType.pwstr()))
            )
            with from_capsule(cap, name="ole32.IStream", adopt=True) as stream:
                m_seek = stream_iface.method(5)
                m_set_size = stream_iface.method(6)
                m_commit = stream_iface.method(8)
                m_revert = stream_iface.method(9)

                m_set_size.invoke_u64_void(stream, 64)
                m_commit.invoke_u32_void(stream, 0)
                m_revert.invoke_void_hr(stream)
                assert m_seek.invoke_scalar2(stream, 12, 0) == 12

                # Rich IErrorInfo propagation through fast path on invalid Seek origin (99)
                with create_error_info() as cei:
                    icreate.method(4).invoke(cei, [DynComValue.from_pwstr("DynWinRT.FastSeek")])
                    icreate.method(5).invoke(
                        cei, [DynComValue.from_pwstr("Fast path seek failure detail")]
                    )
                    with cei.query_interface(IID_IERROR_INFO) as ei:
                        set_error_info(ei)
                with pytest.raises(OSError) as exc_info:
                    m_seek.invoke_scalar2(stream, 0, 99)
                assert exc_info.value.winerror == -2147287015  # STG_E_SEEKERROR
                assert "DynWinRT.FastSeek" in str(exc_info.value)
                assert "Fast path seek failure detail" in str(exc_info.value)
                assert get_error_info() is None

    _run_in_thread(worker)


def test_late_apartment_teardown_during_arg_extraction_fails_closed_before_dispatch():
    import collections.abc

    ole32 = ctypes.WinDLL("ole32")
    ole32.CoInitializeEx.argtypes = [ctypes.c_void_p, ctypes.c_uint32]
    ole32.CoInitializeEx.restype = ctypes.c_long
    ole32.CoUninitialize.argtypes = []
    ole32.CoUninitialize.restype = None

    def worker() -> None:
        assert ole32.CoInitializeEx(None, COINIT_APARTMENTTHREADED) == 0
        dispatched = False

        def on_call(slot: int, *args: Any) -> int:
            nonlocal dispatched
            dispatched = True
            return 0

        iid_sink = "8c5d91a0-7f12-432b-b95e-3d8a7e1c4b22"
        iface = (
            DynComInterface.register_iunknown("ILateCheckSink", iid_sink)
            .add_method_at(3, "SetVal", DynComMethodSig().add_in(DynComType.i32()))
            .add_method_at(
                4,
                "AddTwo",
                DynComMethodSig()
                .add_in(DynComType.i64())
                .add_in(DynComType.u32())
                .add_out(DynComType.u64()),
            )
        )
        m_set = iface.method(3)
        m_add = iface.method(4)
        sink_handle = com_abi.create_sink_handle(iface, on_call)
        recv = sink_handle.to_value()
        arg_val = DynComValue.from_i32(42)

        class _UninitSeq(collections.abc.Sequence):  # type: ignore[type-arg]
            def __init__(self, items: list[DynComValue]) -> None:
                self._items = items

            def __len__(self) -> int:
                return len(self._items)

            def __getitem__(self, idx: Any) -> Any:
                if idx == 0:
                    ole32.CoUninitialize()
                return self._items[idx]

        class _UninitIndex:
            def __index__(self) -> int:
                ole32.CoUninitialize()
                return 7

        try:
            # 1. invoke() late owner check catches external CoUninitialize in Sequence.__getitem__
            with pytest.raises(OSError) as exc1:
                m_set.invoke(recv, _UninitSeq([arg_val]))
            assert exc1.value.winerror == -2147024809  # E_INVALIDARG
            assert dispatched is False
            assert ole32.CoInitializeEx(None, COINIT_APARTMENTTHREADED) == 0

            # 2. invoke_all() late owner check catches external CoUninitialize in Sequence.__getitem__
            with pytest.raises(OSError) as exc2:
                m_set.invoke_all(recv, _UninitSeq([arg_val]))
            assert exc2.value.winerror == -2147024809  # E_INVALIDARG
            assert dispatched is False
            assert ole32.CoInitializeEx(None, COINIT_APARTMENTTHREADED) == 0

            # 3. Scalar fast paths parse __index__ BEFORE pinning receiver
            with pytest.raises(RuntimeError, match="owning COM apartment"):
                m_set.invoke_i32_void(recv, _UninitIndex())
            assert dispatched is False
            assert ole32.CoInitializeEx(None, COINIT_APARTMENTTHREADED) == 0

            with pytest.raises(RuntimeError, match="owning COM apartment"):
                m_add.invoke_scalar2(recv, 10, _UninitIndex())
            assert dispatched is False
            assert ole32.CoInitializeEx(None, COINIT_APARTMENTTHREADED) == 0
        finally:
            recv.release()
            sink_handle.dispose()
            ole32.CoUninitialize()

    _run_in_thread(worker)