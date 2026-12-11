# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Comprehensive live Windows COM, native ABI, lifecycle, concurrency, GC cycle,
and apartment-drain tests for W7-6 (Phase 3.1): Python Classic COM Sinks runtime
(`dynwinrt.com.DynComSinkHandle` and `dynwinrt.com.abi.create_sink_handle` /
`create_object_handle`)."""

from __future__ import annotations

import contextvars
import ctypes
import gc
import importlib
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import threading
import warnings
import weakref
from collections.abc import Callable
from pathlib import Path
from typing import Any

import pytest

import dynwinrt
import dynwinrt.com as com
import dynwinrt.com.abi as com_abi
import dynwinrt.com.unsafe as com_unsafe
from dynwinrt import DynWinRTValue, WinGUID
from dynwinrt.com import (
    COINIT_APARTMENTTHREADED,
    COINIT_MULTITHREADED,
    ComApartment,
    DynComNativeStruct,
    DynComOwnedHandle,
    DynComSinkHandle,
    DynComVariant,
    to_capsule,
)
from dynwinrt.com.abi import (
    DynComInterface,
    DynComMethodSig,
    DynComType,
    DynComValue,
    co_create_instance,
    copy_callback_ansi_string,
    copy_callback_bstr,
    copy_callback_guid,
    copy_callback_wide_string,
    create_object_handle,
    create_sink_handle,
)
from dynwinrt.com.unsafe import adopt_owned_handle

# Stock-Windows Classic COM CLSIDs & IIDs
IID_IUNKNOWN = "00000000-0000-0000-C000-000000000046"
IID_IDATAOBJECT = "0000010E-0000-0000-C000-000000000046"
IID_IDROPTARGET = "00000122-0000-0000-C000-000000000046"

CLSID_FILE_OPEN_DIALOG = "DC1C5A9C-E88A-4DDE-A5A1-60F82A20AEF7"
IID_IFILE_DIALOG = "42F85136-DB7E-439C-85F1-E4075D135FC8"
IID_IFILE_DIALOG_EVENTS = "973510DB-7D7F-452B-8975-74A85828D354"
IID_ISHELL_ITEM = "43826D1E-E718-42EE-BC55-A1E261C37BFE"

S_OK = 0
S_FALSE = 1
E_NOTIMPL = -2147467263  # 0x80004001
E_NOINTERFACE = -2147467262  # 0x80004002
E_POINTER = -2147467261  # 0x80004003
E_FAIL = -2147467259  # 0x80004005
E_ACCESSDENIED = -2147024891  # 0x80070005
RPC_E_WRONG_THREAD = -2147417842  # 0x8001010E
CO_E_NOTINITIALIZED = -2147221008  # 0x800401F0

# Architecture-explicit POINTL layout (8 bytes, align 4 on x86/x64/arm64)
_POINTL_LAYOUT = {
    "size": 8,
    "alignment": 4,
    "fields": [
        {"name": "x", "offset": 0, "count": 1, "type": {"kind": "i32"}},
        {"name": "y", "offset": 4, "count": 1, "type": {"kind": "i32"}},
    ],
}
POINTL_DESCRIPTOR = json.dumps(
    {
        "name": "Windows.Win32.Foundation.POINTL",
        "x86": _POINTL_LAYOUT,
        "x64": _POINTL_LAYOUT,
        "arm64": _POINTL_LAYOUT,
    }
)


def _run_in_thread(fn: Callable[[], Any]) -> Any:
    """Execute `fn` on a fresh OS thread with no pre-existing COM apartment."""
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


def _capsule_raw_ptr(cap: Any, name: bytes = b"dynwinrt.com.IUnknown") -> int:
    get_ptr = ctypes.pythonapi.PyCapsule_GetPointer
    get_ptr.argtypes = [ctypes.py_object, ctypes.c_char_p]
    get_ptr.restype = ctypes.c_void_p
    ptr = get_ptr(cap, name)
    assert ptr
    return int(ptr)


def _iunknown_refcount(value: DynComValue) -> int:
    """Probe the COM reference count of a live `DynComValue` via a transient PyCapsule."""
    cap = to_capsule(value)
    raw_ptr = _capsule_raw_ptr(cap)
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
    # Subtract 1 for the transient PyCapsule's own +1 reference.
    rc = int(release(raw_ptr)) - 1
    del cap
    return rc


def _make_ifiledialog_iface() -> DynComInterface:
    """Register IFileDialog::Advise (slot 7) and Unadvise (slot 8)."""
    return (
        DynComInterface.register_iunknown("IFileDialog", IID_IFILE_DIALOG)
        .add_method_at(
            7,
            "Advise",
            DynComMethodSig()
            .add_in(DynComType.interface_type(IID_IFILE_DIALOG_EVENTS))
            .add_out(DynComType.u32()),
        )
        .add_method_at(
            8,
            "Unadvise",
            DynComMethodSig().add_in(DynComType.u32()),
        )
    )


def _make_ifiledialogevents_iface() -> DynComInterface:
    """Register the complete contiguous 7-method IFileDialogEvents vtable (slots 3..9)."""
    fd_type = DynComType.interface_type(IID_IFILE_DIALOG)
    si_type = DynComType.interface_type(IID_ISHELL_ITEM)
    return (
        DynComInterface.register_iunknown("IFileDialogEvents", IID_IFILE_DIALOG_EVENTS)
        .add_method_at(3, "OnFileOk", DynComMethodSig().add_in(fd_type))
        .add_method_at(4, "OnFolderChanging", DynComMethodSig().add_in(fd_type).add_in(si_type))
        .add_method_at(5, "OnFolderChange", DynComMethodSig().add_in(fd_type))
        .add_method_at(6, "OnSelectionChange", DynComMethodSig().add_in(fd_type))
        .add_method_at(
            7,
            "OnShareViolation",
            DynComMethodSig().add_in(fd_type).add_in(si_type).add_out(DynComType.i32()),
        )
        .add_method_at(8, "OnTypeChange", DynComMethodSig().add_in(fd_type))
        .add_method_at(
            9,
            "OnOverwrite",
            DynComMethodSig().add_in(fd_type).add_in(si_type).add_out(DynComType.i32()),
        )
    )


def _make_idroptarget_iface() -> DynComInterface:
    """Register the complete contiguous 4-method IDropTarget vtable (slots 3..6)."""
    data_obj = DynComType.interface_type(IID_IDATAOBJECT)
    pointl = DynComType.native_struct(POINTL_DESCRIPTOR)
    return (
        DynComInterface.register_iunknown("IDropTarget", IID_IDROPTARGET)
        .add_method_at(
            3,
            "DragEnter",
            DynComMethodSig()
            .add_in(data_obj)
            .add_in(DynComType.u32())
            .add_in(pointl)
            .add_in_out(DynComType.u32()),
        )
        .add_method_at(
            4,
            "DragOver",
            DynComMethodSig()
            .add_in(DynComType.u32())
            .add_in(pointl)
            .add_in_out(DynComType.u32()),
        )
        .add_method_at(5, "DragLeave", DynComMethodSig())
        .add_method_at(
            6,
            "Drop",
            DynComMethodSig()
            .add_in(data_obj)
            .add_in(DynComType.u32())
            .add_in(pointl)
            .add_in_out(DynComType.u32()),
        )
    )


# ======================================================================
# 1. Strict WinRT root isolation, export partitioning & apartment precondition
# ======================================================================


def test_sink_exports_isolated_from_winrt_root() -> None:
    root_all = set(dynwinrt.__all__)
    native_mod: Any = importlib.import_module("dynwinrt.dynwinrt")
    native_all = set(native_mod.__all__)
    sink_symbols = {
        "DynComSinkHandle",
        "create_sink_handle",
        "create_object_handle",
        "copy_callback_wide_string",
        "copy_callback_ansi_string",
        "copy_callback_guid",
        "copy_callback_bstr",
    }
    assert root_all.isdisjoint(sink_symbols)
    assert native_all.isdisjoint(sink_symbols)
    assert not hasattr(DynWinRTValue, "com_sink_control")

    # Tier 1 Safe surface exposes only the handle type; creation/pointer helpers are in dynwinrt.com.abi.
    assert "DynComSinkHandle" in com.__all__
    assert "DynComSinkHandle" not in com_abi.__all__
    assert "DynComSinkHandle" not in com_unsafe.__all__
    for abi_fn in (
        "create_sink_handle",
        "create_object_handle",
        "copy_callback_wide_string",
        "copy_callback_ansi_string",
        "copy_callback_guid",
        "copy_callback_bstr",
    ):
        assert abi_fn not in com.__all__
        assert abi_fn in com_abi.__all__
        assert abi_fn not in com_unsafe.__all__

    # DynComSinkHandle is non-constructible directly from Python.
    handle_ctor: Any = DynComSinkHandle
    with pytest.raises(TypeError):
        handle_ctor()


def test_sink_creation_requires_initialized_com_apartment() -> None:
    """Verify sink/object creation fails closed with CO_E_NOTINITIALIZED in a
    truly uninitialized process (isolated subprocess so process-wide implicit
    MTA from earlier WinRT tests cannot mask uninitialized-apartment behavior)."""
    script = f"""
import ctypes
import dynwinrt.com.abi as u

CO_E_NOTINITIALIZED = {CO_E_NOTINITIALIZED}
ole32 = ctypes.WinDLL("ole32")
ole32.CoGetApartmentType.argtypes = [
    ctypes.POINTER(ctypes.c_int),
    ctypes.POINTER(ctypes.c_int),
]
ole32.CoGetApartmentType.restype = ctypes.c_long

apt_type = ctypes.c_int()
apt_qual = ctypes.c_int()
assert ole32.CoGetApartmentType(ctypes.byref(apt_type), ctypes.byref(apt_qual)) == CO_E_NOTINITIALIZED

iface = u.DynComInterface.register_iunknown(
    "Tests.INoAptSink", "90123456-1111-4000-8000-000000000001"
).add_method_at(3, "Ping", u.DynComMethodSig())

for label, fn in (
    ("create_sink_handle", lambda: u.create_sink_handle(iface, lambda slot: 0)),
    ("create_object_handle", lambda: u.create_object_handle([iface], lambda iid, slot: 0)),
):
    try:
        fn()
    except OSError as exc:
        assert exc.winerror == CO_E_NOTINITIALIZED, (label, exc)
    else:
        raise AssertionError(f"{{label}} did not raise OSError(CO_E_NOTINITIALIZED)")

assert ole32.CoGetApartmentType(ctypes.byref(apt_type), ctypes.byref(apt_qual)) == CO_E_NOTINITIALIZED
print("uninitialized-com-sink-ok")
"""
    proc = subprocess.run(
        [sys.executable, "-c", script],
        capture_output=True,
        text=True,
        timeout=30,
        check=False,
    )
    assert proc.returncode == 0, f"stdout={proc.stdout}\nstderr={proc.stderr}"
    assert "uninitialized-com-sink-ok" in proc.stdout


# ======================================================================
# 2. Live stock-Windows FileOpenDialog + IFileDialogEvents Advise/Unadvise
# ======================================================================


def test_live_file_open_dialog_advise_unadvise_and_borrowed_interface_input() -> None:
    def worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            file_dialog_iface = _make_ifiledialog_iface()
            events_iface = _make_ifiledialogevents_iface()
            dialog = co_create_instance(CLSID_FILE_OPEN_DIALOG, IID_IFILE_DIALOG)
            observed: list[tuple[int, bool]] = []

            def on_event(slot: int, *args: DynComValue) -> int | tuple[int, DynComValue]:
                if slot == 3:
                    # OnFileOk(IFileDialog* pfd): verify borrowed input is live and releasing
                    # it explicitly inside the callback never double-frees.
                    pfd = args[0]
                    assert not pfd.is_null()
                    observed.append((slot, True))
                    pfd.release()
                    return S_OK
                if slot == 7:
                    # OnShareViolation(pfd, psi, *pResponse): keep pfd un-released so callback exit
                    # drops its temporary +1 ref automatically without leaking.
                    observed.append((slot, not args[0].is_null()))
                    return (S_OK, DynComValue.from_i32(2))
                return E_NOTIMPL

            # Dummy IShellItem sink so both OnShareViolation borrowed inputs are live COM objects.
            shell_item_iface = DynComInterface.register_iunknown(
                "Tests.IFakeShellItem", IID_ISHELL_ITEM
            ).add_method_at(3, "Noop", DynComMethodSig())

            with (
                create_sink_handle(shell_item_iface, lambda slot: S_OK) as fake_item,
                create_sink_handle(events_iface, on_event) as sink,
            ):
                assert not sink.is_disconnected
                assert not sink.is_closed
                assert not sink.is_released
                assert len(sink.iids) == 1
                assert sink.iids[0].to_string().upper() == IID_IFILE_DIALOG_EVENTS

                sink_view = sink.value
                # Handle (+1) + sink_view (+1) == 2
                assert _iunknown_refcount(sink_view) == 2

                # Live Windows FileOpenDialog::Advise QIs for IFileDialogEvents and retains our sink.
                cookie_val = file_dialog_iface.method(7).invoke(dialog, [sink_view])
                assert cookie_val is not None
                cookie = cookie_val.to_int()
                assert cookie != 0
                rc_advised = _iunknown_refcount(sink_view)
                assert rc_advised >= 3, f"expected host to retain sink, got refcount {rc_advised}"

                # Exercise borrowed interface input refcount balance on both paths:
                # (a) explicit pfd.release() inside callback (slot 3)
                # (b) automatic drop on callback exit (slot 7)
                rc_dialog_before = _iunknown_refcount(dialog)
                events_iface.method(3).invoke(sink_view, [dialog])
                assert _iunknown_refcount(dialog) == rc_dialog_before

                item_view = fake_item.value
                rc_item_before = _iunknown_refcount(item_view)
                resp = events_iface.method(7).invoke(sink_view, [dialog, item_view])
                assert resp is not None and resp.to_int() == 2
                assert _iunknown_refcount(dialog) == rc_dialog_before
                assert _iunknown_refcount(item_view) == rc_item_before
                assert observed == [(3, True), (7, True)]

                # Unadvise releases the Windows COM host's reference cleanly.
                file_dialog_iface.method(8).invoke(dialog, [DynComValue.from_u32(cookie)])
                assert _iunknown_refcount(sink_view) == 2

                item_view.release()
                sink_view.release()

            assert sink.is_disconnected
            assert sink.is_closed
            assert sink.is_released
            dialog.release()

    _run_in_thread(worker)


# ======================================================================
# 3. Multi-interface IDropTarget + Canonical IUnknown COM object
# ======================================================================


def test_multi_interface_idroptarget_canonical_iunknown_and_base_interface() -> None:
    def worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            iid_base = "90123456-2222-4000-8000-000000000010"
            iid_derived = "90123456-2222-4000-8000-000000000011"
            iid_unknown_other = "90123456-2222-4000-8000-000000000099"

            drop_iface = _make_idroptarget_iface()
            derived_iface = (
                DynComInterface.register_iunknown("Tests.IDerivedCompanion", iid_derived)
                .add_base_interface(iid_base)
                .add_method_at(
                    3,
                    "GetTag",
                    DynComMethodSig().add_out(DynComType.i32()),
                )
            )
            # Dummy IDataObject sink to pass as a real borrowed COM interface to DragEnter/Drop.
            data_obj_iface = DynComInterface.register_iunknown(
                "Tests.IFakeDataObject", IID_IDATAOBJECT
            ).add_method_at(3, "Noop", DynComMethodSig())

            calls: list[tuple[str, int, Any]] = []

            def dispatch(iid: str, slot: int, *args: DynComValue) -> Any:
                iid_upper = iid.upper()
                if iid_upper == IID_IDROPTARGET:
                    if slot in (3, 6):
                        data_obj, key_state, pt_val, effect = args
                        pt = pt_val.to_native_struct()
                        calls.append(
                            (iid_upper, slot, (not data_obj.is_null(), key_state.to_int(), pt["x"], pt["y"], effect.to_int()))
                        )
                        # Mutate InOut pdwEffect (e.g. mask to DROPEFFECT_COPY = 1)
                        return (S_OK, DynComValue.from_u32(effect.to_int() & 1))
                    if slot == 4:
                        key_state, pt_val, effect = args
                        pt = pt_val.to_native_struct()
                        calls.append((iid_upper, slot, (key_state.to_int(), pt["x"], pt["y"], effect.to_int())))
                        return (S_OK, DynComValue.from_u32(2))
                    if slot == 5:
                        calls.append((iid_upper, slot, ()))
                        return S_OK
                if iid_upper == iid_derived:
                    assert slot == 3
                    calls.append((iid_upper, slot, ()))
                    return (S_OK, DynComValue.from_i32(777))
                return E_NOTIMPL

            with (
                create_sink_handle(data_obj_iface, lambda slot: S_OK) as fake_data_obj,
                create_object_handle([drop_iface, derived_iface], dispatch) as obj_handle,
            ):
                assert len(obj_handle.iids) == 2
                identity = obj_handle.value
                drop_view = identity.cast(IID_IDROPTARGET)
                derived_view = identity.cast(iid_derived)
                base_view = identity.cast(iid_base)
                assert identity.try_cast(iid_unknown_other) is None
                with pytest.raises(OSError) as exc_info:
                    identity.cast(iid_unknown_other)
                assert exc_info.value.winerror == E_NOINTERFACE

                # COM canonical IUnknown identity rule: QI(IID_IUnknown) from every view matches!
                unk_id = identity.cast(IID_IUNKNOWN)
                unk_drop = drop_view.cast(IID_IUNKNOWN)
                unk_derived = derived_view.cast(IID_IUNKNOWN)
                unk_base = base_view.cast(IID_IUNKNOWN)
                caps = [to_capsule(v) for v in (unk_id, unk_drop, unk_derived, unk_base)]
                ptrs = [_capsule_raw_ptr(c) for c in caps]
                assert len(set(ptrs)) == 1
                del caps
                for v in (unk_id, unk_drop, unk_derived, unk_base):
                    v.release()

                pt = DynComNativeStruct(POINTL_DESCRIPTOR)
                pt["x"] = 120
                pt["y"] = -45
                data_view = fake_data_obj.value
                rc_before = _iunknown_refcount(data_view)

                eff_enter = drop_iface.method(3).invoke(
                    drop_view,
                    [
                        data_view,
                        DynComValue.from_u32(0x8),
                        DynComValue.from_native_struct(pt),
                        DynComValue.from_u32(0x7),
                    ],
                )
                assert eff_enter is not None and eff_enter.to_int() == 1
                assert _iunknown_refcount(data_view) == rc_before

                eff_over = drop_iface.method(4).invoke(
                    drop_view,
                    [
                        DynComValue.from_u32(0x1),
                        DynComValue.from_native_struct(pt),
                        DynComValue.from_u32(0x5),
                    ],
                )
                assert eff_over is not None and eff_over.to_int() == 2

                assert drop_iface.method(5).invoke(drop_view, []) is None

                eff_drop = drop_iface.method(6).invoke(
                    drop_view,
                    [
                        data_view,
                        DynComValue.from_u32(0x2),
                        DynComValue.from_native_struct(pt),
                        DynComValue.from_u32(0x3),
                    ],
                )
                assert eff_drop is not None and eff_drop.to_int() == 1
                assert _iunknown_refcount(data_view) == rc_before

                tag = derived_iface.method(3).invoke(base_view, [])
                assert tag is not None and tag.to_int() == 777

                assert calls == [
                    (IID_IDROPTARGET, 3, (True, 0x8, 120, -45, 7)),
                    (IID_IDROPTARGET, 4, (0x1, 120, -45, 5)),
                    (IID_IDROPTARGET, 5, ()),
                    (IID_IDROPTARGET, 6, (True, 0x2, 120, -45, 3)),
                    (iid_derived, 3, ()),
                ]

                for v in (data_view, base_view, derived_view, drop_view, identity):
                    v.release()

    _run_in_thread(worker)


# ======================================================================
# 4. Complete ABI matrix: In/Out/InOut, BSTR, Struct, Variant, Direct/Void,
#    Semantic HRESULT, Callback Pointer Helpers & Fail-Closed Rollback
# ======================================================================


def test_sink_full_abi_matrix_and_callback_pointer_helpers() -> None:
    def worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            iid = "90123456-3333-4000-8000-000000000020"
            pointl_t = DynComType.native_struct(POINTL_DESCRIPTOR)
            iface = (
                DynComInterface.register_iunknown("Tests.IFullAbiSink", iid)
                # Slot 3: semantic HRESULT + InOut BSTR (embedded NUL) + InOut POINTL
                .add_method_at(
                    3,
                    "TransformBstrAndPoint",
                    DynComMethodSig()
                    .add_in_out(DynComType.bstr())
                    .add_in_out(pointl_t)
                    .semantic_hresult(),
                )
                # Slot 4: In Variant + Out Variant
                .add_method_at(
                    4,
                    "EchoVariant",
                    DynComMethodSig()
                    .add_in(DynComType.variant())
                    .add_out(DynComType.variant()),
                )
                # Slot 5: Direct scalar return (i32) + Out u64
                .add_method_at(
                    5,
                    "DirectWithOut",
                    DynComMethodSig()
                    .add_in(DynComType.i32())
                    .add_out(DynComType.u64())
                    .direct(DynComType.i32()),
                )
                # Slot 6: Void return + In i32
                .add_method_at(
                    6,
                    "VoidNotify",
                    DynComMethodSig().add_in(DynComType.i32()).void_return(),
                )
                # Slot 7: Borrowed pointer inputs (PWSTR, PSTR, REFGUID)
                .add_method_at(
                    7,
                    "ReadPointers",
                    DynComMethodSig()
                    .add_in(DynComType.pwstr())
                    .add_in(DynComType.pstr())
                    .add_in(DynComType.refguid()),
                )
                # Slot 8: CoTaskMem output buffer
                .add_method_at(
                    8,
                    "GetBytes",
                    DynComMethodSig()
                    .add_co_task_mem_output_buffer(DynComType.u8(), 1)
                    .add_out(DynComType.u32()),
                )
                # Slot 9: Out interface (typed QI)
                .add_method_at(
                    9,
                    "GetSelf",
                    DynComMethodSig().add_out(DynComType.interface_type(iid)),
                )
            )

            void_seen: list[int] = []
            ptr_seen: list[tuple[str | None, str | None, str]] = []
            self_holder: list[DynComSinkHandle] = []

            def cb(slot: int, *args: DynComValue) -> Any:
                if slot == 3:
                    text = copy_callback_bstr(args[0])
                    assert text == "a\x00b"
                    pt = args[1].to_native_struct()
                    pt["x"] = pt["x"] + 5
                    pt["y"] = pt["y"] * 2
                    return (
                        S_FALSE,
                        DynComValue.from_bstr("x\x00y"),
                        DynComValue.from_native_struct(pt),
                    )
                if slot == 4:
                    with args[0].take_variant() as var_in:
                        assert var_in.to_str() == "in-var"
                    out_var = DynComVariant.from_bstr("out-var")
                    return (S_OK, DynComValue.from_variant(out_var))
                if slot == 5:
                    n = args[0].to_int()
                    return (DynComValue.from_i32(n * 2), DynComValue.from_u64(n * 1000))
                if slot == 6:
                    void_seen.append(args[0].to_int())
                    return None
                if slot == 7:
                    w = copy_callback_wide_string(args[0])
                    a = copy_callback_ansi_string(args[1])
                    g = copy_callback_guid(args[2])
                    ptr_seen.append((w, a, g.to_string().upper()))
                    return S_OK
                if slot == 8:
                    return (S_OK, DynComValue.from_input_buffer(b"\x01\x02\x03\x04"))
                if slot == 9:
                    return (S_OK, self_holder[0].value)
                return 0x80004001  # unsigned hex E_NOTIMPL also supported

            with create_sink_handle(iface, cb) as sink:
                self_holder.append(sink)
                view = sink.value

                # Slot 3: semantic HRESULT + InOut BSTR + InOut POINTL
                pt_in = DynComNativeStruct(POINTL_DESCRIPTOR)
                pt_in["x"] = 10
                pt_in["y"] = 20
                res3 = iface.method(3).invoke_all(
                    view,
                    [DynComValue.from_bstr("a\x00b"), DynComValue.from_native_struct(pt_in)],
                )
                assert res3[0].to_hresult() == S_FALSE
                assert res3[1].to_bstr() == "x\x00y"
                pt_out = res3[2].to_native_struct()
                assert (pt_out["x"], pt_out["y"]) == (15, 40)

                # Slot 4: In/Out Variant
                with DynComVariant.from_bstr("in-var") as v_in:
                    res4 = iface.method(4).invoke(view, [DynComValue.from_variant(v_in)])
                    assert res4 is not None
                    with res4.take_variant() as v_out:
                        assert v_out.to_str() == "out-var"

                # Slot 5: Direct return + Out u64
                res5 = iface.method(5).invoke_all(view, [DynComValue.from_i32(21)])
                assert res5[0].to_int() == 42
                assert res5[1].to_int() == 21000

                # Slot 6: Void return
                assert iface.method(6).invoke(view, [DynComValue.from_i32(99)]) is None
                assert void_seen == [99]

                # Slot 7: Borrowed pointers (PWSTR, PSTR, REFGUID)
                test_guid = "AABBCCDD-1122-3344-5566-778899AABBCC"
                iface.method(7).invoke(
                    view,
                    [
                        DynComValue.from_pwstr("wide-hello"),
                        DynComValue.from_pstr("ansi-hello"),
                        DynComValue.from_refguid(test_guid),
                    ],
                )
                assert ptr_seen == [("wide-hello", "ansi-hello", test_guid)]

                # Slot 8: CoTaskMem output buffer
                res8 = iface.method(8).invoke(view, [])
                assert res8 is not None and res8.to_bytes() == b"\x01\x02\x03\x04"

                # Slot 9: Owned COM interface output
                res9 = iface.method(9).invoke(view, [])
                assert res9 is not None and not res9.is_null()
                res9.release()

                view.release()
                self_holder.clear()

    _run_in_thread(worker)


def test_sink_fail_closed_output_rollback_and_dangling_pointer_rejection() -> None:
    def worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            iid_payload = "90123456-4444-4000-8000-000000000030"
            iid_sink = "90123456-4444-4000-8000-000000000031"
            payload_iface = DynComInterface.register_iunknown(
                "Tests.IRollbackPayload", iid_payload
            ).add_method_at(3, "Noop", DynComMethodSig())
            sink_iface = (
                DynComInterface.register_iunknown("Tests.IRollbackSink", iid_sink)
                # Slot 3: Out Interface + Out Variant + Out i32
                .add_method_at(
                    3,
                    "MultiOut",
                    DynComMethodSig()
                    .add_out(DynComType.interface_type(iid_payload))
                    .add_out(DynComType.variant())
                    .add_out(DynComType.i32()),
                )
                # Slot 4: Out data_pointer (rejects temporary local storage)
                .add_method_at(
                    4,
                    "RawPtrOut",
                    DynComMethodSig().add_out(DynComType.data_pointer()),
                )
                # Slot 5: Out handle_value (rejects owned handles without transfer contract)
                .add_method_at(
                    5,
                    "HandleOut",
                    DynComMethodSig().add_out(DynComType.handle_value()),
                )
                # Slot 6: Direct handle_value return (rejects owned handles too)
                .add_method_at(
                    6,
                    "DirectHandleOut",
                    DynComMethodSig().direct(DynComType.handle_value()),
                )
                # Slot 7: Helper producing an OwnedComStorage::OwnedHandle DynComValue
                .add_method_at(
                    7,
                    "ProduceOwnedGdiHandle",
                    DynComMethodSig().add_out(DynComType.delete_object_handle()),
                )
                # Slot 8: Direct return + Out Interface (exercises Value-branch pin rollback)
                .add_method_at(
                    8,
                    "DirectAndOutRollback",
                    DynComMethodSig()
                    .add_out(DynComType.interface_type(iid_payload))
                    .direct(DynComType.i32()),
                )
                # Slot 9: Void return + Out Interface + Out i32 (exercises Void-branch pin rollback)
                .add_method_at(
                    9,
                    "VoidMultiOutRollback",
                    DynComMethodSig()
                    .add_out(DynComType.interface_type(iid_payload))
                    .add_out(DynComType.i32())
                    .void_return(),
                )
            )

            kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
            kernel32.CreateEventW.argtypes = [
                ctypes.c_void_p,
                ctypes.c_int,
                ctypes.c_int,
                ctypes.c_wchar_p,
            ]
            kernel32.CreateEventW.restype = ctypes.c_void_p
            kernel32.SetEvent.argtypes = [ctypes.c_void_p]
            kernel32.SetEvent.restype = ctypes.c_int

            gdi32 = ctypes.WinDLL("gdi32", use_last_error=True)
            gdi32.CreateRectRgn.argtypes = [
                ctypes.c_int,
                ctypes.c_int,
                ctypes.c_int,
                ctypes.c_int,
            ]
            gdi32.CreateRectRgn.restype = ctypes.c_void_p

            mode = ["bad_third"]
            owned_event_box: list[DynComOwnedHandle] = []
            owned_gdi_val_box: list[DynComValue] = []
            raw_gdi_handle = [0]
            unraisable: list[Any] = []
            prev_hook = sys.unraisablehook
            sys.unraisablehook = unraisable.append
            try:
                with create_sink_handle(payload_iface, lambda slot: S_OK) as payload:
                    payload_view = payload.value

                    def cb(slot: int, *_args: DynComValue) -> Any:
                        if slot == 3:
                            if mode[0] == "bad_third":
                                # Valid interface + valid VARIANT(VT_UNKNOWN) + wrong 3rd type!
                                var = DynComVariant.from_unknown(payload_view)
                                return (
                                    S_OK,
                                    payload_view,
                                    DynComValue.from_variant(var),
                                    DynComValue.from_bstr("not-an-i32"),
                                )
                            if mode[0] == "failing_hr_short":
                                return 0x80004001  # unsigned hex E_NOTIMPL short-circuit
                            if mode[0] == "released_val":
                                tmp = DynComValue.from_i32(1)
                                tmp.release()
                                return (S_OK, payload_view, DynComValue.from_variant(DynComVariant.empty()), tmp)
                        if slot == 4:
                            # Temporary PWSTR storage must be rejected so no dangling pointer escapes.
                            return (S_OK, DynComValue.from_pwstr("dangling"))
                        if slot == 5:
                            if mode[0] == "owned_handle_ref":
                                return (S_OK, DynComValue.from_owned_handle(owned_event_box[0]))
                            if mode[0] == "owned_handle_val":
                                return (S_OK, owned_gdi_val_box[0])
                        if slot == 6:
                            return DynComValue.from_owned_handle(owned_event_box[0])
                        if slot == 7:
                            return (S_OK, DynComValue.from_handle(raw_gdi_handle[0]))
                        if slot == 8:
                            # Pin a live i32 direct return, then fail on bad second output
                            return (DynComValue.from_i32(7), "not-a-dyn-com-value")
                        if slot == 9:
                            # Pin a live COM interface output, then fail on released second output
                            released = DynComValue.from_i32(1)
                            released.release()
                            return (payload_view, released)
                        return E_FAIL

                    with create_sink_handle(sink_iface, cb) as sink:
                        view = sink.value
                        rc_before = _iunknown_refcount(payload_view)

                        # 1. Core rollback on mismatched 3rd output must NOT leak output 0 or output 1!
                        with pytest.raises(OSError) as exc_info:
                            sink_iface.method(3).invoke_all(view, [])
                        assert exc_info.value.winerror == E_FAIL
                        gc.collect()
                        assert _iunknown_refcount(payload_view) == rc_before

                        # 2. Failing HRESULT int short-circuit without fabricating dummy outputs
                        mode[0] = "failing_hr_short"
                        with pytest.raises(OSError) as exc_info2:
                            sink_iface.method(3).invoke_all(view, [])
                        assert exc_info2.value.winerror == E_NOTIMPL
                        assert _iunknown_refcount(payload_view) == rc_before

                        # 3. Returning a released DynComValue rolls back earlier pinned outputs
                        mode[0] = "released_val"
                        with pytest.raises(OSError) as exc_info3:
                            sink_iface.method(3).invoke_all(view, [])
                        assert exc_info3.value.winerror == E_FAIL
                        gc.collect()
                        assert _iunknown_refcount(payload_view) == rc_before

                        # 4. Returning temporary PWSTR as raw data_pointer output fails closed
                        with pytest.raises(OSError) as exc_info4:
                            sink_iface.method(4).invoke(view, [])
                        assert exc_info4.value.winerror == E_FAIL
                        err_msg = sink.take_error()
                        assert err_msg is not None and "temporary local storage" in err_msg

                        # 5. Returning DynComOwnedHandle (OwnedHandleRef) as out or direct return fails closed
                        #    without closing the handle or leaking a dangling handle address!
                        raw_ev = kernel32.CreateEventW(None, 1, 0, None)
                        assert raw_ev
                        with adopt_owned_handle(int(raw_ev), "CloseHandle") as owned_ev:
                            owned_event_box.append(owned_ev)
                            mode[0] = "owned_handle_ref"
                            with pytest.raises(OSError) as exc_info5:
                                sink_iface.method(5).invoke(view, [])
                            assert exc_info5.value.winerror == E_FAIL
                            err5 = sink.take_error()
                            assert err5 is not None and "owned Win32 handle" in err5
                            # Handle is still live and owned exclusively by `owned_ev`
                            assert not owned_ev.is_released
                            assert kernel32.SetEvent(owned_ev.value) != 0

                            # Direct return path also rejects OwnedHandleRef (zeros native return)
                            direct_res = sink_iface.method(6).invoke(view, [])
                            assert direct_res is not None and direct_res.to_handle() == 0
                            err6 = sink.take_error()
                            assert err6 is not None and "owned Win32 handle" in err6
                            assert not owned_ev.is_released
                            owned_event_box.clear()

                        # 6. Returning OwnedComStorage::OwnedHandle DynComValue also fails closed
                        rgn = gdi32.CreateRectRgn(0, 0, 10, 10)
                        assert rgn
                        raw_gdi_handle[0] = int(rgn)
                        owned_gdi_val = sink_iface.method(7).invoke(view, [])
                        assert owned_gdi_val is not None
                        with owned_gdi_val:
                            owned_gdi_val_box.append(owned_gdi_val)
                            mode[0] = "owned_handle_val"
                            with pytest.raises(OSError) as exc_info7:
                                sink_iface.method(5).invoke(view, [])
                            assert exc_info7.value.winerror == E_FAIL
                            err7 = sink.take_error()
                            assert err7 is not None and "owned Win32 handle" in err7
                            assert not owned_gdi_val.is_released()
                            owned_gdi_val_box.clear()

                        # 7. Value-return and Void-return multi-output pin rollback drop outputs
                        #    off-GIL before releasing pins, with zero COM refcount leaks.
                        direct_fail = sink_iface.method(8).invoke_all(view, [])
                        assert direct_fail[0].to_int() == 0
                        assert direct_fail[1].is_null()
                        assert sink.take_error() is not None
                        assert _iunknown_refcount(payload_view) == rc_before

                        void_fail = sink_iface.method(9).invoke_all(view, [])
                        assert void_fail[0].is_null()
                        assert void_fail[1].to_int() == 0
                        assert sink.take_error() is not None
                        gc.collect()
                        assert _iunknown_refcount(payload_view) == rc_before

                        view.release()
                    payload_view.release()
            finally:
                sys.unraisablehook = prev_hook

    _run_in_thread(worker)


def test_sink_callback_pointers_expire_on_return_and_reject_raw_data_pointer() -> None:
    """Verify callback-borrowed pointers are invalidated on callback exit (no UAF),
    cannot be read from other threads or returned as outputs, arbitrary
    `from_data_pointer(0x1)` fails closed with TypeError (no 0xC0000005 AV),
    and dynwinrt-owned PWSTR/PSTR/REFGUID values remain safely readable under lock."""

    def worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            iid = "90123456-4444-4000-8000-000000000039"
            iface = (
                DynComInterface.register_iunknown("Tests.ICallbackPointerScopeSink", iid)
                .add_method_at(
                    3,
                    "Inspect",
                    DynComMethodSig()
                    .add_nullable_in(DynComType.pwstr())
                    .add_nullable_in(DynComType.pstr())
                    .add_nullable_in(DynComType.refguid()),
                )
                .add_method_at(
                    4,
                    "EchoBorrowedPtr",
                    DynComMethodSig()
                    .add_in(DynComType.pwstr())
                    .add_out(DynComType.data_pointer()),
                )
            )

            stashed: list[DynComValue] = []
            live_reads: list[tuple[str | None, str | None, str | None]] = []
            cross_thread_errors: list[str] = []
            check_cross_thread = [True]

            def cb(slot: int, *args: DynComValue) -> Any:
                if slot == 3:
                    w_val, a_val, g_val = args
                    stashed.extend((w_val, a_val, g_val))
                    w = copy_callback_wide_string(w_val)
                    a = copy_callback_ansi_string(a_val)
                    g: str | None
                    if g_val.is_null():
                        with pytest.raises(ValueError, match="null"):
                            copy_callback_guid(g_val)
                        g = None
                    else:
                        g = copy_callback_guid(g_val).to_string().upper()
                    live_reads.append((w, a, g))

                    # Even while the callback is active, another thread must NOT read
                    # the callback-borrowed pointer (prevents free-threaded race on exit).
                    if check_cross_thread[0]:
                        check_cross_thread[0] = False

                        def foreign_read() -> None:
                            try:
                                copy_callback_wide_string(w_val)
                            except RuntimeError as exc:
                                cross_thread_errors.append(str(exc))

                        _run_in_thread(foreign_read)
                    return S_OK
                if slot == 4:
                    # Returning the callback-borrowed pointer itself as an output must fail closed.
                    return (S_OK, args[0])
                return E_FAIL

            unraisable: list[Any] = []
            prev_hook = sys.unraisablehook
            sys.unraisablehook = unraisable.append
            try:
                with create_sink_handle(iface, cb) as sink:
                    view = sink.value
                    guid_str = "11223344-5566-7788-99AA-BBCCDDEEFF00"

                    pw = DynComValue.from_pwstr("live-wide-secret")
                    pa = DynComValue.from_pstr("live-ansi-secret")
                    pg = DynComValue.from_refguid(guid_str)
                    iface.method(3).invoke(view, [pw, pa, pg])
                    # Release caller backing buffers immediately after return.
                    pw.release()
                    pa.release()
                    pg.release()

                    assert live_reads == [("live-wide-secret", "live-ansi-secret", guid_str)]
                    assert len(cross_thread_errors) == 1
                    assert "another thread" in cross_thread_errors[0]

                    # Stashed callback arguments MUST be invalidated once callback exited!
                    stashed_w, stashed_a, stashed_g = stashed[0], stashed[1], stashed[2]
                    assert stashed_w.is_null()
                    with pytest.raises(RuntimeError, match="no longer valid"):
                        copy_callback_wide_string(stashed_w)
                    with pytest.raises(RuntimeError, match="no longer valid"):
                        copy_callback_ansi_string(stashed_a)
                    with pytest.raises(RuntimeError, match="no longer valid"):
                        copy_callback_guid(stashed_g)
                    with pytest.raises(RuntimeError, match="no longer valid"):
                        stashed_w.to_pointer()
                    with pytest.raises(RuntimeError, match="no longer valid"):
                        stashed_w.to_handle()

                    # Nullable NULL callback pointers work cleanly inside the live callback,
                    # and also expire cleanly once the callback returns.
                    stashed.clear()
                    iface.method(3).invoke(
                        view,
                        [
                            DynComValue.from_pwstr(None),
                            DynComValue.from_pstr(None),
                            DynComValue.from_refguid(None),
                        ],
                    )
                    assert live_reads[-1] == (None, None, None)
                    with pytest.raises(RuntimeError, match="no longer valid"):
                        copy_callback_wide_string(stashed[0])

                    # Returning a callback-borrowed pointer as an output fails closed.
                    with pytest.raises(OSError) as exc_out:
                        iface.method(4).invoke(view, [DynComValue.from_pwstr("no-escape")])
                    assert exc_out.value.winerror == E_FAIL
                    err_out = sink.take_error()
                    assert err_out is not None and "callback-borrowed pointer" in err_out

                    # Arbitrary raw data_pointer(0x1) MUST fail closed with TypeError (zero AV!).
                    bad_ptr = DynComValue.from_data_pointer(0x1)
                    with pytest.raises(TypeError, match="callback pointer"):
                        copy_callback_wide_string(bad_ptr)
                    with pytest.raises(TypeError, match="callback pointer"):
                        copy_callback_ansi_string(bad_ptr)
                    with pytest.raises(TypeError, match="callback pointer"):
                        copy_callback_guid(bad_ptr)

                    # Dynwinrt-owned PWSTR / PSTR / REFGUID / Null values work safely under lock,
                    # enforce matching kinds, and fail closed after release().
                    owned_w = DynComValue.from_pwstr("owned-wide")
                    owned_a = DynComValue.from_pstr("owned-ansi")
                    owned_g = DynComValue.from_refguid(guid_str)
                    assert copy_callback_wide_string(owned_w) == "owned-wide"
                    assert copy_callback_wide_string(DynComValue.from_pwstr(None)) is None
                    assert copy_callback_wide_string(DynComValue.null_value()) is None
                    assert copy_callback_ansi_string(owned_a) == "owned-ansi"
                    assert copy_callback_ansi_string(DynComValue.from_pstr(None)) is None
                    assert copy_callback_ansi_string(DynComValue.null_value()) is None
                    assert copy_callback_guid(owned_g).to_string().upper() == guid_str
                    with pytest.raises(ValueError, match="null"):
                        copy_callback_guid(DynComValue.from_refguid(None))
                    with pytest.raises(ValueError, match="null"):
                        copy_callback_guid(DynComValue.null_value())

                    # Mismatched owned pointer kinds are rejected.
                    with pytest.raises(TypeError):
                        copy_callback_wide_string(owned_a)
                    with pytest.raises(TypeError):
                        copy_callback_ansi_string(owned_w)
                    with pytest.raises(TypeError):
                        copy_callback_guid(owned_w)

                    owned_w.release()
                    with pytest.raises(RuntimeError, match="released"):
                        copy_callback_wide_string(owned_w)
                    owned_a.release()
                    owned_g.release()
                    view.release()
            finally:
                sys.unraisablehook = prev_hook

    _run_in_thread(worker)


# ======================================================================
# 5. Exceptions, sys.unraisablehook, Coroutine Rejection & ContextVars
# ======================================================================


def test_sink_exception_hresult_unraisable_coroutine_and_contextvars() -> None:
    def worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            iid = "90123456-5555-4000-8000-000000000040"
            iface = (
                DynComInterface.register_iunknown("Tests.IErrorAndAsyncSink", iid)
                .add_method_at(3, "Ping", DynComMethodSig())
                .add_method_at(4, "GetNum", DynComMethodSig().add_out(DynComType.i32()))
            )

            # Eager rejection of non-callable, async def, async gen, and async __call__
            with pytest.raises(TypeError):
                create_sink_handle(iface, 12345)  # type: ignore[arg-type]

            async def async_fn(slot: int) -> int:
                return 0

            async def async_gen(slot: int) -> Any:
                yield 0

            class AsyncObj:
                async def __call__(self, slot: int) -> int:
                    return 0

            for bad in (async_fn, async_gen, AsyncObj()):
                with pytest.raises(TypeError, match="synchronous"):
                    create_sink_handle(iface, bad)

            # ContextVar captured at sink creation time is visible inside callback
            ctx_var: contextvars.ContextVar[str] = contextvars.ContextVar("sink_ctx", default="unset")
            seen_ctx: list[str] = []
            behavior = ["ctx"]

            async def _coro() -> int:
                return 0

            def handler(slot: int) -> Any:
                if behavior[0] == "ctx":
                    seen_ctx.append(ctx_var.get())
                    return S_OK
                if behavior[0] == "oserror":
                    raise OSError(0, "denied", None, E_ACCESSDENIED)
                if behavior[0] == "custom_hr":
                    err = RuntimeError("custom hr")
                    setattr(err, "hresult", 0x80070005)
                    raise err
                if behavior[0] == "positive_hr":
                    err = RuntimeError("positive hr must fail closed")
                    setattr(err, "hresult", 0)
                    raise err
                if behavior[0] == "coro_top":
                    return _coro()
                if behavior[0] == "coro_tuple":
                    return (S_OK, _coro())
                return S_OK

            token = ctx_var.set("captured-at-create")
            try:
                sink = create_sink_handle(iface, handler)
            finally:
                ctx_var.reset(token)

            unraisable: list[Any] = []
            prev_hook = sys.unraisablehook
            sys.unraisablehook = unraisable.append
            try:
                with sink:
                    view = sink.value
                    # Outer context is now "unset", but sink sees "captured-at-create"
                    assert ctx_var.get() == "unset"
                    iface.method(3).invoke(view, [])
                    assert seen_ctx == ["captured-at-create"]

                    # OSError(winerror=E_ACCESSDENIED) -> E_ACCESSDENIED + unraisablehook
                    behavior[0] = "oserror"
                    with pytest.raises(OSError) as e1:
                        iface.method(3).invoke(view, [])
                    assert e1.value.winerror == E_ACCESSDENIED
                    assert len(unraisable) == 1
                    assert sink.take_error() is not None
                    assert sink.take_error() is None

                    # Custom exception with unsigned hex `.hresult = 0x80070005`
                    behavior[0] = "custom_hr"
                    with pytest.raises(OSError) as e2:
                        iface.method(3).invoke(view, [])
                    assert e2.value.winerror == E_ACCESSDENIED

                    # Positive `.hresult = 0` must NEVER turn exception into S_OK
                    behavior[0] = "positive_hr"
                    with pytest.raises(OSError) as e3:
                        iface.method(3).invoke(view, [])
                    assert e3.value.winerror == E_FAIL

                    # Returning a coroutine (top-level or inside output tuple) fails closed
                    # and closes the coroutine with ZERO RuntimeWarning!
                    with warnings.catch_warnings(record=True) as caught_warnings:
                        warnings.simplefilter("always", RuntimeWarning)
                        behavior[0] = "coro_top"
                        with pytest.raises(OSError) as e4:
                            iface.method(3).invoke(view, [])
                        assert e4.value.winerror == E_FAIL

                        behavior[0] = "coro_tuple"
                        with pytest.raises(OSError) as e5:
                            iface.method(4).invoke(view, [])
                        assert e5.value.winerror == E_FAIL
                        gc.collect()
                    unawaited = [
                        w for w in caught_warnings if "was never awaited" in str(w.message)
                    ]
                    assert unawaited == []

                    view.release()
            finally:
                sys.unraisablehook = prev_hook

    _run_in_thread(worker)


# ======================================================================
# 6. Reentrancy, Cross-Thread Rejection, Final-Release & Concurrent Stress
# ======================================================================


def test_sink_reentrancy_and_apartment_close_guard() -> None:
    def worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED) as apt:
            iid = "90123456-6666-4000-8000-000000000050"
            iface = (
                DynComInterface.register_iunknown("Tests.IReentrantSink", iid)
                .add_method_at(3, "Outer", DynComMethodSig().add_in(DynComType.i32()))
                .add_method_at(4, "Inner", DynComMethodSig().add_in(DynComType.i32()))
                .add_method_at(5, "SelfDisconnect", DynComMethodSig())
            )
            trace: list[tuple[int, int]] = []
            view_box: list[DynComValue] = []
            sink_box: list[DynComSinkHandle] = []

            def cb(slot: int, *args: DynComValue) -> int:
                if slot == 3:
                    val = args[0].to_int()
                    trace.append((3, val))
                    # Reentrant call into slot 4 on the same sink must work without deadlock!
                    iface.method(4).invoke(view_box[0], [DynComValue.from_i32(val + 1)])
                    # Attempting to close the final ComApartment inside a callback must fail closed!
                    with pytest.raises(RuntimeError, match="synchronous native callback"):
                        apt.close()
                    return S_OK
                if slot == 4:
                    trace.append((4, args[0].to_int()))
                    return S_OK
                if slot == 5:
                    # Reentrant dispose() inside callback must not deadlock or UAF!
                    sink_box[0].dispose()
                    return S_OK
                return E_FAIL

            sink = create_sink_handle(iface, cb)
            sink_box.append(sink)
            view = sink.value
            view_box.append(view)

            iface.method(3).invoke(view, [DynComValue.from_i32(10)])
            assert trace == [(3, 10), (4, 11)]
            assert apt.is_active

            # Reentrant dispose() from slot 5 succeeds for the in-flight call, then closes sink.
            iface.method(5).invoke(view, [])
            assert sink.is_disconnected
            assert sink.is_released
            with pytest.raises(OSError) as exc_info:
                iface.method(4).invoke(view, [DynComValue.from_i32(1)])
            assert exc_info.value.winerror == E_FAIL

            view.release()
            view_box.clear()
            sink_box.clear()

            # Handler `__del__` finalizer reentering `dispose()` during sink disposal
            # must succeed cleanly without hitting "disposal is already in progress".
            finalized: list[str] = []

            class ReentrantDelHandler:
                def __init__(self) -> None:
                    self.owner: weakref.ref[DynComSinkHandle] | None = None

                def dispatch(self, slot: int, *_args: DynComValue) -> int:
                    return S_OK

                def __del__(self) -> None:
                    if self.owner is not None:
                        owner = self.owner()
                        if owner is not None:
                            owner.dispose()
                    finalized.append("handler")

            h = ReentrantDelHandler()
            h_ref = weakref.ref(h)
            s = create_sink_handle(iface, h.dispatch)
            h.owner = weakref.ref(s)
            del h
            s.dispose()
            assert h_ref() is None
            assert finalized == ["handler"]

            # copy_callback_* must reject numeric Handle values (never treat handle bits as string ptr).
            handle_val = DynComValue.from_handle(0x1234)
            with pytest.raises(TypeError, match="callback pointer"):
                copy_callback_wide_string(handle_val)
            with pytest.raises(TypeError, match="callback pointer"):
                copy_callback_ansi_string(handle_val)
            with pytest.raises(TypeError, match="callback pointer"):
                copy_callback_guid(handle_val)

    _run_in_thread(worker)


def test_sink_cross_thread_rejection_and_release_semantics() -> None:
    def worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            iid = "90123456-7777-4000-8000-000000000060"
            iface = DynComInterface.register_iunknown("Tests.IThreadSink", iid).add_method_at(
                3, "Ping", DynComMethodSig()
            )
            calls = [0]

            class Handler:
                def dispatch(self, slot: int) -> int:
                    calls[0] += 1
                    return S_OK

            handler = Handler()
            handler_ref = weakref.ref(handler)
            sink = create_sink_handle(iface, handler.dispatch)
            del handler
            view = sink.value

            # Cross-thread handle methods fail closed with RuntimeError.
            def wrong_thread_ops() -> None:
                with ComApartment(COINIT_MULTITHREADED):
                    with pytest.raises(RuntimeError, match="owning COM apartment thread"):
                        _ = sink.value
                    with pytest.raises(RuntimeError, match="owning COM apartment thread"):
                        sink.release()
                    with pytest.raises(RuntimeError, match="owning COM apartment thread"):
                        sink.dispose()
                    with pytest.raises(RuntimeError, match="owning COM apartment thread"):
                        with sink:
                            pass

            _run_in_thread(wrong_thread_ops)

            # Raw cross-thread vtable invocation returns RPC_E_WRONG_THREAD without calling Python.
            cap = to_capsule(view)
            raw_ptr = _capsule_raw_ptr(cap)

            def raw_cross_thread_call() -> int:
                vtable_ptr = ctypes.c_void_p.from_address(raw_ptr).value
                assert vtable_ptr
                fn_addr = ctypes.c_void_p.from_address(
                    vtable_ptr + 3 * ctypes.sizeof(ctypes.c_void_p)
                ).value
                assert fn_addr
                proto = ctypes.WINFUNCTYPE(ctypes.c_int32, ctypes.c_void_p)
                return int(proto(fn_addr)(raw_ptr))

            hr = _run_in_thread(raw_cross_thread_call)
            assert hr == RPC_E_WRONG_THREAD
            assert calls[0] == 0
            del cap

            # handle.release() drops handle's ref without disconnecting retained `view`.
            sink.release()
            assert sink.is_released
            assert not sink.is_disconnected
            assert handler_ref() is not None
            with pytest.raises(RuntimeError, match="released"):
                _ = sink.value

            iface.method(3).invoke(view, [])
            assert calls[0] == 1

            # Releasing final native view disconnects control and drops Python handler!
            view.release()
            gc.collect()
            assert sink.is_disconnected
            assert handler_ref() is None

    _run_in_thread(worker)


def test_sink_concurrent_disconnect_stress() -> None:
    def worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            iid = "90123456-8888-4000-8000-000000000070"
            iface = DynComInterface.register_iunknown("Tests.IStressSink", iid).add_method_at(
                3, "Add", DynComMethodSig().add_in(DynComType.i32()).add_out(DynComType.i32())
            )
            for _round in range(5):
                with create_sink_handle(
                    iface, lambda slot, v: (S_OK, DynComValue.from_i32(v.to_int() + 1))
                ) as sink:
                    view = sink.value
                    method = iface.method(3)
                    barrier = threading.Barrier(2)

                    def disconnector() -> None:
                        barrier.wait()
                        sink.disconnect()

                    t = threading.Thread(target=disconnector)
                    t.start()
                    barrier.wait()

                    ok_count = 0
                    closed_count = 0
                    for i in range(150):
                        try:
                            out = method.invoke(view, [DynComValue.from_i32(i)])
                            assert out is not None and out.to_int() == i + 1
                            ok_count += 1
                        except OSError as err:
                            assert err.winerror == E_FAIL
                            closed_count += 1
                    t.join(timeout=10)
                    assert not t.is_alive()
                    assert ok_count + closed_count == 150
                    assert sink.is_disconnected
                    view.release()

    _run_in_thread(worker)


# ======================================================================
# 7. GC Cycle Breaking, STA ComApartment Drain & Subprocess Shutdown
# ======================================================================


def test_sink_gc_cycle_breaks_only_when_unique_and_on_foreign_thread() -> None:
    def worker() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            iid = "90123456-9999-4000-8000-000000000080"
            iface = DynComInterface.register_iunknown("Tests.IGcCycleSink", iid).add_method_at(
                3, "Ping", DynComMethodSig()
            )

            class Handler:
                owner: DynComSinkHandle | None = None

                def dispatch(self, slot: int) -> int:
                    return S_OK

            # Case 1: Owner-only cycle collected on owner thread once external view releases.
            h1 = Handler()
            s1 = create_sink_handle(iface, h1.dispatch)
            assert gc.is_tracked(s1)
            h1.owner = s1
            h1_ref, s1_ref = weakref.ref(h1), weakref.ref(s1)
            view = s1.value
            del h1, s1

            gc.collect()
            # External native `view` retains sink -> GC must preserve cycle!
            assert h1_ref() is not None and s1_ref() is not None
            iface.method(3).invoke(view, [])

            view.release()
            gc.collect()
            assert s1_ref() is None and h1_ref() is None

            # Case 2: Foreign-thread GC breaks owner-only cycle without error.
            h2 = Handler()
            s2 = create_sink_handle(iface, h2.dispatch)
            h2.owner = s2
            h2_ref, s2_ref = weakref.ref(h2), weakref.ref(s2)
            box: list[Any] = [s2]
            del h2, s2

            def collect_on_foreign() -> None:
                box.clear()
                gc.collect()

            _run_in_thread(collect_on_foreign)
            gc.collect()
            assert s2_ref() is None and h2_ref() is None

    _run_in_thread(worker)


def test_sta_com_apartment_drains_host_sink_handler_cycle_cleanly() -> None:
    """Verify `Python handler -> FileOpenDialog -> Advise(Native Sink) -> Python handler`
    is broken cleanly by `ComApartment.__exit__` before `CoUninitialize()`, even if
    the user dropped `DynComSinkHandle` without calling `Unadvise` or `dispose()`."""

    def worker() -> None:
        handler_ref: weakref.ref[Any]
        host_box_ref: weakref.ref[Any]
        sink_ref: weakref.ref[DynComSinkHandle]

        with ComApartment(COINIT_APARTMENTTHREADED):
            file_dialog_iface = _make_ifiledialog_iface()
            events_iface = _make_ifiledialogevents_iface()
            dialog = co_create_instance(CLSID_FILE_OPEN_DIALOG, IID_IFILE_DIALOG)

            class HostHolder:
                def __init__(self, obj: DynComValue) -> None:
                    self.obj = obj

            class CyclicHandler:
                def __init__(self, holder: HostHolder) -> None:
                    self.holder = holder
                    self.sink: DynComSinkHandle | None = None

                def on_event(self, slot: int, *_args: DynComValue) -> int:
                    return E_NOTIMPL

            holder = HostHolder(dialog)
            handler = CyclicHandler(holder)
            sink = create_sink_handle(events_iface, handler.on_event)
            handler.sink = sink
            sink_view = sink.value
            cookie_val = file_dialog_iface.method(7).invoke(dialog, [sink_view])
            assert cookie_val is not None and cookie_val.to_int() != 0
            sink_view.release()

            handler_ref = weakref.ref(handler)
            host_box_ref = weakref.ref(holder)
            sink_ref = weakref.ref(sink)
            # Intentionally drop all local references without Unadvise() or sink.dispose()!
            del handler, holder, dialog, sink
            gc.collect()
            # Cycle keeps everything alive while inside the apartment.
            assert handler_ref() is not None and host_box_ref() is not None

        # ComApartment.__exit__ drained sinks first (disconnecting handler), then released
        # FileOpenDialog before CoUninitialize().
        gc.collect()
        assert sink_ref() is None
        assert host_box_ref() is None
        assert handler_ref() is None

    _run_in_thread(worker)


def test_interpreter_shutdown_disconnects_retained_com_sinks_cleanly() -> None:
    script = """
import dynwinrt.com as com
import dynwinrt.com.abi as u

com.initialize_com(com.COINIT_APARTMENTTHREADED)
iface = u.DynComInterface.register_iunknown(
    "Tests.IShutdownSink", "90123456-AAAA-4000-8000-000000000090"
).add_method_at(3, "Ping", u.DynComMethodSig())

# Intentionally retain sink and view at module global scope until interpreter exit.
retained_sink = u.create_sink_handle(iface, lambda slot: 0)
retained_view = retained_sink.value
iface.method(3).invoke(retained_view, [])
print("shutdown-sink-ok")
"""
    proc = subprocess.run(
        [sys.executable, "-c", script],
        capture_output=True,
        text=True,
        timeout=30,
        check=False,
    )
    assert proc.returncode == 0, f"stdout={proc.stdout}\nstderr={proc.stderr}"
    assert "shutdown-sink-ok" in proc.stdout


# ======================================================================
# 8. Strict Typing Checks (mypy --strict & pyright strict on 3.12 & 3.13)
# ======================================================================


def test_com_sinks_stubs_mypy_and_pyright_strict(tmp_path: Path) -> None:
    positive = tmp_path / "com_sinks_positive.py"
    positive.write_text(
        """
from __future__ import annotations
from dynwinrt import WinGUID
import dynwinrt.com as com
import dynwinrt.com.abi as com_abi

iface = com_abi.DynComInterface.register_iunknown(
    "Tests.ITypedSink", "90123456-BBBB-4000-8000-000000000001"
).add_method_at(3, "Ping", com_abi.DynComMethodSig())


def _sink_cb(slot: int, *args: com_abi.DynComValue) -> int:
    _ = (slot, args)
    return 0


def _obj_cb(iid: str, slot: int, *args: com_abi.DynComValue) -> int:
    _ = (iid, slot, args)
    return 0


with com_abi.create_sink_handle(iface, _sink_cb) as sink:
    _h: com.DynComSinkHandle = sink
    _v: com_abi.DynComValue = sink.value
    _v2: com_abi.DynComValue = sink.to_value()
    _disc: bool = sink.is_disconnected
    _closed: bool = sink.is_closed
    _rel: bool = sink.is_released
    _iids: tuple[WinGUID, ...] = sink.iids
    _err: str | None = sink.take_error()
    sink.disconnect()
    sink.release()
    sink.dispose()

with com_abi.create_object_handle([iface], _obj_cb) as obj:
    _obj_v: com_abi.DynComValue = obj.value

_ws: str | None = com_abi.copy_callback_wide_string(_v)
_as: str | None = com_abi.copy_callback_ansi_string(_v)
_g: WinGUID = com_abi.copy_callback_guid(_v)
_bs: str | None = com_abi.copy_callback_bstr(_v)
_ = (_h, _v2, _disc, _closed, _rel, _iids, _err, _obj_v, _ws, _as, _g, _bs)
""".strip()
        + "\n",
        encoding="utf-8",
    )
    negative = tmp_path / "com_sinks_negative.py"
    negative.write_text(
        """
from __future__ import annotations
import dynwinrt.com as com
import dynwinrt.com.abi as com_abi


def _sink_cb(slot: int) -> int:
    return slot


def _obj_cb(iid: str, slot: int) -> int:
    _ = iid
    return slot


_leak = com.create_sink_handle  # type: ignore[attr-defined]
_leak2 = com.create_object_handle  # type: ignore[attr-defined]
com_abi.create_sink_handle("not-an-iface", _sink_cb)  # type: ignore[arg-type]
com_abi.create_object_handle(123, _obj_cb)  # type: ignore[arg-type]
com_abi.copy_callback_wide_string("not-a-val")  # type: ignore[arg-type]
com_abi.copy_callback_guid(123)  # type: ignore[arg-type]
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

    def _resolve_pyright_command() -> list[str] | None:
        configured = os.environ.get("DYNWINRT_PYRIGHT")
        if configured:
            path = Path(configured)
            if len(path.parts) > 1 or path.is_absolute():
                assert path.is_file(), f"Configured DYNWINRT_PYRIGHT does not exist: {path}"
                return [str(path)]
            found = shutil.which(configured)
            assert found is not None, f"Configured DYNWINRT_PYRIGHT command not found: {configured}"
            return [found]
        for candidate in ("pyright.cmd", "pyright"):
            found = shutil.which(candidate)
            if found:
                return [found]
        venv_pyright = Path(sys.executable).parent / "pyright.exe"
        if venv_pyright.is_file():
            return [str(venv_pyright)]
        if importlib.util.find_spec("pyright") is not None:
            return [sys.executable, "-m", "pyright"]
        return None

    pyright_cmd = _resolve_pyright_command()
    if pyright_cmd is None:
        assert os.environ.get("DYNWINRT_REQUIRE_PYRIGHT") != "1", (
            "pyright is required (DYNWINRT_REQUIRE_PYRIGHT=1); "
            "set DYNWINRT_PYRIGHT or install pyright"
        )
    else:
        pyright_config = tmp_path / "pyrightconfig.json"
        pyright_config.write_text(
            '{"typeCheckingMode": "strict", "reportUnnecessaryTypeIgnoreComment": true}\n',
            encoding="utf-8",
        )
        pyright_negative = tmp_path / "com_sinks_pyright_negative.py"
        pyright_negative.write_text(
            """
from __future__ import annotations
import dynwinrt.com as com
import dynwinrt.com.abi as com_abi


def _sink_cb(slot: int) -> int:
    return slot


def _obj_cb(iid: str, slot: int) -> int:
    _ = iid
    return slot


com.create_sink_handle  # pyright: ignore[reportAttributeAccessIssue, reportUnknownMemberType]
com.create_object_handle  # pyright: ignore[reportAttributeAccessIssue, reportUnknownMemberType]
com_abi.create_sink_handle("not-an-iface", _sink_cb)  # pyright: ignore[reportArgumentType]
com_abi.create_object_handle(123, _obj_cb)  # pyright: ignore[reportArgumentType]
com_abi.copy_callback_wide_string("not-a-val")  # pyright: ignore[reportArgumentType]
com_abi.copy_callback_guid(123)  # pyright: ignore[reportArgumentType]
""".strip()
            + "\n",
            encoding="utf-8",
        )
        for py_ver in ("3.12", "3.13"):
            pr = subprocess.run(
                [
                    *pyright_cmd,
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