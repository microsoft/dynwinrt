# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Comprehensive live Windows COM, native ABI fixture, concurrency, reentrancy,
and apartment-drain tests for W7-3 (Phase 1.3 + 1.4): Automation & OLE safe
value types (`DynComVariant`, `DynComSafeArrayBound`, `DynComSafeArray`,
`DynComPropVariant`, `DynComDispatchParams`, `DynComExcepInfo`,
`DynComDispatchInvokeResult`, `DynComStatStg`, `DynComFormatEtc`,
`DynComStgMedium`, `DynComAudioFormat`)."""

from __future__ import annotations

import concurrent.futures
import copy
import ctypes
import gc
import json
import struct
import subprocess
import sys
import threading
import uuid
from collections.abc import Sequence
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
    DynComAudioFormat,
    DynComDispatchInvokeResult,
    DynComDispatchParams,
    DynComExcepInfo,
    DynComFormatEtc,
    DynComNativeStruct,
    DynComPropVariant,
    DynComSafeArray,
    DynComSafeArrayBound,
    DynComStatStg,
    DynComStgMedium,
    DynComVariant,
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
)

# Stock-Windows Classic COM CLSIDs & IIDs
IID_IUNKNOWN = "00000000-0000-0000-C000-000000000046"
IID_IDISPATCH = "00020400-0000-0000-C000-000000000046"
IID_IENUM_VARIANT = "00020404-0000-0000-C000-000000000046"
IID_ISTREAM = "0000000C-0000-0000-C000-000000000046"
IID_ISTORAGE = "0000000B-0000-0000-C000-000000000046"
IID_ILOCKBYTES = "0000000A-0000-0000-C000-000000000046"
IID_IDATAOBJECT = "0000010E-0000-0000-C000-000000000046"
IID_IPROPERTY_STORE = "886D8EEB-8CF2-4446-8D02-CDBA1DBDCF99"

CLSID_SHELL_LINK = "00021401-0000-0000-C000-000000000046"
IID_ISHELL_LINK_W = "000214F9-0000-0000-C000-000000000046"
CLSID_DOM_DOCUMENT_60 = "88D96A05-F192-11D4-A65F-0040963251E5"

S_OK = 0
S_FALSE = 1
DATA_S_SAMEFORMATETC = 0x00040130
E_NOINTERFACE = -2147467262
E_NOTIMPL = -2147467263
E_POINTER = -2147467261
DISP_E_EXCEPTION = -2147352567
DISP_E_TYPEMISMATCH = -2147352571
DISP_E_MEMBERNOTFOUND = -2147352573

DISPATCH_METHOD = 0x1
DISPATCH_PROPERTYGET = 0x2
DISPATCH_PROPERTYPUT = 0x4
DISPID_PROPERTYPUT = -3
DISPID_NEWENUM = -4

STATFLAG_DEFAULT = 0
STATFLAG_NONAME = 1
STGTY_STREAM = 2
STGM_READWRITE = 0x00000002
STGM_SHARE_EXCLUSIVE = 0x00000010
STGM_CREATE = 0x00001000
TYMED_HGLOBAL = 1
TYMED_FILE = 2
TYMED_ISTREAM = 4
GMEM_MOVEABLE = 0x0002

# Architecture-explicit PROPERTYKEY layout (20 bytes, align 4 on x86/x64/arm64)
_PROPERTYKEY_LAYOUT = {
    "size": 20,
    "alignment": 4,
    "fields": [
        {"name": "fmtid", "offset": 0, "count": 1, "type": {"kind": "guid"}},
        {"name": "pid", "offset": 16, "count": 1, "type": {"kind": "u32"}},
    ],
}
PROPERTYKEY_DESCRIPTOR = json.dumps(
    {
        "name": "Windows.Win32.Foundation.PROPERTYKEY",
        "x86": _PROPERTYKEY_LAYOUT,
        "x64": _PROPERTYKEY_LAYOUT,
        "arm64": _PROPERTYKEY_LAYOUT,
    }
)


def _run_in_thread(fn: Any) -> Any:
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


def _make_capsule(raw_ptr: int, name: bytes) -> Any:
    new_cap = ctypes.pythonapi.PyCapsule_New
    new_cap.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_void_p]
    new_cap.restype = ctypes.py_object
    return new_cap(raw_ptr, name, None)


def _iunknown_refcount(raw_ptr: int) -> int:
    vtable_ptr = ctypes.c_void_p.from_address(raw_ptr).value
    assert vtable_ptr
    ptr_size = ctypes.sizeof(ctypes.c_void_p)
    addref_addr = ctypes.c_void_p.from_address(vtable_ptr + 1 * ptr_size).value
    release_addr = ctypes.c_void_p.from_address(vtable_ptr + 2 * ptr_size).value
    assert addref_addr and release_addr
    proto = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)
    proto(addref_addr)(raw_ptr)
    return int(proto(release_addr)(raw_ptr))


def _capsule_raw_ptr(cap: Any, name: bytes = b"dynwinrt.com.IUnknown") -> int:
    get_ptr = ctypes.pythonapi.PyCapsule_GetPointer
    get_ptr.argtypes = [ctypes.py_object, ctypes.c_char_p]
    get_ptr.restype = ctypes.c_void_p
    ptr = get_ptr(cap, name)
    assert ptr
    return int(ptr)


class _GUID_C(ctypes.Structure):
    _fields_ = [
        ("Data1", ctypes.c_uint32),
        ("Data2", ctypes.c_uint16),
        ("Data3", ctypes.c_uint16),
        ("Data4", ctypes.c_ubyte * 8),
    ]

    @classmethod
    def from_str(cls, text: str) -> "_GUID_C":
        u = uuid.UUID(text)
        b = u.bytes_le
        g = cls()
        ctypes.memmove(ctypes.byref(g), b, 16)
        return g

    def to_uuid(self) -> uuid.UUID:
        return uuid.UUID(bytes_le=bytes(self))


class _FORMATETC_C(ctypes.Structure):
    _fields_ = [
        ("cfFormat", ctypes.c_uint16),
        ("ptd", ctypes.c_void_p),
        ("dwAspect", ctypes.c_uint32),
        ("lindex", ctypes.c_int32),
        ("tymed", ctypes.c_uint32),
    ]


class _STGMEDIUM_C(ctypes.Structure):
    _fields_ = [
        ("tymed", ctypes.c_uint32),
        ("hGlobal", ctypes.c_void_p),
        ("pUnkForRelease", ctypes.c_void_p),
    ]


class _EXCEPINFO_C(ctypes.Structure):
    _fields_ = [
        ("wCode", ctypes.c_uint16),
        ("wReserved", ctypes.c_uint16),
        ("bstrSource", ctypes.c_void_p),
        ("bstrDescription", ctypes.c_void_p),
        ("bstrHelpFile", ctypes.c_void_p),
        ("dwHelpContext", ctypes.c_uint32),
        ("pvReserved", ctypes.c_void_p),
        ("pfnDeferredFillIn", ctypes.c_void_p),
        ("scode", ctypes.c_int32),
    ]


class _DISPPARAMS_C(ctypes.Structure):
    _fields_ = [
        ("rgvarg", ctypes.c_void_p),
        ("rgdispidNamedArgs", ctypes.POINTER(ctypes.c_int32)),
        ("cArgs", ctypes.c_uint32),
        ("cNamedArgs", ctypes.c_uint32),
    ]


# ======================================================================
# 1. Surface Partitioning & Zero WinRT Root Leakage
# ======================================================================


def test_phase13_exports_and_winrt_root_isolation():
    automation_ole_classes = {
        "DynComVariant",
        "DynComSafeArrayBound",
        "DynComSafeArray",
        "DynComPropVariant",
        "DynComDispatch",
        "DynComDispatchParams",
        "DynComExcepInfo",
        "DynComDispatchInvokeResult",
        "DynComStatStg",
        "DynComFormatEtc",
        "DynComStgMedium",
        "DynComAudioFormat",
    }

    assert automation_ole_classes.issubset(set(com.__all__))
    assert automation_ole_classes.isdisjoint(set(com_abi.__all__))
    assert automation_ole_classes.isdisjoint(set(com_unsafe.__all__))
    assert automation_ole_classes.isdisjoint(set(dynwinrt.__all__))
    assert automation_ole_classes.isdisjoint(set(dynwinrt.dynwinrt.__all__))
    for name in automation_ole_classes:
        assert hasattr(com, name)
        assert not hasattr(com_abi, name)
        assert not hasattr(com_unsafe, name)
        assert not hasattr(dynwinrt, name)


# ======================================================================
# 2. DynComVariant (scalars, embedded-NUL BSTR, interfaces, SAFEARRAY)
# ======================================================================


def test_variant_scalars_bstr_and_context_manager():
    v_empty = DynComVariant.empty()
    assert v_empty.kind == "empty"
    assert v_empty.vartype == 0
    assert v_empty.to_python() is None
    assert not v_empty.is_released

    v_null = DynComVariant.null()
    assert v_null.kind == "null"
    assert v_null.vartype == 1
    assert v_null.to_python() is None

    int_cases = [
        (DynComVariant.from_i8(-128), "i8", -128),
        (DynComVariant.from_u8(255), "u8", 255),
        (DynComVariant.from_i16(-32768), "i16", -32768),
        (DynComVariant.from_u16(65535), "u16", 65535),
        (DynComVariant.from_i32(-2147483648), "i32", -2147483648),
        (DynComVariant.from_u32(4294967295), "u32", 4294967295),
        (DynComVariant.from_int(-42), "int", -42),
        (DynComVariant.from_uint(42), "uint", 42),
        (DynComVariant.from_i64(-(1 << 63)), "i64", -(1 << 63)),
        (DynComVariant.from_u64((1 << 64) - 1), "u64", (1 << 64) - 1),
    ]
    for var, expected_kind, expected_val in int_cases:
        with var as entered:
            assert entered is var
            assert var.kind == expected_kind
            assert var.to_int() == expected_val
            assert var.to_python() == expected_val
            with pytest.raises(TypeError):
                var.to_str()
        assert var.is_released
        var.release()  # idempotent
        with pytest.raises(RuntimeError):
            var.to_int()

    with DynComVariant.from_f32(1.5) as vf32:
        assert vf32.kind == "f32"
        assert vf32.to_float() == pytest.approx(1.5)
        assert vf32.to_python() == pytest.approx(1.5)

    with DynComVariant.from_f64(3.141592653589793) as vf64:
        assert vf64.kind == "f64"
        assert vf64.to_float() == pytest.approx(3.141592653589793)

    with DynComVariant.from_bool(True) as vb_t, DynComVariant.from_bool(False) as vb_f:
        assert vb_t.kind == "bool" and vb_t.to_bool() is True and vb_t.to_python() is True
        assert vb_f.kind == "bool" and vb_f.to_bool() is False and vb_f.to_python() is False

    # Embedded NUL BSTR preservation
    nul_text = "prefix\x00middle\x00suffix🚀"
    with DynComVariant.from_bstr(nul_text) as vb:
        assert vb.kind == "bstr"
        assert vb.to_str() == nul_text
        assert vb.to_python() == nul_text

    # Strict input validation
    with pytest.raises(TypeError):
        DynComVariant.from_i32(True)
    with pytest.raises(OverflowError):
        DynComVariant.from_f32(1e40)
    with pytest.raises(TypeError):
        DynComVariant.from_bool(1)  # type: ignore[arg-type]
    with pytest.raises(TypeError):
        DynComVariant.from_bstr(b"bytes")  # type: ignore[arg-type]

    # Null interface variants do not require COM apartment
    with DynComVariant.from_unknown(None) as vu, DynComVariant.from_dispatch(None) as vd:
        assert vu.kind == "unknown" and vu.to_interface() is None
        assert vd.kind == "dispatch" and vd.to_interface() is None


def test_variant_automation_scalars_survive_array_and_dispatch_copies():
    parts = (28, True, (1 << 32) - 1, (1 << 64) - 1)
    with (
        DynComVariant.from_date(-1.25) as date,
        DynComVariant.from_currency(-(1 << 63)) as currency,
        DynComVariant.from_decimal(*parts) as decimal,
        DynComVariant.from_error(-1) as error,
        DynComVariant.missing() as missing,
    ):
        assert date.to_date() == -1.25
        assert currency.to_currency() == -(1 << 63)
        assert decimal.to_decimal() == parts
        assert decimal.to_decimal()[1] is True
        assert error.to_error() == -1
        assert missing.to_error() == -2147352572  # DISP_E_PARAMNOTFOUND
        with pytest.raises(TypeError):
            date.to_float()
        with pytest.raises(TypeError):
            currency.to_int()
        with pytest.raises(TypeError):
            error.to_decimal()
        with pytest.raises(TypeError):
            decimal.to_error()
        values = [date, currency, decimal, error, missing]
        with DynComSafeArray.from_variant(values) as array, DynComDispatchParams(values) as params:
            copies = [array.to_variants(), params.arguments()]

    for group in copies:
        assert [v.kind for v in group] == ["date", "currency", "decimal", "error", "error"]
        assert [v.vt for v in group] == [7, 6, 14, 10, 10]
        for item, expected in zip(group, [-1.25, -(1 << 63), parts, -1, -2147352572], strict=True):
            with item:
                assert item.vt == item.vartype
                assert item.to_py() == item.to_python() == expected
    with pytest.raises(RuntimeError):
        decimal.to_decimal()


def test_variant_automation_scalar_validation():
    for invalid in (float("nan"), float("inf"), -657435, 2958466):
        with pytest.raises(OSError):
            DynComVariant.from_date(invalid)
    with pytest.raises(TypeError):
        DynComVariant.from_date(True)
    with pytest.raises(TypeError):
        DynComVariant.from_currency(1.5)  # type: ignore[arg-type]
    with pytest.raises(OverflowError):
        DynComVariant.from_currency(1 << 63)
    with pytest.raises(OSError):
        DynComVariant.from_decimal(29, False, 0, 0)
    with pytest.raises(TypeError):
        DynComVariant.from_decimal(0, 1, 0, 0)  # type: ignore[arg-type]
    with pytest.raises(OverflowError):
        DynComVariant.from_decimal(0, False, 1 << 32, 0)
    with pytest.raises(OverflowError):
        DynComVariant.from_decimal(0, False, 0, -1)
    with pytest.raises(OverflowError):
        DynComVariant.from_error(1 << 31)
    with DynComVariant.from_i32(1) as ordinary:
        for read in (ordinary.to_date, ordinary.to_currency, ordinary.to_decimal, ordinary.to_error):
            with pytest.raises(TypeError):
                read()


# ======================================================================
# 3. DynComSafeArrayBound & DynComSafeArray (1D, multi-dim, BSTR, interfaces)
# ======================================================================


def test_safearray_bounds_scalars_multidim_and_embedded_nul_bstr():
    b1 = DynComSafeArrayBound(-2, 2)
    b2 = DynComSafeArrayBound(5, 3)
    assert b1.lower_bound == -2 and b1.length == 2
    assert b1 == DynComSafeArrayBound(-2, 2)
    assert b1 != b2
    assert hash(b1) == hash(DynComSafeArrayBound(-2, 2))

    # Invalid bounds rejected immediately
    with pytest.raises(OSError):
        DynComSafeArrayBound(2147483647, 2)
    with pytest.raises(OSError):
        DynComSafeArrayBound(-2147483648, 0)

    # 2D signed-bound I32 array
    with DynComSafeArray.from_i32([10, 20, 30, 40, 50, 60], [b1, b2]) as sa2d:
        assert sa2d.element_type == "i32"
        assert sa2d.rank == 2
        assert len(sa2d) == 6
        assert sa2d.bounds == (b1, b2)
        assert sa2d.interface_iid is None
        assert sa2d.to_ints() == [10, 20, 30, 40, 50, 60]
        assert sa2d.to_list() == [10, 20, 30, 40, 50, 60]
        with pytest.raises(TypeError):
            sa2d.to_strings()

        # Roundtrip through DynComVariant.from_safe_array()
        with DynComVariant.from_safe_array(sa2d) as v_sa:
            assert v_sa.kind == "safe_array"
            with v_sa.to_safe_array() as sa_copy:
                assert sa_copy.bounds == (b1, b2)
                assert sa_copy.to_ints() == [10, 20, 30, 40, 50, 60]

    # Embedded-NUL BSTR SAFEARRAY
    with DynComSafeArray.from_bstr(["a\x00b", "", "\x00", "hello"]) as sa_str:
        assert sa_str.element_type == "bstr"
        assert sa_str.to_strings() == ["a\x00b", "", "\x00", "hello"]

    # Reject bare str passed as sequence
    with pytest.raises(TypeError):
        DynComSafeArray.from_bstr("not_a_list")

    # U8 accepts bytes directly
    with DynComSafeArray.from_u8(b"\x01\x02\xff") as sa_u8:
        assert sa_u8.to_ints() == [1, 2, 255]

    # F64, Bool, I64, U64
    with DynComSafeArray.from_f64([1.25, -2.5]) as sa_f:
        assert sa_f.to_floats() == [1.25, -2.5]
    with DynComSafeArray.from_bool([True, False, True]) as sa_b:
        assert sa_b.to_bools() == [True, False, True]
    with DynComSafeArray.from_i64([-(1 << 62), 1 << 62]) as sa_i64:
        assert sa_i64.to_ints() == [-(1 << 62), 1 << 62]
    with DynComSafeArray.from_u64([0, (1 << 64) - 1]) as sa_u64:
        assert sa_u64.to_ints() == [0, (1 << 64) - 1]

    # Nested VT_VARIANT SAFEARRAY
    with (
        DynComVariant.from_i32(7) as v_i,
        DynComVariant.from_bstr("x\x00y") as v_s,
        DynComSafeArray.from_variant([v_i, v_s]) as sa_v,
    ):
        assert sa_v.element_type == "variant"
        elems = sa_v.to_variants()
        try:
            assert len(elems) == 2
            assert elems[0].to_int() == 7
            assert elems[1].to_str() == "x\x00y"
        finally:
            for e in elems:
                e.release()

    # Mismatched bounds length & rank > 8 rejected
    with pytest.raises(OSError):
        DynComSafeArray.from_i32([1, 2], [DynComSafeArrayBound(0, 3)])
    with pytest.raises(OSError):
        DynComSafeArray.from_i32([1], [DynComSafeArrayBound(0, 1)] * 9)


# ======================================================================
# 4. Live Windows IPropertyStore + PROPERTYKEY + DynComPropVariant
# ======================================================================


def test_live_windows_property_store_and_propvariant_roundtrip():
    def worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            # Create a real stock-Windows in-memory IPropertyStore via propsys.dll
            propsys = ctypes.WinDLL("propsys.dll")
            ps_create = propsys.PSCreateMemoryPropertyStore
            ps_create.argtypes = [ctypes.POINTER(_GUID_C), ctypes.POINTER(ctypes.c_void_p)]
            ps_create.restype = ctypes.c_long

            iid_ps = _GUID_C.from_str(IID_IPROPERTY_STORE)
            raw_ps = ctypes.c_void_p(0)
            hr = ps_create(ctypes.byref(iid_ps), ctypes.byref(raw_ps))
            assert hr == S_OK and raw_ps.value

            store_cap = _make_capsule(raw_ps.value, b"dynwinrt.com.IUnknown")
            store = from_capsule(store_cap, IID_IPROPERTY_STORE, adopt=True)

            # Also verify IShellLinkW QI'd to IPropertyStore works!
            shell_link = co_create_instance(CLSID_SHELL_LINK, IID_ISHELL_LINK_W)
            link_store = shell_link.cast(IID_IPROPERTY_STORE)

            pk_ptr_type = DynComType.native_struct_pointer(PROPERTYKEY_DESCRIPTOR)
            pk_val_type = DynComType.native_struct(PROPERTYKEY_DESCRIPTOR)
            ps_iface = (
                DynComInterface.register_iunknown("IPropertyStore", IID_IPROPERTY_STORE)
                .add_method_at(3, "GetCount", DynComMethodSig().add_out(DynComType.u32()))
                .add_method_at(
                    4,
                    "GetAt",
                    DynComMethodSig().add_in(DynComType.u32()).add_out(pk_val_type),
                )
                .add_method_at(
                    5,
                    "GetValue",
                    DynComMethodSig()
                    .add_in(pk_ptr_type)
                    .add_out(DynComType.prop_variant()),
                )
                .add_method_at(
                    6,
                    "SetValue",
                    DynComMethodSig()
                    .add_in(pk_ptr_type)
                    .add_in(DynComType.prop_variant()),
                )
                .add_method_at(7, "Commit", DynComMethodSig())
            )
            m_get_count = ps_iface.method(3)
            m_get_at = ps_iface.method(4)
            m_get_val = ps_iface.method(5)
            m_set_val = ps_iface.method(6)
            m_commit = ps_iface.method(7)

            fmtid = WinGUID.parse("F29F85E0-4FF9-1068-AB91-08002B27B3D9")
            sample_guid = WinGUID.parse("11223344-5566-7788-99AA-BBCCDDEEFF00")

            def make_pk(pid: int) -> DynComNativeStruct:
                pk = DynComNativeStruct(PROPERTYKEY_DESCRIPTOR)
                pk["fmtid"] = fmtid
                pk["pid"] = pid
                return pk

            # Set and roundtrip LPWSTR, UI4, BOOL, FILETIME, CLSID, BLOB, vector<LPWSTR>, EMPTY
            entries = [
                (2, DynComPropVariant.from_str("dynwinrt-title"), "string", "dynwinrt-title"),
                (3, DynComPropVariant.from_u32(4242), "u32", 4242),
                (4, DynComPropVariant.from_bool(True), "bool", True),
                (5, DynComPropVariant.from_filetime(133000000000000000), "filetime", 133000000000000000),
                (6, DynComPropVariant.from_guid(sample_guid), "guid", sample_guid),
                (7, DynComPropVariant.from_blob(bytearray(b"\x01\x02\x03\x04")), "blob", b"\x01\x02\x03\x04"),
                (8, DynComPropVariant.from_str_vector(["alpha", "beta"]), "vector", ["alpha", "beta"]),
                (9, DynComPropVariant.empty(), "empty", None),
            ]
            for pid, pv, expected_kind, expected_py in entries:
                with make_pk(pid) as pk, pv:
                    m_set_val.invoke(
                        store,
                        [
                            DynComValue.from_native_struct(pk),
                            DynComValue.from_prop_variant(pv),
                        ],
                    )
                    out_raw = m_get_val.invoke(store, [DynComValue.from_native_struct(pk)])
                    assert out_raw is not None
                    with out_raw.take_prop_variant() as out_pv:
                        assert out_pv.kind == expected_kind
                        val = out_pv.to_python()
                        if expected_kind == "guid":
                            assert str(val).lower() == str(expected_py).lower()
                        else:
                            assert val == expected_py

            count_val = m_get_count.invoke(store)
            assert count_val is not None and count_val.to_int() >= 7
            at0 = m_get_at.invoke(store, [DynComValue.from_u32(0)])
            assert at0 is not None
            with at0.to_native_struct() as pk0:
                assert str(pk0["fmtid"]).lower() == str(fmtid).lower()
            m_commit.invoke(store)

            # Also set a string property on real IShellLinkW's IPropertyStore (System.Title pid=2)
            with make_pk(2) as pk_title, DynComPropVariant.from_str("LinkTitle") as pv_title:
                m_set_val.invoke(
                    link_store,
                    [
                        DynComValue.from_native_struct(pk_title),
                        DynComValue.from_prop_variant(pv_title),
                    ],
                )
                got = m_get_val.invoke(link_store, [DynComValue.from_native_struct(pk_title)])
                assert got is not None
                with got.take_prop_variant() as got_pv:
                    assert got_pv.to_str() == "LinkTitle"

            link_store.release()
            shell_link.release()
            store.release()

    _run_in_thread(worker)


def test_propvariant_all_vectors_and_validation():
    with DynComPropVariant.from_i8_vector([-5, 127]) as pv:
        assert pv.to_ints() == [-5, 127]
    with DynComPropVariant.from_u8_vector(b"\x01\xff") as pv:
        assert pv.to_ints() == [1, 255]
        assert pv.to_u8_vector() == [1, 255]
        with pytest.raises(TypeError):
            pv.to_i8_vector()
    with DynComPropVariant.from_i16_vector([-1000, 1000]) as pv:
        assert pv.to_ints() == [-1000, 1000]
    with DynComPropVariant.from_u16_vector([0, 65535]) as pv:
        assert pv.to_ints() == [0, 65535]
    with DynComPropVariant.from_i32_vector([-1, 2]) as pv:
        assert pv.to_ints() == [-1, 2]
    with DynComPropVariant.from_u32_vector([3, 4]) as pv:
        assert pv.to_ints() == [3, 4]
    with DynComPropVariant.from_i64_vector([-(1 << 60), 1 << 60]) as pv:
        assert pv.to_ints() == [-(1 << 60), 1 << 60]
    with DynComPropVariant.from_u64_vector([0, (1 << 64) - 1]) as pv:
        assert pv.to_ints() == [0, (1 << 64) - 1]
        assert pv.to_u64_vector() == pv.to_ints()
        with pytest.raises(TypeError):
            pv.to_filetime_vector()
    with DynComPropVariant.from_f32_vector([0.5, -1.5]) as pv:
        assert pv.to_floats() == [0.5, -1.5]
        assert pv.to_f32_vector() == pv.to_floats()
        with pytest.raises(TypeError):
            pv.to_f64_vector()
    with DynComPropVariant.from_f64_vector([1.25, 2.5]) as pv:
        assert pv.to_floats() == [1.25, 2.5]
    with DynComPropVariant.from_bool_vector([True, False]) as pv:
        assert pv.to_bools() == [True, False]
    with DynComPropVariant.from_str_vector([]) as pv:
        assert pv.to_strings() == []
        assert pv.to_str_vector() == []
        with pytest.raises(TypeError):
            pv.to_guid_vector()
    g = uuid.UUID("11223344-5566-7788-99AA-BBCCDDEEFF00")
    with DynComPropVariant.from_guid_vector([g]) as pv:
        guids = pv.to_guids()
        assert len(guids) == 1 and guids[0].to_string().lower() == str(g)
    with DynComPropVariant.from_filetime_vector([100, 200]) as pv:
        assert pv.to_filetimes() == [100, 200]
    with pytest.raises(OverflowError):
        DynComPropVariant.from_i32_vector(range(1 << 32))

    # Embedded NUL in LPWSTR rejected
    with pytest.raises(OSError):
        DynComPropVariant.from_str("bad\x00value")
    with pytest.raises(OSError):
        DynComPropVariant.from_str_vector(["ok", "bad\x00elem"])


# ======================================================================
# 5. Live Windows IStream::Stat -> DynComStatStg (with real pwcsName!)
# ======================================================================


def test_live_windows_istream_stat_and_docfile_named_statstg():
    def worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            ole32 = ctypes.WinDLL("ole32.dll")

            # Part A: CreateStreamOnHGlobal -> write bytes -> Stat(STATFLAG_DEFAULT / NONAME)
            create_stream = ole32.CreateStreamOnHGlobal
            create_stream.argtypes = [
                ctypes.c_void_p,
                ctypes.c_int,
                ctypes.POINTER(ctypes.c_void_p),
            ]
            create_stream.restype = ctypes.c_long

            raw_stream = ctypes.c_void_p(0)
            assert create_stream(None, 1, ctypes.byref(raw_stream)) == S_OK
            stream = from_capsule(
                _make_capsule(raw_stream.value, b"dynwinrt.com.IUnknown"),
                IID_ISTREAM,
                adopt=True,
            )

            istream_iface = (
                DynComInterface.register_iunknown("IStream", IID_ISTREAM)
                .add_method_at(
                    4,
                    "Write",
                    DynComMethodSig()
                    .add_input_buffer(DynComType.u8(), 1, 2, count_in_bytes=True)
                    .add_in(DynComType.u32())
                    .add_out(DynComType.u32()),
                )
                .add_method_at(
                    12,
                    "Stat",
                    DynComMethodSig()
                    .add_out(DynComType.stat_stg())
                    .add_in(DynComType.u32()),
                )
            )
            m_write = istream_iface.method(4)
            m_stat = istream_iface.method(12)

            payload = b"Hello STATSTG from Python!"
            written = m_write.invoke(stream, [DynComValue.from_input_buffer(payload)])
            assert written is not None and written.to_int() == len(payload)

            stat_raw = m_stat.invoke(stream, [DynComValue.from_u32(STATFLAG_NONAME)])
            assert stat_raw is not None
            with stat_raw.take_stat_stg() as st:
                assert st.name is None
                assert st.storage_type == STGTY_STREAM
                assert st.size == len(payload)
                assert isinstance(st.class_id, WinGUID)
                assert not st.is_released
            assert st.is_released
            with pytest.raises(RuntimeError):
                _ = st.size
            stream.release()

            # Part B: StgCreateDocfileOnILockBytes -> IStorage::CreateStream("PyComStatStream")
            # -> IStream::Stat(STATFLAG_DEFAULT) returns a real CoTaskMem pwcsName!
            create_ilb = ole32.CreateILockBytesOnHGlobal
            create_ilb.argtypes = [
                ctypes.c_void_p,
                ctypes.c_int,
                ctypes.POINTER(ctypes.c_void_p),
            ]
            create_ilb.restype = ctypes.c_long

            stg_create = ole32.StgCreateDocfileOnILockBytes
            stg_create.argtypes = [
                ctypes.c_void_p,
                ctypes.c_uint32,
                ctypes.c_uint32,
                ctypes.POINTER(ctypes.c_void_p),
            ]
            stg_create.restype = ctypes.c_long

            raw_ilb = ctypes.c_void_p(0)
            assert create_ilb(None, 1, ctypes.byref(raw_ilb)) == S_OK
            ilb = from_capsule(
                _make_capsule(raw_ilb.value, b"dynwinrt.com.IUnknown"),
                IID_ILOCKBYTES,
                adopt=True,
            )

            raw_stg = ctypes.c_void_p(0)
            mode = STGM_CREATE | STGM_READWRITE | STGM_SHARE_EXCLUSIVE
            assert stg_create(raw_ilb.value, mode, 0, ctypes.byref(raw_stg)) == S_OK
            stg = from_capsule(
                _make_capsule(raw_stg.value, b"dynwinrt.com.IUnknown"),
                IID_ISTORAGE,
                adopt=True,
            )

            istorage_iface = DynComInterface.register_iunknown(
                "IStorage", IID_ISTORAGE
            ).add_method_at(
                3,
                "CreateStream",
                DynComMethodSig()
                .add_in(DynComType.pwstr())
                .add_in(DynComType.u32())
                .add_in(DynComType.u32())
                .add_in(DynComType.u32())
                .add_out(DynComType.interface_type(IID_ISTREAM)),
            )
            m_create_stream = istorage_iface.method(3)
            named_stream = m_create_stream.invoke(
                stg,
                [
                    DynComValue.from_pwstr("PyComStatStream"),
                    DynComValue.from_u32(mode),
                    DynComValue.from_u32(0),
                    DynComValue.from_u32(0),
                ],
            )
            assert named_stream is not None
            m_write.invoke(named_stream, [DynComValue.from_input_buffer(b"12345")])

            named_stat_raw = m_stat.invoke(
                named_stream, [DynComValue.from_u32(STATFLAG_DEFAULT)]
            )
            assert named_stat_raw is not None
            with named_stat_raw.take_stat_stg() as named_stat:
                assert named_stat.name == "PyComStatStream"
                assert named_stat.storage_type == STGTY_STREAM
                assert named_stat.size == 5

            named_stream.release()
            stg.release()
            ilb.release()

    _run_in_thread(worker)


# ======================================================================
# 6. Live Windows IDispatch + IEnumVARIANT (MSXML2.DOMDocument.6.0)
# ======================================================================


def test_dynamic_dispatch_owns_only_temporaries(monkeypatch):
    from dynwinrt.com import _dispatch

    boxed = []
    box = _dispatch._box

    def capture(stack, arg):
        variant = box(stack, arg)
        boxed.append(variant)
        return variant

    monkeypatch.setattr(_dispatch, "_box", capture)

    def worker():
        with (
            ComApartment(COINIT_APARTMENTTHREADED),
            co_create_instance(CLSID_DOM_DOCUMENT_60, IID_IDISPATCH) as raw,
            com.DynComDispatch(raw) as doc,
            DynComVariant.missing() as missing,
            DynComSafeArray.from_i32([1]) as array,
        ):
            with doc.call("loadXML", "<root/>") as loaded:
                assert loaded.to_py() is True
            assert boxed.pop().is_released
            with pytest.raises(OSError) as failure:
                doc.call("createElement", "123 invalid xml tag")
            assert failure.value.hresult < 0
            assert dynwinrt.inspect_error(failure.value).surface == "com"
            assert failure.value.excep_info["description"]
            assert boxed.pop().is_released
            with pytest.raises(OSError) as mismatch:
                doc.put("async", array)
            assert mismatch.value.hresult == DISP_E_TYPEMISMATCH
            assert mismatch.value.arg_err == 0
            assert boxed.pop().is_released
            with pytest.raises(TypeError):
                doc.call("loadXML", missing, None, 1, 2.5, array, raw, [])
            assert boxed[0] is missing and missing.to_error() == -2147352572
            assert len(boxed) == 6 and all(v.is_released for v in boxed[1:])
            assert not array.is_released and not raw.is_released()
            doc.close()
            with pytest.raises(RuntimeError):
                doc.get("xml")

    _run_in_thread(worker)


def test_dispatch_releases_unpublished_result_on_cleanup_failure(monkeypatch):
    pending = []
    take = DynComDispatchInvokeResult.take_result
    close = DynComDispatchInvokeResult.__exit__

    def capture(result):
        pending.append(take(result))
        return pending[-1]

    def fail_cleanup(result, *args):
        close(result, *args)
        raise RuntimeError("injected cleanup failure")

    monkeypatch.setattr(DynComDispatchInvokeResult, "take_result", capture)
    monkeypatch.setattr(DynComDispatchInvokeResult, "__exit__", fail_cleanup)

    def worker():
        with (
            ComApartment(COINIT_APARTMENTTHREADED),
            co_create_instance(CLSID_DOM_DOCUMENT_60, IID_IDISPATCH) as raw,
            com.DynComDispatch(raw) as doc,
        ):
            with pytest.raises(RuntimeError, match="injected cleanup failure"):
                doc.call("createElement", "root")
            assert len(pending) == 1 and pending[0].is_released

    _run_in_thread(worker)


def test_live_windows_msxml_idispatch_and_ienumvariant():
    def worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            doc = co_create_instance(CLSID_DOM_DOCUMENT_60, IID_IDISPATCH)

            idispatch_iface = (
                DynComInterface.register_iunknown("IDispatch", IID_IDISPATCH)
                .add_method_at(
                    5,
                    "GetIDsOfNames",
                    DynComMethodSig()
                    .add_in(DynComType.refiid())
                    .add_input_string_array(2, wide=True)
                    .add_in(DynComType.u32())
                    .add_in(DynComType.u32())
                    .add_caller_output_buffer(DynComType.i32(), 2),
                )
                .add_method_at(
                    6,
                    "Invoke",
                    DynComMethodSig()
                    .add_in(DynComType.i32())
                    .add_in(DynComType.refiid())
                    .add_in(DynComType.u32())
                    .add_in(DynComType.u16())
                    .add_in(DynComType.dispatch_params())
                    .add_optional_out(DynComType.variant())
                    .add_optional_out(DynComType.excep_info())
                    .add_optional_out(DynComType.u32())
                    .capture_dispatch_invoke_hresult(),
                )
            )
            m_get_ids = idispatch_iface.method(5)
            m_invoke = idispatch_iface.method(6)

            iid_null = DynComValue.from_refiid("00000000-0000-0000-0000-000000000000")

            def get_dispid(obj: DynComValue, name: str) -> int:
                out_buf = DynComValue.from_caller_output_buffer(DynComType.i32(), 1)
                res = m_get_ids.invoke(
                    obj,
                    [
                        iid_null,
                        DynComValue.from_wide_string_array([name]),
                        DynComValue.from_u32(0),
                        out_buf,
                    ],
                )
                assert res is not None
                return struct.unpack("<i", res.to_bytes())[0]

            def disp_invoke(
                obj: DynComValue,
                dispid: int,
                flags: int,
                params: DynComDispatchParams,
                *,
                want_result: bool = True,
                want_excep: bool = True,
                want_arg_err: bool = True,
            ) -> DynComDispatchInvokeResult:
                return m_invoke.invoke_dispatch(
                    obj,
                    [
                        DynComValue.from_i32(dispid),
                        iid_null,
                        DynComValue.from_u32(0),
                        DynComValue.from_u16(flags),
                        DynComValue.from_dispatch_params(params),
                        DynComValue.from_bool(want_result),
                        DynComValue.from_bool(want_excep),
                        DynComValue.from_bool(want_arg_err),
                    ],
                )

            # 1. Put property `async = False` using named DISPID_PROPERTYPUT = -3
            dispid_async = get_dispid(doc, "async")
            with (
                DynComVariant.from_bool(False) as v_false,
                DynComDispatchParams([v_false], [DISPID_PROPERTYPUT]) as dp_put,
                disp_invoke(doc, dispid_async, DISPATCH_PROPERTYPUT, dp_put, want_result=False) as res_put,
            ):
                assert res_put.hresult == S_OK
                assert res_put.take_result() is None

            # 2. Call `loadXML("<root><item>one</item><item>two</item></root>")`
            dispid_load = get_dispid(doc, "loadXML")
            xml_text = "<root><item>one</item><item>two</item></root>"
            with (
                DynComVariant.from_bstr(xml_text) as v_xml,
                DynComDispatchParams([v_xml]) as dp_load,
                disp_invoke(doc, dispid_load, DISPATCH_METHOD, dp_load) as res_load,
            ):
                assert res_load.hresult == S_OK
                loaded = res_load.take_result()
                assert loaded is not None
                with loaded:
                    assert loaded.to_bool() is True

            # 3. Get `xml` property -> VT_BSTR
            dispid_xml = get_dispid(doc, "xml")
            with (
                DynComDispatchParams() as dp_empty,
                disp_invoke(doc, dispid_xml, DISPATCH_PROPERTYGET, dp_empty) as res_xml,
            ):
                assert res_xml.hresult == S_OK
                xml_var = res_xml.take_result()
                assert xml_var is not None
                with xml_var:
                    assert "<item>one</item>" in xml_var.to_str()

            # 4. Walk documentElement -> childNodes -> _newEnum -> IEnumVARIANT::Next!
            dispid_doc_elem = get_dispid(doc, "documentElement")
            with (
                DynComDispatchParams() as dp_empty,
                disp_invoke(doc, dispid_doc_elem, DISPATCH_PROPERTYGET, dp_empty) as res_elem,
            ):
                assert res_elem.hresult == S_OK
                elem_var = res_elem.take_result()
                assert elem_var is not None
                with elem_var:
                    assert elem_var.kind == "dispatch"
                    elem_unk = elem_var.to_interface()
                    assert elem_unk is not None
                    root_elem = elem_unk.cast(IID_IDISPATCH)
                    elem_unk.release()

            dispid_children = get_dispid(root_elem, "childNodes")
            with (
                DynComDispatchParams() as dp_empty,
                disp_invoke(root_elem, dispid_children, DISPATCH_PROPERTYGET, dp_empty) as res_ch,
            ):
                assert res_ch.hresult == S_OK
                ch_var = res_ch.take_result()
                assert ch_var is not None
                with ch_var:
                    ch_unk = ch_var.to_interface()
                    assert ch_unk is not None
                    node_list = ch_unk.cast(IID_IDISPATCH)
                    ch_unk.release()

            with (
                DynComDispatchParams() as dp_empty,
                disp_invoke(node_list, DISPID_NEWENUM, DISPATCH_PROPERTYGET, dp_empty) as res_enum,
            ):
                assert res_enum.hresult == S_OK
                enum_var = res_enum.take_result()
                assert enum_var is not None
                with enum_var:
                    enum_unk = enum_var.to_interface()
                    assert enum_unk is not None

            ienum_var = enum_unk.cast(IID_IENUM_VARIANT)
            ienum_iface = DynComInterface.register_iunknown(
                "IEnumVARIANT", IID_IENUM_VARIANT
            ).add_method_at(
                3,
                "Next",
                DynComMethodSig()
                .add_in(DynComType.u32())
                .add_enumerator_next_buffer(DynComType.variant(), 0, 2)
                .add_optional_out(DynComType.u32())
                .enumerator_next_hresult(3),
            )
            m_next = ienum_iface.method(3)
            hr_val, items_buf = m_next.invoke_all(
                ienum_var,
                [
                    DynComValue.from_enumerator_output_buffer(DynComType.variant(), 4),
                    DynComValue.from_bool(True),
                ],
            )
            assert hr_val.to_hresult() in (S_OK, S_FALSE)
            variants = items_buf.take_variant_list()
            assert len(variants) == 2
            texts = []
            for v in variants:
                with v:
                    assert v.kind == "dispatch"
                    node_unk = v.to_interface()
                    assert node_unk is not None
                    node = node_unk.cast(IID_IDISPATCH)
                    node_unk.release()
                    dispid_text = get_dispid(node, "text")
                    with (
                        DynComDispatchParams() as dp_empty,
                        disp_invoke(node, dispid_text, DISPATCH_PROPERTYGET, dp_empty) as r_txt,
                    ):
                        assert r_txt.hresult == S_OK
                        tv = r_txt.take_result()
                        assert tv is not None
                        with tv:
                            texts.append(tv.to_str())
                    node.release()
            assert texts == ["one", "two"]

            # 5. Trigger real DISP_E_MEMBERNOTFOUND on live IDispatch::Invoke
            with (
                DynComDispatchParams() as dp_empty,
                disp_invoke(doc, 0x7FFF0001, DISPATCH_METHOD, dp_empty) as res_bad,
            ):
                assert res_bad.hresult == DISP_E_MEMBERNOTFOUND
                with pytest.raises(OSError) as exc_info:
                    res_bad.raise_for_hresult()
                assert exc_info.value.winerror == DISP_E_MEMBERNOTFOUND

            ienum_var.release()
            enum_unk.release()
            node_list.release()
            root_elem.release()
            doc.release()

    _run_in_thread(worker)


# ======================================================================
# 7. ABI-Complete Native COM Fixtures: IDataObject, AudioFormat,
#    IDispatch (DISP_E_EXCEPTION + deferred fill), & SafeArray interfaces
# ======================================================================


def test_idataobject_getdata_getdatahere_canonical_and_setdata():
    ole32 = ctypes.WinDLL("ole32.dll")
    ole32.CreateStreamOnHGlobal.argtypes = [
        ctypes.c_void_p, ctypes.c_int, ctypes.POINTER(ctypes.c_void_p),
    ]
    ole32.CreateStreamOnHGlobal.restype = ctypes.c_long
    ole32.CoTaskMemAlloc.argtypes = [ctypes.c_size_t]
    ole32.CoTaskMemAlloc.restype = ctypes.c_void_p
    oleaut32 = ctypes.WinDLL("oleaut32.dll")
    kernel32 = ctypes.WinDLL("kernel32.dll")
    kernel32.GlobalAlloc.argtypes = [ctypes.c_uint32, ctypes.c_size_t]
    kernel32.GlobalAlloc.restype = ctypes.c_void_p
    kernel32.GlobalLock.argtypes = [ctypes.c_void_p]
    kernel32.GlobalLock.restype = ctypes.c_void_p
    kernel32.GlobalUnlock.argtypes = [ctypes.c_void_p]
    kernel32.GlobalUnlock.restype = ctypes.c_int
    kernel32.GlobalSize.argtypes = [ctypes.c_void_p]
    kernel32.GlobalSize.restype = ctypes.c_size_t
    kernel32.GlobalFree.argtypes = [ctypes.c_void_p]
    kernel32.GlobalFree.restype = ctypes.c_void_p
    _ = oleaut32

    def worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            QI_FN = ctypes.WINFUNCTYPE(
                ctypes.c_long, ctypes.c_void_p, ctypes.POINTER(_GUID_C), ctypes.POINTER(ctypes.c_void_p)
            )
            ADDREF_FN = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)
            RELEASE_FN = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)
            GETDATA_FN = ctypes.WINFUNCTYPE(
                ctypes.c_long, ctypes.c_void_p, ctypes.POINTER(_FORMATETC_C), ctypes.POINTER(_STGMEDIUM_C)
            )
            QUERY_FN = ctypes.WINFUNCTYPE(
                ctypes.c_long, ctypes.c_void_p, ctypes.POINTER(_FORMATETC_C)
            )
            CANON_FN = ctypes.WINFUNCTYPE(
                ctypes.c_long, ctypes.c_void_p, ctypes.POINTER(_FORMATETC_C), ctypes.POINTER(_FORMATETC_C)
            )
            SETDATA_FN = ctypes.WINFUNCTYPE(
                ctypes.c_long, ctypes.c_void_p, ctypes.POINTER(_FORMATETC_C), ctypes.POINTER(_STGMEDIUM_C), ctypes.c_int32
            )
            NOTIMPL_2 = ctypes.WINFUNCTYPE(ctypes.c_long, ctypes.c_void_p, ctypes.c_uint32, ctypes.c_void_p)
            NOTIMPL_4 = ctypes.WINFUNCTYPE(ctypes.c_long, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_uint32, ctypes.c_void_p, ctypes.c_void_p)
            NOTIMPL_1 = ctypes.WINFUNCTYPE(ctypes.c_long, ctypes.c_void_p, ctypes.c_uint32)
            NOTIMPL_1P = ctypes.WINFUNCTYPE(ctypes.c_long, ctypes.c_void_p, ctypes.c_void_p)

            class DataObjVtbl(ctypes.Structure):
                _fields_ = [
                    ("QueryInterface", QI_FN),
                    ("AddRef", ADDREF_FN),
                    ("Release", RELEASE_FN),
                    ("GetData", GETDATA_FN),
                    ("GetDataHere", GETDATA_FN),
                    ("QueryGetData", QUERY_FN),
                    ("GetCanonicalFormatEtc", CANON_FN),
                    ("SetData", SETDATA_FN),
                    ("EnumFormatEtc", NOTIMPL_2),
                    ("DAdvise", NOTIMPL_4),
                    ("DUnadvise", NOTIMPL_1),
                    ("EnumDAdvise", NOTIMPL_1P),
                ]

            class DataObj(ctypes.Structure):
                _fields_ = [("lpVtbl", ctypes.POINTER(DataObjVtbl))]

            state: dict[str, Any] = {
                "refcount": 1,
                "last_hglobal": 0,
                "replaced_hglobal": 0,
                "set_data_bytes": b"",
                "set_data_frelease": None,
            }

            def qi(this: Any, riid: Any, ppv: Any) -> int:
                if not ppv:
                    return E_POINTER
                target = riid.contents.to_uuid()
                if target in (uuid.UUID(IID_IUNKNOWN), uuid.UUID(IID_IDATAOBJECT)):
                    state["refcount"] += 1
                    ppv[0] = this
                    return S_OK
                ppv[0] = 0
                return E_NOINTERFACE

            def addref(this: Any) -> int:
                state["refcount"] += 1
                return state["refcount"]

            def release(this: Any) -> int:
                state["refcount"] -= 1
                return state["refcount"]

            def get_data(this: Any, fmt_p: Any, med_p: Any) -> int:
                # The hGlobal field occupies the same union slot as pstm/lpszFileName.
                tymed = fmt_p.contents.tymed
                if tymed == TYMED_ISTREAM:
                    stream = ctypes.c_void_p()
                    hr = ole32.CreateStreamOnHGlobal(None, 1, ctypes.byref(stream))
                    if hr:
                        return hr
                    med_p.contents.tymed = tymed
                    med_p.contents.hGlobal = stream.value
                    return S_OK
                if tymed == TYMED_FILE:
                    path = ctypes.create_unicode_buffer(state["file_path"])
                    ptr = ole32.CoTaskMemAlloc(ctypes.sizeof(path))
                    if not ptr:
                        return E_POINTER
                    ctypes.memmove(ptr, path, ctypes.sizeof(path))
                    med_p.contents.tymed = tymed
                    med_p.contents.hGlobal = ptr
                    return S_OK
                payload = b"OLE-HGLOBAL!"
                h = kernel32.GlobalAlloc(GMEM_MOVEABLE, len(payload))
                ptr = kernel32.GlobalLock(h)
                ctypes.memmove(ptr, payload, len(payload))
                kernel32.GlobalUnlock(h)
                state["last_hglobal"] = h
                med_p.contents.tymed = TYMED_HGLOBAL
                med_p.contents.hGlobal = h
                med_p.contents.pUnkForRelease = None
                return S_OK

            def get_data_here(this: Any, fmt_p: Any, med_p: Any) -> int:
                if fmt_p.contents.cfFormat == 99:
                    # Misbehave: replace caller's HGLOBAL
                    other = kernel32.GlobalAlloc(GMEM_MOVEABLE, 4)
                    state["replaced_hglobal"] = other
                    med_p.contents.hGlobal = other
                    return S_OK
                h = med_p.contents.hGlobal
                ptr = kernel32.GlobalLock(h)
                ctypes.memmove(ptr, b"WXYZ", 4)
                kernel32.GlobalUnlock(h)
                return S_OK

            def canonical(this: Any, in_p: Any, out_p: Any) -> int:
                if in_p.contents.cfFormat == 13:
                    return DATA_S_SAMEFORMATETC
                out_p.contents.cfFormat = 1
                out_p.contents.ptd = None
                out_p.contents.dwAspect = 1
                out_p.contents.lindex = -1
                out_p.contents.tymed = 0  # ignored on S_OK canonicalization
                return S_OK

            def set_data(this: Any, fmt_p: Any, med_p: Any, f_release: int) -> int:
                h = med_p.contents.hGlobal
                state["set_data_frelease"] = f_release
                if med_p.contents.tymed == TYMED_FILE:
                    state["set_path"] = ctypes.wstring_at(h)
                    return S_OK
                if med_p.contents.tymed == TYMED_ISTREAM:
                    state["stream_refs"] = _iunknown_refcount(h)
                    return S_OK
                sz = kernel32.GlobalSize(h)
                ptr = kernel32.GlobalLock(h)
                state["set_data_bytes"] = ctypes.string_at(ptr, sz)
                kernel32.GlobalUnlock(h)
                return S_OK

            vtbl = DataObjVtbl(
                QI_FN(qi),
                ADDREF_FN(addref),
                RELEASE_FN(release),
                GETDATA_FN(get_data),
                GETDATA_FN(get_data_here),
                QUERY_FN(lambda _t, _f: S_OK),
                CANON_FN(canonical),
                SETDATA_FN(set_data),
                NOTIMPL_2(lambda _t, _a, _b: E_NOTIMPL),
                NOTIMPL_4(lambda _t, _a, _b, _c, _d: E_NOTIMPL),
                NOTIMPL_1(lambda _t, _a: E_NOTIMPL),
                NOTIMPL_1P(lambda _t, _a: E_NOTIMPL),
            )
            obj = DataObj(ctypes.pointer(vtbl))
            com_obj = from_capsule(
                _make_capsule(ctypes.addressof(obj), b"dynwinrt.com.IUnknown"),
                IID_IDATAOBJECT,
                adopt=True,
            )

            idata_iface = (
                DynComInterface.register_iunknown("IDataObject", IID_IDATAOBJECT)
                .add_method_at(
                    3,
                    "GetData",
                    DynComMethodSig()
                    .add_in(DynComType.format_etc())
                    .add_out(DynComType.stg_medium()),
                )
                .add_method_at(
                    4,
                    "GetDataHere",
                    DynComMethodSig()
                    .add_in(DynComType.format_etc())
                    .add_in_out(DynComType.stg_medium()),
                )
                .add_method_at(
                    6,
                    "GetCanonicalFormatEtc",
                    DynComMethodSig()
                    .add_in(DynComType.format_etc())
                    .add_out(DynComType.format_etc())
                    .semantic_hresult()
                    .canonical_format_etc_result(0, 1),
                )
                .add_method_at(
                    7,
                    "SetData",
                    DynComMethodSig()
                    .add_in(DynComType.format_etc())
                    .add_in(DynComType.stg_medium())
                    .add_in(DynComType.win32_bool()),
                )
            )
            m_get_data = idata_iface.method(3)
            m_get_data_here = idata_iface.method(4)
            m_canonical = idata_iface.method(6)
            m_set_data = idata_iface.method(7)

            def send(fmt: DynComFormatEtc, medium: DynComStgMedium) -> None:
                state["set_data_frelease"] = None
                m_set_data.invoke(com_obj, [
                    DynComValue.from_format_etc(fmt),
                    DynComValue.from_stg_medium(medium),
                    DynComValue.from_win32_bool(False),
                ])
                assert state["set_data_frelease"] == 0

            path = Path.cwd() / f"dynwinrt-{uuid.uuid4()}-文件.txt"
            state["file_path"] = str(path)
            try:
                path.touch(exist_ok=False)
                with DynComFormatEtc.file(13) as fmt:
                    assert fmt.tymed == TYMED_FILE
                    out = m_get_data.invoke(com_obj, [DynComValue.from_format_etc(fmt)])
                    with out.take_stg_medium() as medium:
                        assert medium.tymed == TYMED_FILE and medium.file_path == str(path)
                        with pytest.raises(OSError):
                            medium.to_bytes()
                        send(fmt, medium)
                        assert state["set_path"] == str(path) and path.exists()
                    assert not path.exists()
                    path.touch(exist_ok=False)
                    with DynComStgMedium.from_owned_file(str(path)) as medium:
                        assert medium.file_path == str(path)
                    assert not path.exists()
            finally:
                path.unlink(missing_ok=True)

            with DynComFormatEtc.stream(13) as fmt:
                assert fmt.tymed == TYMED_ISTREAM
                out = m_get_data.invoke(com_obj, [DynComValue.from_format_etc(fmt)])

                def foreign_take() -> None:
                    with pytest.raises(RuntimeError, match="owning COM apartment thread"):
                        out.take_stg_medium()

                _run_in_thread(foreign_take)
                with out.take_stg_medium() as medium:
                    assert medium.tymed == TYMED_ISTREAM
                    with pytest.raises(OSError):
                        _ = medium.file_path
                    stream = medium.to_stream()
                held = DynComStgMedium.from_stream(stream)
                alias = DynComValue.from_stg_medium(held)
                stream.release()
                send(fmt, held)
                assert state["stream_refs"] >= 1

                def foreign_access() -> None:
                    for op in (held.to_stream, held.release, alias.release,
                               lambda: DynComValue.from_stg_medium(held)):
                        with pytest.raises(RuntimeError, match="owning COM apartment thread"):
                            op()

                _run_in_thread(foreign_access)
                with held.to_stream() as extracted:
                    cap = to_capsule(extracted)
                    ptr = _capsule_raw_ptr(cap)
                    baseline = _iunknown_refcount(ptr)
                    pending = [DynComStgMedium.from_stream(extracted)]
                    _run_in_thread(pending.clear)
                    assert _iunknown_refcount(ptr) > baseline
                    send(fmt, held)
                    assert _iunknown_refcount(ptr) == baseline
                    del cap
                with pytest.raises(OSError):
                    DynComStgMedium.from_stream(com_obj)

            with DynComFormatEtc.hglobal(13) as fmt13:
                assert fmt13.clipboard_format == 13
                assert fmt13.aspect == 1
                assert fmt13.index == -1
                assert fmt13.tymed == TYMED_HGLOBAL
                assert fmt13 == DynComFormatEtc.hglobal(13, 1, -1)

                # GetData copies HGLOBAL bytes and runs ReleaseStgMedium
                gd_raw = m_get_data.invoke(com_obj, [DynComValue.from_format_etc(fmt13)])
                assert gd_raw is not None
                with gd_raw.take_stg_medium() as med:
                    assert med.tymed == TYMED_HGLOBAL
                    assert med.to_bytes() == b"OLE-HGLOBAL!"
                assert kernel32.GlobalSize(state["last_hglobal"]) == 0

                # GetDataHere borrows caller-owned HGLOBAL storage without replacement
                with DynComStgMedium.hglobal(b"\x00\x00\x00\x00") as caller_med:
                    gdh_raw = m_get_data_here.invoke(
                        com_obj,
                        [
                            DynComValue.from_format_etc(fmt13),
                            DynComValue.from_stg_medium(caller_med),
                        ],
                    )
                    assert gdh_raw is not None
                    with gdh_raw.take_stg_medium() as filled:
                        assert filled.to_bytes() == b"WXYZ"

                # GetDataHere rejects callee replacement of caller's HGLOBAL
                with (
                    DynComFormatEtc.hglobal(99) as bad_fmt,
                    DynComStgMedium.hglobal(b"\x00\x00\x00\x00") as caller_med2,
                ):
                    with pytest.raises(OSError, match="replaced by the callee"):
                        m_get_data_here.invoke(
                            com_obj,
                            [
                                DynComValue.from_format_etc(bad_fmt),
                                DynComValue.from_stg_medium(caller_med2),
                            ],
                        )
                    if state["replaced_hglobal"]:
                        kernel32.GlobalFree(state["replaced_hglobal"])

                # GetCanonicalFormatEtc: DATA_S_SAMEFORMATETC preserves input
                hr_same, out_same = m_canonical.invoke_all(
                    com_obj, [DynComValue.from_format_etc(fmt13)]
                )
                assert hr_same.to_hresult() == DATA_S_SAMEFORMATETC
                with out_same.take_format_etc() as canon_same:
                    assert canon_same == fmt13

                # GetCanonicalFormatEtc: S_OK ignores returned tymed=0 and keeps TYMED_HGLOBAL
                with DynComFormatEtc.hglobal(7) as fmt7:
                    hr_ok, out_ok = m_canonical.invoke_all(
                        com_obj, [DynComValue.from_format_etc(fmt7)]
                    )
                    assert hr_ok.to_hresult() == S_OK
                    with out_ok.take_format_etc() as canon_ok:
                        assert canon_ok.clipboard_format == 1
                        assert canon_ok.tymed == TYMED_HGLOBAL

                # SetData with fRelease=False (borrowed caller storage)
                with DynComStgMedium.hglobal(bytearray(b"SETDATA")) as send_med:
                    m_set_data.invoke(
                        com_obj,
                        [
                            DynComValue.from_format_etc(fmt13),
                            DynComValue.from_stg_medium(send_med),
                            DynComValue.from_win32_bool(False),
                        ],
                    )
                assert state["set_data_bytes"] == b"SETDATA"
                assert state["set_data_frelease"] == 0

            com_obj.release()
            assert state["refcount"] == 0
        assert held.is_released and alias.is_released()

    _run_in_thread(worker)


def test_format_etc_stg_medium_and_audio_format_validation_and_roundtrip():
    # FormatEtc validation
    with pytest.raises(OSError):
        DynComFormatEtc.hglobal(0)
    with pytest.raises(OSError):
        DynComFormatEtc.hglobal(13, 3)  # multiple DVASPECT bits
    with pytest.raises(TypeError):
        DynComFormatEtc.hglobal(True)

    # StgMedium validation
    with pytest.raises(OSError):
        DynComStgMedium.from_owned_file("relative.txt")
    with pytest.raises(OSError):
        DynComStgMedium.hglobal(b"")

    # AudioFormat PCM + WAVEFORMATEXTENSIBLE + validation
    with DynComAudioFormat.pcm(2, 48_000, 16) as pcm:
        assert pcm.format_tag == 1
        assert pcm.channels == 2
        assert pcm.samples_per_second == 48_000
        assert pcm.average_bytes_per_second == 192_000
        assert pcm.block_align == 4
        assert pcm.bits_per_sample == 16
        assert pcm.extra_data == b""
        raw = pcm.to_bytes()
        assert len(raw) == 18
        with DynComAudioFormat.from_bytes(memoryview(raw)) as rt:
            assert rt.to_bytes() == raw

    # WAVEFORMATEXTENSIBLE (0xFFFE) with 22-byte extension
    ext = bytes(range(22))
    with DynComAudioFormat.wave_format_ex(0xFFFE, 2, 48_000, 384_000, 8, 32, ext) as wfext:
        assert wfext.format_tag == 0xFFFE
        assert wfext.extra_data == ext
        assert len(wfext.to_bytes()) == 40

    # Validation rejections
    with pytest.raises(OSError):
        DynComAudioFormat.pcm(0, 48_000, 16)
    with pytest.raises(OSError):
        DynComAudioFormat.pcm(2, 48_000, 12)  # not multiple of 8
    with pytest.raises(OSError):
        DynComAudioFormat.from_bytes(b"\x00" * 17)
    with pytest.raises(OSError):
        DynComAudioFormat.wave_format_ex(0xFFFE, 2, 48_000, 384_000, 8, 32, b"\x00" * 10)

    # Native fixture exercising CoTaskMem WAVEFORMATEX output + nullable input
    def worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            ole32 = ctypes.WinDLL("ole32.dll")
            ole32.CoTaskMemAlloc.argtypes = [ctypes.c_size_t]
            ole32.CoTaskMemAlloc.restype = ctypes.c_void_p

            IID_AUDIO_TEST = "AA112233-4455-6677-8899-AABBCCDDEEFF"
            QI_FN = ctypes.WINFUNCTYPE(
                ctypes.c_long, ctypes.c_void_p, ctypes.POINTER(_GUID_C), ctypes.POINTER(ctypes.c_void_p)
            )
            ADDREF_FN = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)
            RELEASE_FN = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)
            GET_FMT_FN = ctypes.WINFUNCTYPE(
                ctypes.c_long, ctypes.c_void_p, ctypes.POINTER(ctypes.c_void_p)
            )
            RECORD_FN = ctypes.WINFUNCTYPE(ctypes.c_long, ctypes.c_void_p, ctypes.c_void_p)

            class AudioVtbl(ctypes.Structure):
                _fields_ = [
                    ("QueryInterface", QI_FN),
                    ("AddRef", ADDREF_FN),
                    ("Release", RELEASE_FN),
                    ("GetMixFormat", GET_FMT_FN),
                    ("Record", RECORD_FN),
                ]

            class AudioObj(ctypes.Structure):
                _fields_ = [("lpVtbl", ctypes.POINTER(AudioVtbl))]

            state: dict[str, Any] = {"refcount": 1, "saw_null": None, "saw_rate": None}

            def qi(this: Any, riid: Any, ppv: Any) -> int:
                target = riid.contents.to_uuid()
                if target in (uuid.UUID(IID_IUNKNOWN), uuid.UUID(IID_AUDIO_TEST)):
                    state["refcount"] += 1
                    ppv[0] = this
                    return S_OK
                ppv[0] = 0
                return E_NOINTERFACE

            def addref(_t: Any) -> int:
                state["refcount"] += 1
                return state["refcount"]

            def release(_t: Any) -> int:
                state["refcount"] -= 1
                return state["refcount"]

            def get_mix(_t: Any, out_pp: Any) -> int:
                data = DynComAudioFormat.pcm(2, 44_100, 16).to_bytes()
                mem = ole32.CoTaskMemAlloc(len(data))
                ctypes.memmove(mem, data, len(data))
                out_pp[0] = mem
                return S_OK

            def record(_t: Any, fmt_ptr: Any) -> int:
                state["saw_null"] = fmt_ptr is None or fmt_ptr == 0
                if not state["saw_null"]:
                    hdr = ctypes.string_at(fmt_ptr, 18)
                    state["saw_rate"] = struct.unpack_from("<I", hdr, 4)[0]
                return S_OK

            vtbl = AudioVtbl(
                QI_FN(qi),
                ADDREF_FN(addref),
                RELEASE_FN(release),
                GET_FMT_FN(get_mix),
                RECORD_FN(record),
            )
            obj = AudioObj(ctypes.pointer(vtbl))
            com_obj = from_capsule(
                _make_capsule(ctypes.addressof(obj), b"dynwinrt.com.IUnknown"),
                IID_AUDIO_TEST,
                adopt=True,
            )

            iface = (
                DynComInterface.register_iunknown("ITestAudio", IID_AUDIO_TEST)
                .add_method_at(
                    3,
                    "GetMixFormat",
                    DynComMethodSig().add_out(DynComType.audio_format()),
                )
                .add_method_at(
                    4,
                    "Record",
                    DynComMethodSig().add_nullable_in(DynComType.audio_format()),
                )
            )
            raw_af = iface.method(3).invoke(com_obj)
            assert raw_af is not None
            with raw_af.take_audio_format() as af:
                assert af.channels == 2 and af.samples_per_second == 44_100

            # Nullable audio_format input: explicit NULL passes native NULL
            iface.method(4).invoke(com_obj, [DynComValue.null_value()])
            assert state["saw_null"] is True

            # Non-null audio_format input passes real WAVEFORMATEX bytes
            with DynComAudioFormat.pcm(1, 96_000, 24) as hi_res:
                iface.method(4).invoke(com_obj, [DynComValue.from_audio_format(hi_res)])
            assert state["saw_null"] is False
            assert state["saw_rate"] == 96_000

            com_obj.release()
            assert state["refcount"] == 0

    _run_in_thread(worker)


# ======================================================================
# 8. Concurrency, Reentrancy & ComApartment.__exit__ Deterministic Drain
# ======================================================================


def test_reentrant_python_coercions_never_deadlock_automation_mutexes():
    # Custom __index__ / __float__ / Sequence that inspect and release live objects
    with (
        DynComVariant.from_i32(1) as existing_var,
        DynComPropVariant.from_i32(2) as existing_pv,
        DynComFormatEtc.hglobal(13) as existing_fe,
        DynComAudioFormat.pcm(2, 48_000, 16) as existing_af,
    ):
        reentered = {"count": 0}

        class ReentrantInt:
            def __init__(self, val: int) -> None:
                self._val = val

            def __index__(self) -> int:
                reentered["count"] += 1
                assert existing_var.to_int() == 1
                assert existing_pv.to_int() == 2
                assert existing_fe.clipboard_format == 13
                assert existing_af.channels == 2
                return self._val

        class ReentrantSeq(Sequence[Any]):
            def __init__(self, items: list[Any]) -> None:
                self._items = items

            def __len__(self) -> int:
                assert existing_var.vartype == 3
                return len(self._items)

            def __getitem__(self, idx: int) -> Any:
                assert existing_pv.vartype == 3
                return self._items[idx]

        with DynComVariant.from_i32(ReentrantInt(99)) as v_new:
            assert v_new.to_int() == 99
        with DynComSafeArray.from_i32(ReentrantSeq([ReentrantInt(5), ReentrantInt(6)])) as sa_new:
            assert sa_new.to_ints() == [5, 6]
        with DynComPropVariant.from_i32_vector(ReentrantSeq([ReentrantInt(7)])) as pv_new:
            assert pv_new.to_ints() == [7]
        with DynComDispatchParams(
            ReentrantSeq([existing_var]), ReentrantSeq([ReentrantInt(42)])
        ) as dp_new:
            assert dp_new.argument_count == 1
            assert dp_new.named_dispids == (42,)
        with DynComFormatEtc.hglobal(ReentrantInt(13), ReentrantInt(1), ReentrantInt(-1)) as fe_new:
            assert fe_new.clipboard_format == 13
        with DynComAudioFormat.pcm(
            ReentrantInt(2), ReentrantInt(48_000), ReentrantInt(16)
        ) as af_new:
            assert af_new.samples_per_second == 48_000
        assert reentered["count"] >= 8


def test_concurrent_release_rejected_during_inflight_native_invocation():
    """Verify RAII leases reject concurrent .release() on Automation/OLE values
    while a detached native COM call is actively executing."""

    def worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            IID_LEASE_TEST = "BB112233-4455-6677-8899-AABBCCDDEEFF"
            QI_FN = ctypes.WINFUNCTYPE(
                ctypes.c_long, ctypes.c_void_p, ctypes.POINTER(_GUID_C), ctypes.POINTER(ctypes.c_void_p)
            )
            ADDREF_FN = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)
            RELEASE_FN = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)
            HOLD_FN = ctypes.WINFUNCTYPE(
                ctypes.c_long,
                ctypes.c_void_p,
                ctypes.c_void_p,
                ctypes.c_void_p,
                ctypes.c_void_p,
                ctypes.c_void_p,
                ctypes.c_void_p,
            )

            class LeaseVtbl(ctypes.Structure):
                _fields_ = [
                    ("QueryInterface", QI_FN),
                    ("AddRef", ADDREF_FN),
                    ("Release", RELEASE_FN),
                    ("Hold", HOLD_FN),
                ]

            class LeaseObj(ctypes.Structure):
                _fields_ = [("lpVtbl", ctypes.POINTER(LeaseVtbl))]

            entered = threading.Event()
            proceed = threading.Event()
            ref = {"count": 1}

            def qi(this: Any, riid: Any, ppv: Any) -> int:
                if riid.contents.to_uuid() in (uuid.UUID(IID_IUNKNOWN), uuid.UUID(IID_LEASE_TEST)):
                    ref["count"] += 1
                    ppv[0] = this
                    return S_OK
                ppv[0] = 0
                return E_NOINTERFACE

            def addref(_t: Any) -> int:
                ref["count"] += 1
                return ref["count"]

            def release(_t: Any) -> int:
                ref["count"] -= 1
                return ref["count"]

            def hold(_t: Any, _v: Any, _pv: Any, _fe: Any, _sm: Any, _af: Any) -> int:
                entered.set()
                proceed.wait(timeout=10)
                return S_OK

            vtbl = LeaseVtbl(
                QI_FN(qi),
                ADDREF_FN(addref),
                RELEASE_FN(release),
                HOLD_FN(hold),
            )
            obj = LeaseObj(ctypes.pointer(vtbl))
            com_obj = from_capsule(
                _make_capsule(ctypes.addressof(obj), b"dynwinrt.com.IUnknown"),
                IID_LEASE_TEST,
                adopt=True,
            )

            iface = DynComInterface.register_iunknown("ILeaseTest", IID_LEASE_TEST).add_method_at(
                3,
                "Hold",
                DynComMethodSig()
                .add_in(DynComType.variant())
                .add_in(DynComType.prop_variant())
                .add_in(DynComType.format_etc())
                .add_in(DynComType.stg_medium())
                .add_in(DynComType.audio_format()),
            )
            m_hold = iface.method(3)

            var = DynComVariant.from_i32(123)
            pv = DynComPropVariant.from_u32(456)
            fe = DynComFormatEtc.hglobal(13)
            sm = DynComStgMedium.hglobal(b"abcd")
            af = DynComAudioFormat.pcm(2, 48_000, 16)

            release_errors: dict[str, BaseException | None] = {}

            def contender() -> None:
                assert entered.wait(timeout=10)
                try:
                    for label, target in (
                        ("variant", var),
                        ("prop_variant", pv),
                        ("format_etc", fe),
                        ("stg_medium", sm),
                        ("audio_format", af),
                    ):
                        try:
                            target.release()
                            release_errors[label] = None
                        except BaseException as exc:  # noqa: BLE001
                            release_errors[label] = exc
                finally:
                    proceed.set()

            t = threading.Thread(target=contender)
            t.start()
            m_hold.invoke(
                com_obj,
                [
                    DynComValue.from_variant(var),
                    DynComValue.from_prop_variant(pv),
                    DynComValue.from_format_etc(fe),
                    DynComValue.from_stg_medium(sm),
                    DynComValue.from_audio_format(af),
                ],
            )
            t.join(timeout=10)

            for label, exc in release_errors.items():
                assert isinstance(exc, RuntimeError), f"{label} release should fail during call, got {exc!r}"

            # Now that the call finished, all releases succeed cleanly!
            for target in (var, pv, fe, sm, af):
                target.release()
                assert target.is_released
            com_obj.release()
            assert ref["count"] == 0

    _run_in_thread(worker)


def test_com_apartment_exit_drains_com_bearing_automation_wrappers_and_rejects_foreign_thread():
    def worker() -> None:
        raw_ptr = 0
        # Keep references to COM-bearing wrappers outside the `with ComApartment` block
        # so we can assert they are deterministically drained on __exit__!
        held_variant: DynComVariant | None = None
        held_safearray: DynComSafeArray | None = None
        held_nested_sa: DynComSafeArray | None = None
        held_dispatch_params: DynComDispatchParams | None = None

        with ComApartment(COINIT_APARTMENTTHREADED):
            # Create a fresh COM object whose refcount we can observe via its vtable.
            link = co_create_instance(CLSID_SHELL_LINK, IID_ISHELL_LINK_W)
            cap = to_capsule(link)
            raw_ptr = _capsule_raw_ptr(cap)
            del cap
            gc.collect()
            base_rc = _iunknown_refcount(raw_ptr)
            assert base_rc >= 1

            held_variant = DynComVariant.from_unknown(link)
            held_safearray = DynComSafeArray.from_interface(IID_ISHELL_LINK_W, [link, None])
            assert held_safearray.interface_iid is not None
            assert held_safearray.interface_iid.to_string().lower() == IID_ISHELL_LINK_W.lower()

            # Nested COM-bearing variant inside VT_VARIANT SAFEARRAY + DISPPARAMS
            held_nested_sa = DynComSafeArray.from_variant([held_variant])
            held_dispatch_params = DynComDispatchParams([held_variant])

            # Foreign-thread access to COM-bearing Automation wrappers MUST be rejected!
            def probe_foreign() -> None:
                assert held_variant is not None
                assert held_safearray is not None
                assert held_dispatch_params is not None
                with pytest.raises(RuntimeError, match="owning COM apartment thread"):
                    _ = held_variant.vartype
                with pytest.raises(RuntimeError, match="owning COM apartment thread"):
                    held_variant.to_interface()
                with pytest.raises(RuntimeError, match="owning COM apartment thread"):
                    held_safearray.to_interfaces()
                with pytest.raises(RuntimeError, match="owning COM apartment thread"):
                    held_dispatch_params.arguments()

            _run_in_thread(probe_foreign)

            # Clone DispatchParams and verify it also gets drained
            cloned_dp = copy.copy(held_dispatch_params)
            assert cloned_dp.argument_count == 1
            # Release original `link`; only the Automation wrappers keep it alive until __exit__
            link.release()

        # After ComApartment.__exit__(), EVERY COM-bearing wrapper must be released!
        assert held_variant is not None and held_variant.is_released
        assert held_safearray is not None and held_safearray.is_released
        assert held_nested_sa is not None and held_nested_sa.is_released
        assert held_dispatch_params is not None and held_dispatch_params.is_released
        assert cloned_dp.is_released

    _run_in_thread(worker)


def test_multithreaded_concurrent_non_com_automation_stress():
    """Stress-test concurrent free-threaded reads on non-COM DynComVariant
    (including VT_ARRAY SafeArrayCopy serialization), DynComSafeArray,
    DynComPropVariant, and DynComAudioFormat."""
    with (
        DynComSafeArray.from_i32(list(range(64))) as base_sa,
        DynComVariant.from_safe_array(base_sa) as shared_var,
        DynComPropVariant.from_str_vector(["a", "b", "c"]) as shared_pv,
        DynComAudioFormat.pcm(2, 48_000, 16) as shared_af,
    ):
        def task(i: int) -> None:
            for _ in range(25):
                with shared_var.to_safe_array() as sa_copy:
                    assert len(sa_copy) == 64
                    assert sa_copy.to_ints()[0] == 0
                assert shared_pv.to_strings() == ["a", "b", "c"]
                assert shared_af.samples_per_second == 48_000
                with DynComVariant.from_bstr(f"worker-{i}\x00ok") as local_v:
                    assert local_v.to_str() == f"worker-{i}\x00ok"

        with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
            futures = [pool.submit(task, idx) for idx in range(8)]
            for fut in futures:
                fut.result(timeout=30)


def test_dyncom_type_and_value_helpers_and_dispatch_excepinfo_fixture():
    # DynComType factories & fail-closed checks
    assert "variant" in repr(DynComType.variant())
    assert "variant_by_value" in repr(DynComType.variant_by_value())
    assert "safe_array" in repr(DynComType.safe_array())
    assert "safe_array" in repr(DynComType.safe_array("i32"))
    assert "safe_array" in repr(DynComType.safe_array("i32", nullable=True))
    assert "safe_array" in repr(
        DynComType.safe_array("unknown", interface_iid=IID_ISHELL_LINK_W)
    )
    assert "safe_array" in repr(
        DynComType.safe_array("unknown", interface_iid=IID_ISHELL_LINK_W, nullable=True)
    )
    assert "prop_variant" in repr(DynComType.prop_variant())
    assert "dispatch_params" in repr(DynComType.dispatch_params())
    assert "excep_info" in repr(DynComType.excep_info())
    assert "stat_stg" in repr(DynComType.stat_stg())
    assert "format_etc" in repr(DynComType.format_etc())
    assert "stg_medium" in repr(DynComType.stg_medium())
    assert "audio_format" in repr(DynComType.audio_format())

    with pytest.raises(ValueError):
        DynComType.safe_array(nullable=True)
    with pytest.raises(ValueError):
        DynComType.safe_array("i32", interface_iid=IID_IUNKNOWN)
    with pytest.raises(ValueError):
        DynComType.safe_array("bogus_vt")

    # DynComValue carriers report is_null() == False when live
    with (
        DynComVariant.from_i32(1) as v,
        DynComSafeArray.from_i32([1, 2]) as sa,
        DynComPropVariant.from_u32(3) as pv,
        DynComDispatchParams([v]) as dp,
        DynComFormatEtc.hglobal(13) as fe,
        DynComStgMedium.hglobal(b"ok") as sm,
        DynComAudioFormat.pcm(2, 48_000, 16) as af,
    ):
        for wrapped in (
            DynComValue.from_variant(v),
            DynComValue.from_safe_array(sa),
            DynComValue.from_prop_variant(pv),
            DynComValue.from_dispatch_params(dp),
            DynComValue.from_format_etc(fe),
            DynComValue.from_stg_medium(sm),
            DynComValue.from_audio_format(af),
            DynComValue.from_variant_array([v]),
        ):
            assert not wrapped.is_null()
            wrapped.release()
            assert wrapped.is_released()

    # Conforming native IDispatch fixture testing DISP_E_EXCEPTION + pfnDeferredFillIn,
    # DISP_E_TYPEMISMATCH puArgErr, and untaken COM result drain on ComApartment.__exit__()!
    oleaut32 = ctypes.WinDLL("oleaut32.dll")
    oleaut32.SysAllocString.argtypes = [ctypes.c_wchar_p]
    oleaut32.SysAllocString.restype = ctypes.c_void_p

    def worker() -> None:
        untaken_result: DynComDispatchInvokeResult | None = None
        with ComApartment(COINIT_APARTMENTTHREADED):
            # Also verify SafeArray.from_interface rejects unsupported IID
            malloc = co_get_malloc()
            with pytest.raises(OSError):
                DynComSafeArray.from_interface(IID_ISHELL_LINK_W, [malloc])
            with pytest.raises(OSError):
                DynComVariant.from_dispatch(malloc)
            malloc.release()

            QI_FN = ctypes.WINFUNCTYPE(
                ctypes.c_long, ctypes.c_void_p, ctypes.POINTER(_GUID_C), ctypes.POINTER(ctypes.c_void_p)
            )
            ADDREF_FN = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)
            RELEASE_FN = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)
            GTIC_FN = ctypes.WINFUNCTYPE(ctypes.c_long, ctypes.c_void_p, ctypes.c_void_p)
            GTI_FN = ctypes.WINFUNCTYPE(
                ctypes.c_long, ctypes.c_void_p, ctypes.c_uint32, ctypes.c_uint32, ctypes.c_void_p
            )
            GID_FN = ctypes.WINFUNCTYPE(
                ctypes.c_long,
                ctypes.c_void_p,
                ctypes.c_void_p,
                ctypes.c_void_p,
                ctypes.c_uint32,
                ctypes.c_uint32,
                ctypes.c_void_p,
            )
            INVOKE_FN = ctypes.WINFUNCTYPE(
                ctypes.c_long,
                ctypes.c_void_p,
                ctypes.c_int32,
                ctypes.POINTER(_GUID_C),
                ctypes.c_uint32,
                ctypes.c_uint16,
                ctypes.POINTER(_DISPPARAMS_C),
                ctypes.c_void_p,
                ctypes.POINTER(_EXCEPINFO_C),
                ctypes.POINTER(ctypes.c_uint32),
            )
            DEFERRED_FN = ctypes.WINFUNCTYPE(ctypes.c_long, ctypes.POINTER(_EXCEPINFO_C))

            class DispVtbl(ctypes.Structure):
                _fields_ = [
                    ("QueryInterface", QI_FN),
                    ("AddRef", ADDREF_FN),
                    ("Release", RELEASE_FN),
                    ("GetTypeInfoCount", GTIC_FN),
                    ("GetTypeInfo", GTI_FN),
                    ("GetIDsOfNames", GID_FN),
                    ("Invoke", INVOKE_FN),
                ]

            class DispObj(ctypes.Structure):
                _fields_ = [("lpVtbl", ctypes.POINTER(DispVtbl))]

            ref = {"count": 1}

            def qi(this: Any, riid: Any, ppv: Any) -> int:
                if riid.contents.to_uuid() in (uuid.UUID(IID_IUNKNOWN), uuid.UUID(IID_IDISPATCH)):
                    ref["count"] += 1
                    ppv[0] = this
                    return S_OK
                ppv[0] = 0
                return E_NOINTERFACE

            def addref(_t: Any) -> int:
                ref["count"] += 1
                return ref["count"]

            def release(_t: Any) -> int:
                ref["count"] -= 1
                return ref["count"]

            def fill_excep(ex_p: Any) -> int:
                ex = ex_p.contents
                ex.wCode = 0x2222
                ex.bstrSource = oleaut32.SysAllocString("PyFixtureDispatch")
                ex.bstrDescription = oleaut32.SysAllocString("Deferred exception text")
                ex.bstrHelpFile = oleaut32.SysAllocString("fixture.hlp")
                ex.dwHelpContext = 55
                ex.scode = -2147221500
                return S_OK

            deferred_cb = DEFERRED_FN(fill_excep)
            deferred_addr = ctypes.cast(deferred_cb, ctypes.c_void_p).value

            def invoke(
                this: Any,
                dispid: int,
                _riid: Any,
                _lcid: int,
                _flags: int,
                _dp: Any,
                var_res: Any,
                ex_p: Any,
                arg_err_p: Any,
            ) -> int:
                if dispid == 10:
                    if ex_p:
                        ex_p.contents.pfnDeferredFillIn = deferred_addr
                    return DISP_E_EXCEPTION
                if dispid == 11:
                    if arg_err_p:
                        arg_err_p[0] = 2
                    return DISP_E_TYPEMISMATCH
                if dispid == 12:
                    # Write VT_DISPATCH pointing to `this` (+1 AddRef) into pVarResult!
                    if var_res:
                        ref["count"] += 1
                        ctypes.c_uint16.from_address(var_res).value = 9  # VT_DISPATCH
                        ctypes.c_void_p.from_address(var_res + 8).value = this
                    return S_OK
                return DISP_E_MEMBERNOTFOUND

            vtbl = DispVtbl(
                QI_FN(qi),
                ADDREF_FN(addref),
                RELEASE_FN(release),
                GTIC_FN(lambda _t, _p: E_NOTIMPL),
                GTI_FN(lambda _t, _a, _b, _c: E_NOTIMPL),
                GID_FN(lambda _t, _a, _b, _c, _d, _e: E_NOTIMPL),
                INVOKE_FN(invoke),
            )
            obj = DispObj(ctypes.pointer(vtbl))
            com_obj = from_capsule(
                _make_capsule(ctypes.addressof(obj), b"dynwinrt.com.IUnknown"),
                IID_IDISPATCH,
                adopt=True,
            )

            disp_iface = DynComInterface.register_iunknown("IDispatch", IID_IDISPATCH).add_method_at(
                6,
                "Invoke",
                DynComMethodSig()
                .add_in(DynComType.i32())
                .add_in(DynComType.refiid())
                .add_in(DynComType.u32())
                .add_in(DynComType.u16())
                .add_in(DynComType.dispatch_params())
                .add_optional_out(DynComType.variant())
                .add_optional_out(DynComType.excep_info())
                .add_optional_out(DynComType.u32())
                .capture_dispatch_invoke_hresult(),
            )
            m_invoke = disp_iface.method(6)
            iid_null = DynComValue.from_refiid("00000000-0000-0000-0000-000000000000")

            with DynComDispatchParams() as dp:
                # 1. DISP_E_EXCEPTION + deferred fill + EXCEPINFO
                with m_invoke.invoke_dispatch(
                    com_obj,
                    [
                        DynComValue.from_i32(10),
                        iid_null,
                        DynComValue.from_u32(0),
                        DynComValue.from_u16(DISPATCH_METHOD),
                        DynComValue.from_dispatch_params(dp),
                        DynComValue.from_bool(False),
                        DynComValue.from_bool(True),
                        DynComValue.from_bool(True),
                    ],
                ) as res_ex:
                    assert res_ex.hresult == DISP_E_EXCEPTION
                    assert res_ex.arg_err is None
                    with pytest.raises(OSError) as exc_info:
                        res_ex.raise_for_hresult()
                    assert exc_info.value.winerror == DISP_E_EXCEPTION
                    assert "PyFixtureDispatch" in str(exc_info.value)
                    assert "Deferred exception text" in str(exc_info.value)
                    ex = res_ex.take_excep_info()
                    assert ex is not None
                    with ex:
                        assert ex.code == 0x2222
                        assert ex.source == "PyFixtureDispatch"
                        assert ex.description == "Deferred exception text"
                        assert ex.help_file == "fixture.hlp"
                        assert ex.help_context == 55
                        assert ex.scode == -2147221500
                        with copy.copy(ex) as ex_clone:
                            assert ex_clone.source == "PyFixtureDispatch"
                    assert ex.is_released

                # 2. DISP_E_TYPEMISMATCH -> puArgErr == 2
                with m_invoke.invoke_dispatch(
                    com_obj,
                    [
                        DynComValue.from_i32(11),
                        iid_null,
                        DynComValue.from_u32(0),
                        DynComValue.from_u16(DISPATCH_METHOD),
                        DynComValue.from_dispatch_params(dp),
                        DynComValue.from_bool(False),
                        DynComValue.from_bool(True),
                        DynComValue.from_bool(True),
                    ],
                ) as res_tm:
                    assert res_tm.hresult == DISP_E_TYPEMISMATCH
                    assert res_tm.arg_err == 2
                    assert res_tm.take_excep_info() is None

                # 3. Untaken VT_DISPATCH result is deterministically drained on ComApartment.__exit__!
                untaken_result = m_invoke.invoke_dispatch(
                    com_obj,
                    [
                        DynComValue.from_i32(12),
                        iid_null,
                        DynComValue.from_u32(0),
                        DynComValue.from_u16(DISPATCH_METHOD),
                        DynComValue.from_dispatch_params(dp),
                        DynComValue.from_bool(True),
                        DynComValue.from_bool(False),
                        DynComValue.from_bool(False),
                    ],
                )
                assert untaken_result.hresult == S_OK
                assert ref["count"] == 2  # com_obj + untaken pVarResult

            com_obj.release()
            assert ref["count"] == 1  # held only by untaken_result until __exit__!

        # ComApartment.__exit__() must have drained untaken_result and dropped refcount to 0!
        assert untaken_result is not None and untaken_result.is_released
        assert ref["count"] == 0

    _run_in_thread(worker)


def test_reentrant_same_thread_read_and_finalizer_drop_off_gil_from_python():
    """Verify (1) synchronous COM AddRef reentering Python to read the exact same
    DynComVariant / DynComSafeArray does not deadlock, and (2) Python final decref
    (del obj; gc.collect() without .release()) runs native COM Release off-GIL."""

    gil_check = ctypes.pythonapi.PyGILState_Check
    gil_check.argtypes = []
    gil_check.restype = ctypes.c_int

    def worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            QI_FN = ctypes.WINFUNCTYPE(
                ctypes.c_long, ctypes.c_void_p, ctypes.POINTER(_GUID_C), ctypes.POINTER(ctypes.c_void_p)
            )
            ADDREF_FN = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)
            RELEASE_FN = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)

            class UnkVtbl(ctypes.Structure):
                _fields_ = [
                    ("QueryInterface", QI_FN),
                    ("AddRef", ADDREF_FN),
                    ("Release", RELEASE_FN),
                ]

            class UnkObj(ctypes.Structure):
                _fields_ = [("lpVtbl", ctypes.POINTER(UnkVtbl))]

            # Part 1: Same-thread reentrant read from COM AddRef callback!
            reent_state: dict[str, Any] = {
                "refcount": 1,
                "depth": 0,
                "reentered_var": 0,
                "reentered_sa": 0,
                "target_var": None,
                "target_sa": None,
            }

            def r_qi(this: Any, riid: Any, ppv: Any) -> int:
                if riid.contents.to_uuid() == uuid.UUID(IID_IUNKNOWN):
                    reent_state["refcount"] += 1
                    ppv[0] = this
                    return S_OK
                ppv[0] = 0
                return E_NOINTERFACE

            def r_addref(_t: Any) -> int:
                reent_state["refcount"] += 1
                if reent_state["depth"] == 0:
                    reent_state["depth"] = 1
                    try:
                        if reent_state["target_var"] is not None:
                            reent_state["reentered_var"] += 1
                            inner = reent_state["target_var"].to_interface()
                            assert inner is not None
                            inner.release()
                        if reent_state["target_sa"] is not None:
                            reent_state["reentered_sa"] += 1
                            inner_items = reent_state["target_sa"].to_interfaces()
                            for it in inner_items:
                                if it is not None:
                                    it.release()
                    finally:
                        reent_state["depth"] = 0
                return reent_state["refcount"]

            def r_release(_t: Any) -> int:
                reent_state["refcount"] -= 1
                return reent_state["refcount"]

            r_vtbl = UnkVtbl(QI_FN(r_qi), ADDREF_FN(r_addref), RELEASE_FN(r_release))
            r_obj = UnkObj(ctypes.pointer(r_vtbl))
            reent_state["depth"] = 1
            com_obj = from_capsule(
                _make_capsule(ctypes.addressof(r_obj), b"dynwinrt.com.IUnknown"),
                IID_IUNKNOWN,
                adopt=True,
            )
            var = DynComVariant.from_unknown(com_obj)
            sa = DynComSafeArray.from_unknown([com_obj])
            reent_state["depth"] = 0

            # Reenter DynComVariant.to_interface() during AddRef
            reent_state["target_var"] = var
            outer_iface = var.to_interface()
            reent_state["target_var"] = None
            assert outer_iface is not None
            assert reent_state["reentered_var"] >= 1

            # Reenter DynComSafeArray.to_interfaces() during AddRef
            reent_state["target_sa"] = sa
            outer_items = sa.to_interfaces()
            reent_state["target_sa"] = None
            assert reent_state["reentered_sa"] >= 1

            reent_state["depth"] = 1
            outer_iface.release()
            for it in outer_items:
                if it is not None:
                    it.release()
            sa.release()
            var.release()
            com_obj.release()
            assert reent_state["refcount"] == 0

            # Part 2: Final Python decref (`del obj; gc.collect()`, NO `.release()`)
            # executes native IUnknown::Release cleanly via Drop without deadlocking.
            # (Note: ctypes WINFUNCTYPE callbacks re-acquire the GIL to run Python code,
            # so if Drop still held the GIL and blocked on a cross-thread GIL waiter it
            # would deadlock; exact PyGILState_Check() == 0 is asserted in Rust unit tests.)
            gc_state = {"refcount": 1, "destroyed": 0}

            def g_qi(this: Any, riid: Any, ppv: Any) -> int:
                if riid.contents.to_uuid() == uuid.UUID(IID_IUNKNOWN):
                    gc_state["refcount"] += 1
                    ppv[0] = this
                    return S_OK
                ppv[0] = 0
                return E_NOINTERFACE

            def g_addref(_t: Any) -> int:
                gc_state["refcount"] += 1
                return gc_state["refcount"]

            def g_release(_t: Any) -> int:
                gc_state["refcount"] -= 1
                if gc_state["refcount"] == 0:
                    gc_state["destroyed"] += 1
                return gc_state["refcount"]

            g_vtbl = UnkVtbl(QI_FN(g_qi), ADDREF_FN(g_addref), RELEASE_FN(g_release))
            g_obj = UnkObj(ctypes.pointer(g_vtbl))
            g_com = from_capsule(
                _make_capsule(ctypes.addressof(g_obj), b"dynwinrt.com.IUnknown"),
                IID_IUNKNOWN,
                adopt=True,
            )
            g_var = DynComVariant.from_unknown(g_com)
            g_sa = DynComSafeArray.from_unknown([g_com])
            g_dp = DynComDispatchParams([g_var])
            g_com.release()
            del g_dp, g_sa, g_var
            gc.collect()
            assert gc_state["refcount"] == 0
            assert gc_state["destroyed"] == 1
            assert gil_check() != 0

    _run_in_thread(worker)


def test_cross_thread_safearray_and_variant_dispatch_fails_closed_while_same_thread_reenters():
    """Verify (1) while Thread A holds a native dispatch lock on a DynComSafeArray
    and DynComVariant inside cif.call, Thread B reading them fails immediately with
    RuntimeError (no deadlock!) while Thread A itself can reentrantly read them, and
    (2) concurrent cross-thread VariantCopy via DispatchParams/SafeArray.from_variant
    is safely serialized by core VariantInner::access_lock."""

    # Part 1: Concurrent VariantCopy stress across 8 threads on shared VT_ARRAY VARIANT
    with (
        DynComSafeArray.from_i32([10, 20, 30, 40]) as base_sa,
        DynComVariant.from_safe_array(base_sa) as shared_var,
    ):
        def copy_worker(_idx: int) -> None:
            for _ in range(20):
                with DynComDispatchParams([shared_var]) as dp:
                    assert dp.argument_count == 1
                    args = dp.arguments()
                    for a in args:
                        with a, a.to_safe_array() as sa_c:
                            assert sa_c.to_ints() == [10, 20, 30, 40]
                with DynComSafeArray.from_variant([shared_var]) as sa_v:
                    vs = sa_v.to_variants()
                    for v in vs:
                        with v, v.to_safe_array() as sa_c:
                            assert sa_c.to_ints() == [10, 20, 30, 40]

        with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
            futs = [pool.submit(copy_worker, i) for i in range(8)]
            for f in futs:
                f.result(timeout=30)

    # Part 2: Active native dispatch lock on Thread A -> Thread B fails immediately
    # with RuntimeError (no hang!), while Thread A reentrantly reads cleanly!
    def worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            IID_DISPATCH_LOCK_TEST = "CC112233-4455-6677-8899-AABBCCDDEEFF"
            QI_FN = ctypes.WINFUNCTYPE(
                ctypes.c_long,
                ctypes.c_void_p,
                ctypes.POINTER(_GUID_C),
                ctypes.POINTER(ctypes.c_void_p),
            )
            ADDREF_FN = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)
            RELEASE_FN = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)
            CALL_FN = ctypes.WINFUNCTYPE(
                ctypes.c_long, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p
            )

            class LockVtbl(ctypes.Structure):
                _fields_ = [
                    ("QueryInterface", QI_FN),
                    ("AddRef", ADDREF_FN),
                    ("Release", RELEASE_FN),
                    ("Inspect", CALL_FN),
                ]

            class LockObj(ctypes.Structure):
                _fields_ = [("lpVtbl", ctypes.POINTER(LockVtbl))]

            ref = {"count": 1}
            same_thread_ok = {"sa": False, "var": False}
            cross_thread_errors: dict[str, BaseException | None] = {}

            sa = DynComSafeArray.from_i32([1, 2, 3])
            var = DynComVariant.from_i32(777)

            def qi(this: Any, riid: Any, ppv: Any) -> int:
                if riid.contents.to_uuid() in (
                    uuid.UUID(IID_IUNKNOWN),
                    uuid.UUID(IID_DISPATCH_LOCK_TEST),
                ):
                    ref["count"] += 1
                    ppv[0] = this
                    return S_OK
                ppv[0] = 0
                return E_NOINTERFACE

            def addref(_t: Any) -> int:
                ref["count"] += 1
                return ref["count"]

            def release(_t: Any) -> int:
                ref["count"] -= 1
                return ref["count"]

            def inspect_cb(_t: Any, _sa_ptr: Any, _var_ptr: Any) -> int:
                # 1. Same-thread reentrant read during active native dispatch succeeds!
                assert sa.to_ints() == [1, 2, 3]
                assert var.to_int() == 777
                same_thread_ok["sa"] = True
                same_thread_ok["var"] = True

                # 2. Spawn Thread B while Thread A is STILL inside cif.call(...) and
                #    wait for Thread B: if Thread B blocked on the dispatch lock this
                #    would deadlock; instead it MUST fail immediately with RuntimeError!
                def reader_thread() -> None:
                    for label, fn in (
                        ("sa.to_ints", lambda: sa.to_ints()),
                        ("sa.to_list", lambda: sa.to_list()),
                        ("variant.from_safe_array", lambda: DynComVariant.from_safe_array(sa)),
                        ("var.to_int", lambda: var.to_int()),
                        ("dispatch_params", lambda: DynComDispatchParams([var])),
                    ):
                        try:
                            fn()
                            cross_thread_errors[label] = None
                        except BaseException as exc:  # noqa: BLE001
                            cross_thread_errors[label] = exc

                t = threading.Thread(target=reader_thread)
                t.start()
                t.join(timeout=10)
                assert not t.is_alive(), "cross-thread reader deadlocked during native dispatch!"
                return S_OK

            vtbl = LockVtbl(QI_FN(qi), ADDREF_FN(addref), RELEASE_FN(release), CALL_FN(inspect_cb))
            obj = LockObj(ctypes.pointer(vtbl))
            com_obj = from_capsule(
                _make_capsule(ctypes.addressof(obj), b"dynwinrt.com.IUnknown"),
                IID_DISPATCH_LOCK_TEST,
                adopt=True,
            )

            iface = DynComInterface.register_iunknown(
                "IDispatchLockTest", IID_DISPATCH_LOCK_TEST
            ).add_method_at(
                3,
                "Inspect",
                DynComMethodSig()
                .add_in(DynComType.safe_array("i32"))
                .add_in(DynComType.variant()),
            )
            iface.method(3).invoke(
                com_obj,
                [DynComValue.from_safe_array(sa), DynComValue.from_variant(var)],
            )

            assert same_thread_ok == {"sa": True, "var": True}
            for label, exc in cross_thread_errors.items():
                assert isinstance(exc, RuntimeError), (
                    f"{label} should fail immediately with RuntimeError during cross-thread dispatch, got {exc!r}"
                )

            # After dispatch completes, cross-thread reads succeed again!
            assert _run_in_thread(lambda: (sa.to_ints(), var.to_int())) == ([1, 2, 3], 777)

            sa.release()
            var.release()
            com_obj.release()
            assert ref["count"] == 0

    _run_in_thread(worker)


def test_non_com_automation_containers_roundtrip_without_com_or_sta_drain_and_eq_not_implemented():
    """Verify non-COM container round-trips work without COM initialization, do not
    bind/drain on STA exit, and __eq__ returns NotImplemented for mismatched types."""
    # Part 1: Fresh subprocess with strictly uninitialized COM (CoGetApartmentType == CO_E_NOTINITIALIZED)
    script = """
import ctypes
from dynwinrt.com import (
    DynComDispatchParams,
    DynComSafeArray,
    DynComVariant,
)

CO_E_NOTINITIALIZED = -2147221008  # 0x800401F0
ole32 = ctypes.WinDLL("ole32")
ole32.CoGetApartmentType.argtypes = [ctypes.POINTER(ctypes.c_int), ctypes.POINTER(ctypes.c_int)]
ole32.CoGetApartmentType.restype = ctypes.c_long

apt_type = ctypes.c_int()
apt_qual = ctypes.c_int()
assert ole32.CoGetApartmentType(ctypes.byref(apt_type), ctypes.byref(apt_qual)) == CO_E_NOTINITIALIZED

# Repro 1: DynComDispatchParams([DynComVariant.from_unknown(None)]).arguments()
with DynComVariant.from_unknown(None) as v_unk_none, DynComVariant.from_dispatch(None) as v_disp_none:
    with DynComDispatchParams([v_unk_none, v_disp_none]) as dp:
        args = dp.arguments()
        assert len(args) == 2
        with args[0], args[1]:
            assert args[0].kind == "unknown" and args[0].to_interface() is None
            assert args[1].kind == "dispatch" and args[1].to_interface() is None

# Repro 2: DynComVariant.from_safe_array(DynComSafeArray.from_variant([DynComVariant.from_i32(7)])).to_safe_array()
with DynComVariant.from_i32(7) as v7:
    with DynComSafeArray.from_variant([v7]) as sa_v:
        with DynComVariant.from_safe_array(sa_v) as v_sa:
            with v_sa.to_safe_array() as sa2:
                vs = sa2.to_variants()
                assert len(vs) == 1
                with vs[0]:
                    assert vs[0].to_int() == 7

# Repro 3: DynComSafeArray.from_variant([DynComVariant.from_unknown(None)]).to_variants() / .to_list()
with DynComVariant.from_unknown(None) as v_none:
    with DynComSafeArray.from_variant([v_none]) as sa_v:
        vs = sa_v.to_variants()
        assert len(vs) == 1
        with vs[0]:
            assert vs[0].to_interface() is None
        lst = sa_v.to_list()
        assert len(lst) == 1
        with lst[0]:
            assert lst[0].to_interface() is None

# Repro 4: DynComVariant.from_safe_array(DynComSafeArray.from_unknown([None])).to_safe_array()
with DynComSafeArray.from_unknown([None]) as sa_unk:
    with DynComVariant.from_safe_array(sa_unk) as v_sa_unk:
        with v_sa_unk.to_safe_array() as sa_unk2:
            assert sa_unk2.to_interfaces() == [None]
            assert sa_unk2.to_list() == [None]

assert ole32.CoGetApartmentType(ctypes.byref(apt_type), ctypes.byref(apt_qual)) == CO_E_NOTINITIALIZED
"""
    proc = subprocess.run(
        [sys.executable, "-c", script],
        capture_output=True,
        text=True,
        timeout=30,
        check=False,
    )
    assert proc.returncode == 0, f"uninitialized-COM repro subprocess failed:\nSTDOUT:\n{proc.stdout}\nSTDERR:\n{proc.stderr}"

    # Part 2: Inside an STA ComApartment, non-COM extracted containers must NOT bind
    # to the STA, must NOT drain on ComApartment.__exit__, and must remain readable
    # from another thread!
    def sta_worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            with DynComVariant.from_i32(7) as v7:
                with DynComSafeArray.from_variant([v7]) as sa1:
                    with DynComVariant.from_safe_array(sa1) as var_sa:
                        sa2 = var_sa.to_safe_array()
            with DynComVariant.from_unknown(None) as v_none:
                with DynComDispatchParams([v_none]) as dp:
                    dp_args = dp.arguments()
                with DynComSafeArray.from_variant([v_none]) as sa_v_none:
                    sa_v_none_items = sa_v_none.to_variants()
            with DynComSafeArray.from_unknown([None]) as sa_unk_none:
                with DynComVariant.from_safe_array(sa_unk_none) as var_unk_sa:
                    sa_unk2 = var_unk_sa.to_safe_array()

        assert sa2.is_released is False
        assert dp_args[0].is_released is False
        assert sa_v_none_items[0].is_released is False
        assert sa_unk2.is_released is False

        def read_other_thread() -> tuple[int, Any, Any, list[Any]]:
            vs = sa2.to_variants()
            try:
                val = vs[0].to_int()
            finally:
                for item in vs:
                    item.release()
            return (
                val,
                dp_args[0].to_interface(),
                sa_v_none_items[0].to_interface(),
                sa_unk2.to_interfaces(),
            )

        assert _run_in_thread(read_other_thread) == (7, None, None, [None])
        sa2.release()
        dp_args[0].release()
        sa_v_none_items[0].release()
        sa_unk2.release()

    _run_in_thread(sta_worker)

    # Part 3: __eq__ returns NotImplemented for mismatched types so Python can
    # delegate to the right-hand operand's __eq__.
    class AlwaysEqual:
        def __eq__(self, other: object) -> bool:
            return True

    bound = DynComSafeArrayBound(0, 4)
    assert bound.__eq__(123) is NotImplemented
    assert (bound == 123) is False
    assert (bound != 123) is True
    assert (bound == AlwaysEqual()) is True

    with DynComFormatEtc.hglobal(1) as fmt:
        assert fmt.__eq__(123) is NotImplemented
        assert (fmt == 123) is False
        assert (fmt != 123) is True
        assert (fmt == AlwaysEqual()) is True

    # Part 4: Mixed COM-bearing parents (containing real IShellLinkW + scalar-only
    # nested SAFEARRAY(VARIANT)) inside STA must NOT bind/drain the extracted
    # scalar-only child on STA exit, while properly draining the COM child!
    def mixed_sta_worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            shell_link = co_create_instance(CLSID_SHELL_LINK, IID_ISHELL_LINK_W)
            with (
                DynComVariant.from_i32(7) as v7,
                DynComSafeArray.from_variant([v7]) as inner_sa,
                DynComVariant.from_safe_array(inner_sa) as child,
                DynComVariant.from_unknown(shell_link) as com_var,
            ):
                with DynComDispatchParams([child, com_var]) as mixed_dp:
                    dp_extracted_child, dp_extracted_com = mixed_dp.arguments()
                with DynComSafeArray.from_variant([child, com_var]) as mixed_sa:
                    sa_extracted_child, sa_extracted_com = mixed_sa.to_variants()
            shell_link.release()

        # After STA exit: COM-bearing extracted variants MUST be drained;
        # scalar-only nested children MUST survive and remain readable cross-thread!
        assert dp_extracted_com.is_released is True
        assert sa_extracted_com.is_released is True
        assert dp_extracted_child.is_released is False
        assert sa_extracted_child.is_released is False

        def read_nested_on_other_thread() -> tuple[int, int]:
            with dp_extracted_child.to_safe_array() as sa_a, sa_extracted_child.to_safe_array() as sa_b:
                va = sa_a.to_variants()
                vb = sa_b.to_variants()
                try:
                    return (va[0].to_int(), vb[0].to_int())
                finally:
                    for item in va + vb:
                        item.release()

        assert _run_in_thread(read_nested_on_other_thread) == (7, 7)
        dp_extracted_child.release()
        sa_extracted_child.release()

    _run_in_thread(mixed_sta_worker)
