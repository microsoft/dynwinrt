# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""End-to-end live runtime tests for Wave 8 PR W8-7 generated Python `*Unsafe`
companions, PEP 562 lazy `com/unsafe` index, `support.json`, and PEP 517 wheels.

Exercises generated `*Unsafe` classes against ABI-accurate full-vtable COM
fixtures and real Windows COM/Win32 resources (`CoTaskMemAlloc`, GDI `HBITMAP`,
`CoGetMalloc` `IMalloc`, `IShellLinkW`):
- Single output (`ownership=...`, `cleanup=...`, `nullable=...`, `slot=...`)
- Multi-output `NamedTuple` (`PointerOutput`, attribute + unpacking access)
- `ownership="com"` with `iid=` and `as_type=` projection + refcount conservation
- `DirectReturn` pointer and handle (`ID3DBlobUnsafe`, `ID2D1HwndRenderTargetUnsafe`)
- `InterfaceReplacement` (`consumes_old` pre-dispatch in-place rollback via
  `DynComRaw._rollback_transfer`, post-entry replacement, `preserves_old`,
  `unchanged` violation cleanup, owner non-aliasing)
- `CountedBuffer` fixed-length (`CountConst = 128`) & bounded memory enforcement
- Failure dirty outputs (`DynComUnsafeError(OSError)` preserving signed HRESULT
  `winerror`, single-use `.take()`, auto-owned cleanup, `ExceptionGroup` when
  cleanup also fails)
- Deterministic `with` release & `weakref.finalize` fallback on `UnsafeOwnedPointer`
- PEP 517 `--emit-wheel` install, import, `importlib.resources.files(...)`
"""

from __future__ import annotations

import ctypes
from ctypes import wintypes
import gc
import json
import os
import shutil
import subprocess
import sys
import threading
import uuid
import zipfile
from pathlib import Path
from typing import Any

import pytest

from dynwinrt.com import (
    COINIT_APARTMENTTHREADED,
    ComApartment,
    DynComOwnedHandle,
)
from dynwinrt.com.abi import DynComValue, co_get_malloc
from dynwinrt.com.unsafe import (
    DynComRawMemory,
    DynComRawOwnedComPointer,
    DynComRawPointer,
    adopt_owned_com_pointer,
)

REPO_ROOT = Path(__file__).resolve().parents[3]
PTR_SIZE = ctypes.sizeof(ctypes.c_void_p)

IID_IUNKNOWN = "00000000-0000-0000-C000-000000000046"

S_OK = 0
E_NOTIMPL = -2147467263  # 0x80004001
E_NOINTERFACE = -2147467262  # 0x80004002
E_FAIL = -2147467259  # 0x80004005
E_OUTOFMEMORY = -2147024882  # 0x8007000E

ole32 = ctypes.WinDLL("ole32", use_last_error=True)
ole32.CoTaskMemAlloc.argtypes = [ctypes.c_size_t]
ole32.CoTaskMemAlloc.restype = ctypes.c_void_p
ole32.CoTaskMemFree.argtypes = [ctypes.c_void_p]
ole32.CoTaskMemFree.restype = None

gdi32 = ctypes.WinDLL("gdi32", use_last_error=True)
gdi32.CreateBitmap.argtypes = [
    ctypes.c_int,
    ctypes.c_int,
    ctypes.c_uint,
    ctypes.c_uint,
    ctypes.c_void_p,
]
gdi32.CreateBitmap.restype = ctypes.c_void_p
gdi32.GetObjectW.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.c_void_p]
gdi32.GetObjectW.restype = ctypes.c_int
gdi32.DeleteObject.argtypes = [ctypes.c_void_p]
gdi32.DeleteObject.restype = wintypes.BOOL


def _resolve_win32_winmd() -> Path | None:
    env = os.environ.get("DYNWINRT_WIN32_WINMD")
    if env and Path(env).is_file():
        return Path(env)
    profile = os.environ.get("USERPROFILE")
    if profile:
        cand = (
            Path(profile)
            / ".nuget"
            / "packages"
            / "Microsoft.Windows.SDK.Win32Metadata.71.0.14-preview"
            / "Windows.Win32.winmd"
        )
        if cand.is_file():
            return cand
    return None


def _resolve_codegen_bin() -> Path:
    for profile in ("debug", "release"):
        cand = REPO_ROOT / "target" / profile / "dynwinrt-codegen.exe"
        if cand.is_file():
            return cand
    subprocess.run(
        ["cargo", "build", "-p", "dynwinrt-codegen"],
        cwd=str(REPO_ROOT),
        check=True,
    )
    return REPO_ROOT / "target" / "debug" / "dynwinrt-codegen.exe"


def _run_in_sta(fn: Any) -> Any:
    """Run `fn()` inside a fresh STA COM apartment on a dedicated OS thread."""
    result: list[Any] = []
    error: list[BaseException] = []

    def target() -> None:
        try:
            with ComApartment(COINIT_APARTMENTTHREADED):
                result.append(fn())
        except BaseException as exc:  # noqa: BLE001
            error.append(exc)

    thread = threading.Thread(target=target)
    thread.start()
    thread.join(timeout=60)
    assert not thread.is_alive(), "STA worker thread timed out"
    if error:
        raise error[0]
    return result[0]


def _iunknown_refcount(raw_ptr: int) -> int:
    vtable_ptr = ctypes.c_void_p.from_address(raw_ptr).value
    assert vtable_ptr
    addref_addr = ctypes.c_void_p.from_address(vtable_ptr + 1 * PTR_SIZE).value
    release_addr = ctypes.c_void_p.from_address(vtable_ptr + 2 * PTR_SIZE).value
    assert addref_addr and release_addr
    proto = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)
    proto(addref_addr)(raw_ptr)
    return int(proto(release_addr)(raw_ptr))


# ======================================================================
# ABI-accurate full-vtable COM fixture builder (truthful IUnknown + exact slots)
# ======================================================================


class _GUID(ctypes.Structure):
    _fields_ = [
        ("Data1", ctypes.c_uint32),
        ("Data2", ctypes.c_uint16),
        ("Data3", ctypes.c_uint16),
        ("Data4", ctypes.c_ubyte * 8),
    ]

    def to_uuid(self) -> uuid.UUID:
        return uuid.UUID(
            fields=(
                self.Data1,
                self.Data2,
                self.Data3,
                self.Data4[0],
                self.Data4[1],
                int.from_bytes(bytes(self.Data4[2:8]), "big"),
            )
        )


QI_FN = ctypes.WINFUNCTYPE(
    ctypes.c_int32, ctypes.c_void_p, ctypes.POINTER(_GUID), ctypes.POINTER(ctypes.c_void_p)
)
ADDREF_FN = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)
RELEASE_FN = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)
STUB_FN = ctypes.WINFUNCTYPE(ctypes.c_int32, ctypes.c_void_p)


def _to_uuid(value: Any) -> uuid.UUID:
    if isinstance(value, uuid.UUID):
        return value
    text = str(value)
    if text.startswith("WinGUID(") and text.endswith(")"):
        text = text[len("WinGUID(") : -1]
    return uuid.UUID(text)


class _FullVtableComObject:
    """Truthful COM object backed by a full-length vtable with exact ABI slots
    and canonical IUnknown reference counting."""

    def __init__(
        self,
        iid_value: Any,
        total_slots: int,
        slot_impls: dict[int, Any],
        extra_iids: tuple[Any, ...] = (),
    ) -> None:
        self.iid = _to_uuid(iid_value)
        self.accepted_iids = {uuid.UUID(IID_IUNKNOWN), self.iid} | {
            _to_uuid(extra) for extra in extra_iids
        }
        self.refcount = 1
        self._callbacks: list[Any] = []

        def qi(
            this: int,
            riid_ptr: Any,
            ppv_ptr: Any,
        ) -> int:
            if not ppv_ptr:
                return -2147467261  # E_POINTER
            requested = riid_ptr.contents.to_uuid()
            if requested in self.accepted_iids:
                self.refcount += 1
                ppv_ptr[0] = this
                return S_OK
            ppv_ptr[0] = 0
            return E_NOINTERFACE

        def addref(_this: int) -> int:
            self.refcount += 1
            return self.refcount

        def release(_this: int) -> int:
            self.refcount -= 1
            return self.refcount

        def not_impl(_this: int) -> int:
            return E_NOTIMPL

        qi_cb = QI_FN(qi)
        addref_cb = ADDREF_FN(addref)
        release_cb = RELEASE_FN(release)
        not_impl_cb = STUB_FN(not_impl)
        self._callbacks.extend([qi_cb, addref_cb, release_cb, not_impl_cb])

        vtbl_array = (ctypes.c_void_p * total_slots)()
        vtbl_array[0] = ctypes.cast(qi_cb, ctypes.c_void_p).value
        vtbl_array[1] = ctypes.cast(addref_cb, ctypes.c_void_p).value
        vtbl_array[2] = ctypes.cast(release_cb, ctypes.c_void_p).value
        for slot in range(3, total_slots):
            cb = slot_impls.get(slot, not_impl_cb)
            if cb is not not_impl_cb:
                self._callbacks.append(cb)
            vtbl_array[slot] = ctypes.cast(cb, ctypes.c_void_p).value

        self._vtbl = vtbl_array

        class _Obj(ctypes.Structure):
            _fields_ = [("lpVtbl", ctypes.c_void_p)]

        self._obj = _Obj(ctypes.addressof(self._vtbl))

    @property
    def address(self) -> int:
        return ctypes.addressof(self._obj)

    def adopt_as_com_value(self) -> DynComValue:
        # Transfer our initial +1 to DynComValue (AddRef first so fixture stays rooted if needed)
        self.refcount += 1
        return adopt_owned_com_pointer(self.address, str(self.iid))

    def adopt_as_owned_pointer(self) -> DynComRawOwnedComPointer:
        self.refcount += 1
        return DynComRawOwnedComPointer.assume_transferred(
            DynComRawPointer.from_address(self.address), str(self.iid)
        )


# ======================================================================
# Session-scoped generated Python `*Unsafe` fixture
# ======================================================================


@pytest.fixture(scope="module")
def generated_unsafe_pkg(tmp_path_factory: pytest.TempPathFactory) -> Path:
    winmd = _resolve_win32_winmd()
    if winmd is None:
        pytest.skip("Windows.Win32.winmd not found (set DYNWINRT_WIN32_WINMD)")

    codegen = _resolve_codegen_bin()
    out_dir = tmp_path_factory.mktemp("py_unsafe_e2e")
    targets = [
        "Windows.Win32.System.Com.IMalloc",
        "Windows.Win32.AI.MachineLearning.WinML.IWinMLEvaluationContext",
        "Windows.Win32.System.ClrHosting.IHostMalloc",
        "Windows.Win32.Graphics.Dxgi.IDXGIObject",
        "Windows.Win32.Graphics.DirectWrite.IDWriteFontFace",
        "Windows.Win32.Graphics.Direct2D.ID2D1GdiInteropRenderTarget",
        "Windows.Win32.Graphics.Direct2D.ID2D1HwndRenderTarget",
        "Windows.Win32.Graphics.Direct3D.ID3DBlob",
        "Windows.Win32.Graphics.Imaging.IWICBitmapEncoder",
        "Windows.Win32.NetworkManagement.NetworkPolicyServer.ISdoMachine2",
        "Windows.Win32.Devices.Fax.IStillImageW",
        "Windows.Win32.Data.Xml.XmlLite.IXmlReader",
        "Windows.Win32.UI.Shell.IExtractImage",
    ]
    res = subprocess.run(
        [
            str(codegen),
            "generate",
            "--winmd",
            str(winmd),
            "--class-name",
            ",".join(targets),
            "--lang",
            "py",
            "--emit-wheel",
            "--output",
            str(out_dir),
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode == 0, f"codegen failed:\n{res.stdout}\n{res.stderr}"

    # Expose `out_dir` on sys.path under an isolated alias package via sys.path.
    sys.path.insert(0, str(out_dir))
    yield out_dir
    if str(out_dir) in sys.path:
        sys.path.remove(str(out_dir))
    for mod_name in list(sys.modules):
        if mod_name == "com" or mod_name.startswith("com."):
            del sys.modules[mod_name]


# ======================================================================
# 1. Lazy index isolation, read-only .support, and runtime exports
# ======================================================================


def test_lazy_index_isolation_and_readonly_support(generated_unsafe_pkg: Path) -> None:
    import com
    import com.unsafe as cu

    assert "IMalloc" in com.__all__
    assert "unsafe" not in com.__all__
    assert not any("Unsafe" in name for name in com.__all__)

    for sym in (
        "PointerOutput",
        "HandleOutput",
        "InterfaceReplacement",
        "UnsafeOwnedPointer",
        "UnsafeInterfaceReplacementResult",
        "UnsafeFailureOutput",
        "DynComUnsafeError",
        "IHostMallocUnsafe",
        "ID3DBlobUnsafe",
        "IDWriteFontFaceUnsafe",
    ):
        assert sym in cu.__all__
        assert getattr(cu, sym) is not None

    with pytest.raises(AttributeError):
        _ = getattr(cu, "NonExistentUnsafeSymbol")

    # `.support` is deeply frozen and readable without disk access.
    sup = cu.ID3DBlobUnsafe.support
    assert sup["schemaVersion"] == 13
    assert sup["interfaceName"] == "Windows.Win32.Graphics.Direct3D.ID3DBlob"
    assert isinstance(sup["methods"], tuple)
    with pytest.raises(TypeError):
        sup["schemaVersion"] = 999  # type: ignore[index]

    # Direct construction of *Unsafe classes and factory-only runtime types fails closed.
    with pytest.raises(TypeError):
        cu.ID3DBlobUnsafe()  # type: ignore[call-arg]
    with pytest.raises(TypeError):
        cu.PointerOutput()  # type: ignore[call-arg]
    with pytest.raises(TypeError):
        cu.HandleOutput()  # type: ignore[call-arg]


def test_unsafe_owned_pointer_retryable_release_and_weakref_finalizer(
    generated_unsafe_pkg: Path,
) -> None:
    import com.unsafe._runtime as rt

    # 1. Failing cleanup keeps `.released == False` and finalizer attached for retry;
    #    succeeding retry detaches finalizer and makes subsequent release() idempotent.
    attempts = [0]

    def flaky_cleanup(_ptr: DynComRawPointer) -> None:
        attempts[0] += 1
        if attempts[0] == 1:
            raise OSError("transient cleanup failure")

    owned = rt.UnsafeOwnedPointer(
        rt._TOKEN,
        DynComRawPointer.null(),
        "co_task_mem",
        flaky_cleanup,
    )
    with pytest.raises(OSError, match="transient cleanup failure"):
        owned.release()
    assert not owned.released
    assert object.__getattribute__(owned, "_finalizer").alive

    owned.release()
    assert owned.released
    assert not object.__getattribute__(owned, "_finalizer").alive
    owned.release()
    assert attempts[0] == 2

    # 2. Static module-level finalizer runs on GC without retaining `self` even after
    #    an earlier explicit release() failure left the finalizer attached.
    gc_calls = [0]

    def fail_then_gc(_ptr: DynComRawPointer) -> None:
        gc_calls[0] += 1
        if gc_calls[0] == 1:
            raise OSError("first release fails")

    orphan = rt.UnsafeOwnedPointer(
        rt._TOKEN,
        DynComRawPointer.null(),
        "co_task_mem",
        fail_then_gc,
    )
    with pytest.raises(OSError, match="first release fails"):
        orphan.release()
    assert not orphan.released
    del orphan
    gc.collect()
    assert gc_calls[0] == 2


# ======================================================================
# 2. Single output (raw, co_task_mem, nullable, slot, weakref.finalize,
#    failure dirty output .take() & DynComUnsafeError winerror)
# ======================================================================


def test_host_malloc_single_output_owned_pointer_and_failure_outputs(
    generated_unsafe_pkg: Path,
) -> None:
    from com.unsafe import (
        DynComUnsafeError,
        IHostMallocUnsafe,
        UnsafeOwnedPointer,
    )

    def worker() -> None:
        alloc_calls = [0]
        freed_addrs: list[int] = []
        mode = ["ok_cotaskmem"]
        dirty_block = [0]

        ALLOC_FN = ctypes.WINFUNCTYPE(
            ctypes.c_int32,
            ctypes.c_void_p,
            ctypes.c_size_t,
            ctypes.c_int32,
            ctypes.POINTER(ctypes.c_void_p),
        )
        FREE_FN = ctypes.WINFUNCTYPE(ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p)

        def on_alloc(_this: int, cb: int, _crit: int, pp_mem: Any) -> int:
            alloc_calls[0] += 1
            if mode[0] == "ok_cotaskmem":
                p = ole32.CoTaskMemAlloc(cb)
                assert p
                ctypes.memmove(p, b"DYNWINRT"[:cb], min(cb, 8))
                pp_mem[0] = p
                return S_OK
            if mode[0] == "ok_null":
                pp_mem[0] = 0
                return S_OK
            if mode[0] == "fail_dirty_raw":
                p = ole32.CoTaskMemAlloc(cb)
                assert p
                dirty_block[0] = p
                pp_mem[0] = p
                return E_OUTOFMEMORY
            if mode[0] == "fail_dirty_cotaskmem":
                p = ole32.CoTaskMemAlloc(cb)
                assert p
                pp_mem[0] = p
                return E_FAIL
            return E_FAIL

        def on_free(_this: int, p_mem: int) -> int:
            freed_addrs.append(p_mem)
            if p_mem:
                ole32.CoTaskMemFree(p_mem)
            return S_OK

        # IHostMalloc has 6 slots: QI(0), AddRef(1), Release(2), Alloc(3), DebugAlloc(4), Free(5)
        fixture = _FullVtableComObject(
            str(IHostMallocUnsafe.IID),
            6,
            {3: ALLOC_FN(on_alloc), 5: FREE_FN(on_free)},
        )
        raw_val = fixture.adopt_as_com_value()
        try:
            with IHostMallocUnsafe.from_value(raw_val) as hm:
                # 1. ownership="co_task_mem" -> UnsafeOwnedPointer + deterministic `with` release
                with hm.alloc(16, 0, ownership="co_task_mem") as owned:
                    assert isinstance(owned, UnsafeOwnedPointer)
                    assert owned.ownership == "co_task_mem"
                    assert not owned.released
                    view = owned.view(8, 1)
                    assert view.read_bytes(0, 8) == b"DYNWINRT"
                    view.release()
                assert owned.released
                owned.release()  # idempotent
                with pytest.raises(RuntimeError):
                    _ = owned.pointer

                # 2. weakref.finalize fallback when `release()` is not called explicitly
                leaked_holder = hm.alloc(16, 0, ownership="co_task_mem")
                assert not leaked_holder.released
                del leaked_holder
                gc.collect()

                # 3. ownership="raw" -> DynComRawPointer + pure pointee input on `free(ptr)`
                raw_ptr = hm.alloc(16, 0, ownership="raw")
                assert isinstance(raw_ptr, DynComRawPointer)
                assert not raw_ptr.is_null
                raw_addr = raw_ptr.address
                hm.free(raw_ptr)
                assert freed_addrs == [raw_addr]

                # 4. Caller-supplied slot + nullable=False vs nullable=True
                mode[0] = "ok_null"
                with DynComRawMemory.allocate(PTR_SIZE, PTR_SIZE) as custom_slot:
                    with pytest.raises(RuntimeError, match="null"):
                        hm.alloc(16, 0, ownership="raw", nullable=False, slot=custom_slot)
                    assert not custom_slot.is_released
                    assert (
                        hm.alloc(16, 0, ownership="raw", nullable=True, slot=custom_slot)
                        is None
                    )
                    assert not custom_slot.is_released

                # 5. Failure dirty output with ownership="raw" -> DynComUnsafeError(OSError)
                mode[0] = "fail_dirty_raw"
                with pytest.raises(DynComUnsafeError) as exc_info:
                    hm.alloc(16, 0, ownership="raw")
                err = exc_info.value
                assert isinstance(err, OSError)
                assert err.winerror == E_OUTOFMEMORY
                assert len(err.unsafe_outputs) == 1
                dirty = err.unsafe_outputs[0]
                assert dirty.parameter == "ppMem"
                assert dirty.mode == "raw"
                assert dirty.pointer.address == dirty_block[0]
                taken = dirty.take()
                assert taken.address == dirty_block[0]
                # Single-use claim: second `.take()` fails closed!
                with pytest.raises(RuntimeError, match="already been taken"):
                    dirty.take()
                hm.free(taken)
                assert freed_addrs[-1] == dirty_block[0]

                # 6. Failure dirty output with auto-owned `co_task_mem` -> auto-cleaned, plain OSError
                mode[0] = "fail_dirty_cotaskmem"
                with pytest.raises(OSError) as auto_exc:
                    hm.alloc(16, 0, ownership="co_task_mem")
                assert not isinstance(auto_exc.value, DynComUnsafeError)
                assert auto_exc.value.winerror == E_FAIL
        finally:
            raw_val.release()
        assert fixture.refcount == 1

    _run_in_sta(worker)


# ======================================================================
# 3. Pre-dispatch allowedModes enforcement & HandleOutput owned cleanup
#    + ExceptionGroup when failure auto-cleanup also fails
# ======================================================================


def test_allowed_modes_handle_cleanup_and_exception_group(
    generated_unsafe_pkg: Path,
) -> None:
    from com.unsafe import (
        ID2D1GdiInteropRenderTargetUnsafe,
        IExtractImageUnsafe,
        IXmlReaderUnsafe,
    )

    def worker() -> None:
        # --- (a) IXmlReader::GetValue (PCWSTR* -> only ["borrowed", "raw"]) ---
        xml_calls = [0]
        sample_wstr = ctypes.create_unicode_buffer("hello-xml")
        GET_VAL_FN = ctypes.WINFUNCTYPE(
            ctypes.c_int32,
            ctypes.c_void_p,
            ctypes.POINTER(ctypes.c_void_p),
            ctypes.POINTER(ctypes.c_uint32),
        )

        def on_get_value(_this: int, ppwsz: Any, pcwch: Any) -> int:
            xml_calls[0] += 1
            ppwsz[0] = ctypes.addressof(sample_wstr)
            if pcwch:
                pcwch[0] = len("hello-xml")
            return S_OK

        # GetValue slot from support metadata
        get_val_slot = next(
            m["absoluteSlot"]
            for m in IXmlReaderUnsafe.support["methods"]
            if m["name"] == "GetValue"
        )
        xml_fixture = _FullVtableComObject(
            str(IXmlReaderUnsafe.IID),
            27,
            {get_val_slot: GET_VAL_FN(on_get_value)},
        )
        xml_raw = xml_fixture.adopt_as_com_value()
        try:
            with (
                IXmlReaderUnsafe.from_value(xml_raw) as reader,
                DynComRawMemory.allocate(4, 4) as len_mem,
            ):
                for bad_mode in (
                    "co_task_mem",
                    "bstr",
                    "local_alloc",
                    "global_alloc",
                    "safe_array",
                    "com",
                ):
                    with pytest.raises(TypeError, match="does not allow ownership"):
                        reader.get_value(len_mem, ownership=bad_mode)  # type: ignore[call-overload]
                with pytest.raises(TypeError):
                    reader.get_value(len_mem, ownership="com", iid=IID_IUNKNOWN)  # type: ignore[call-overload]
                assert xml_calls[0] == 0

                ptr = reader.get_value(len_mem, ownership="borrowed")
                assert ptr.address == ctypes.addressof(sample_wstr)
                assert len_mem.read_u32(0) == len("hello-xml")
                assert xml_calls[0] == 1
        finally:
            xml_raw.release()

        # --- (b) ID2D1GdiInteropRenderTarget::GetDC (HDC* -> only ["borrowed", "raw"]) ---
        gdi_calls = [0]
        GET_DC_FN = ctypes.WINFUNCTYPE(
            ctypes.c_int32, ctypes.c_void_p, ctypes.c_int32, ctypes.POINTER(ctypes.c_void_p)
        )

        def on_get_dc(_this: int, _mode: int, phdc: Any) -> int:
            gdi_calls[0] += 1
            phdc[0] = 0x1234
            return S_OK

        gdi_fixture = _FullVtableComObject(
            str(ID2D1GdiInteropRenderTargetUnsafe.IID),
            5,
            {3: GET_DC_FN(on_get_dc)},
        )
        gdi_raw = gdi_fixture.adopt_as_com_value()
        try:
            with ID2D1GdiInteropRenderTargetUnsafe.from_value(gdi_raw) as gdi:
                for bad_cleanup in (
                    "DeleteDC",
                    "CloseHandle",
                    "DeleteObject",
                    "DestroyIcon",
                    "RegCloseKey",
                    "DestroyMenu",
                ):
                    with pytest.raises(TypeError, match="does not allow cleanup"):
                        gdi.get_dc(0, cleanup=bad_cleanup)  # type: ignore[call-overload]
                assert gdi_calls[0] == 0
                dc_ptr = gdi.get_dc(0, cleanup="borrowed")
                assert dc_ptr.address == 0x1234
                assert gdi_calls[0] == 1
        finally:
            gdi_raw.release()

        # --- (c) IExtractImage::Extract (HBITMAP* -> DeleteObject owned handle + ExceptionGroup) ---
        ext_calls = [0]
        ext_mode = ["ok_bitmap"]
        EXTRACT_FN = ctypes.WINFUNCTYPE(
            ctypes.c_int32, ctypes.c_void_p, ctypes.POINTER(ctypes.c_void_p)
        )

        def on_extract(_this: int, phbmp: Any) -> int:
            ext_calls[0] += 1
            if ext_mode[0] == "ok_bitmap":
                hbmp = gdi32.CreateBitmap(4, 4, 1, 32, None)
                assert hbmp
                phbmp[0] = hbmp
                return S_OK
            # Dirty bogus handle + HRESULT failure -> DeleteObject fails -> ExceptionGroup!
            phbmp[0] = 0xDEADBEEF
            return E_FAIL

        ext_fixture = _FullVtableComObject(
            str(IExtractImageUnsafe.IID),
            5,
            {4: EXTRACT_FN(on_extract)},
        )
        ext_raw = ext_fixture.adopt_as_com_value()
        try:
            with IExtractImageUnsafe.from_value(ext_raw) as ext:
                with pytest.raises(TypeError, match="does not allow cleanup"):
                    ext.extract(cleanup="CloseHandle")  # type: ignore[call-overload]
                assert ext_calls[0] == 0

                bmp_buf = (ctypes.c_byte * 64)()
                with ext.extract(cleanup="DeleteObject") as owned_bmp:
                    assert isinstance(owned_bmp, DynComOwnedHandle)
                    assert owned_bmp.cleanup_kind == "DeleteObject"
                    raw_hbmp = owned_bmp.value
                    assert gdi32.GetObjectW(raw_hbmp, 64, bmp_buf) > 0
                assert owned_bmp.is_released
                assert gdi32.GetObjectW(raw_hbmp, 64, bmp_buf) == 0
                assert gdi32.DeleteObject(raw_hbmp) == 0

                # Native call fails AND dirty handle cleanup fails -> ExceptionGroup!
                ext_mode[0] = "fail_bogus_handle"
                with pytest.raises(ExceptionGroup) as eg_info:
                    ext.extract(cleanup="DeleteObject")
                assert len(eg_info.value.exceptions) == 2
                assert isinstance(eg_info.value.exceptions[0], OSError)
                assert eg_info.value.exceptions[0].winerror == E_FAIL
        finally:
            ext_raw.release()

    _run_in_sta(worker)


# ======================================================================
# 4. `ownership="com"` with `as_type=` projection & refcount conservation
# ======================================================================


def test_dxgi_object_as_type_projection_and_refcounts(
    generated_unsafe_pkg: Path,
) -> None:
    from com import IMalloc
    from com.unsafe import IDXGIObjectUnsafe

    def worker() -> None:
        # Obtain a real Windows IMalloc object to return from IDXGIObject::GetParent!
        real_malloc = co_get_malloc()
        malloc_owner = DynComRawOwnedComPointer.add_ref(real_malloc)
        malloc_addr = malloc_owner.address
        base_rc = _iunknown_refcount(malloc_addr)

        dxgi_calls = [0]
        return_bad_iid = [False]
        bogus_obj = _FullVtableComObject(str(uuid.uuid4()), 3, {})

        GET_PARENT_FN = ctypes.WINFUNCTYPE(
            ctypes.c_int32,
            ctypes.c_void_p,
            ctypes.POINTER(_GUID),
            ctypes.POINTER(ctypes.c_void_p),
        )

        def on_get_parent(_this: int, _riid: Any, pp_parent: Any) -> int:
            dxgi_calls[0] += 1
            if return_bad_iid[0]:
                bogus_obj.refcount += 1
                pp_parent[0] = bogus_obj.address
                return S_OK
            # AddRef real_malloc for caller +1 ownership
            extra = DynComRawOwnedComPointer.add_ref(real_malloc)
            raw_ptr = extra.detach()
            pp_parent[0] = raw_ptr.address
            return S_OK

        # IDXGIObject has 7 slots (QI, AddRef, Release, SetPrivateData, SetPrivateDataInterface, GetPrivateData, GetParent)
        dxgi_fixture = _FullVtableComObject(
            str(IDXGIObjectUnsafe.IID),
            7,
            {6: GET_PARENT_FN(on_get_parent)},
        )
        dxgi_raw = dxgi_fixture.adopt_as_com_value()
        try:
            with (
                IDXGIObjectUnsafe.from_value(dxgi_raw) as dxgi,
                DynComRawMemory.allocate(16, 4) as iid_mem,
            ):
                # Non-registered as_type fails closed BEFORE dispatch!
                with pytest.raises(TypeError):
                    dxgi.get_parent(iid_mem, ownership="com", as_type=object)  # type: ignore[arg-type]
                assert dxgi_calls[0] == 0

                # Valid as_type=IMalloc projects directly to safe IMalloc!
                with dxgi.get_parent(iid_mem, ownership="com", as_type=IMalloc) as parent:
                    assert isinstance(parent, IMalloc)
                    alloc = parent.alloc(32)
                    assert alloc is not None
                    assert parent.get_size(alloc) >= 32
                    parent.free(alloc)
                assert _iunknown_refcount(malloc_addr) == base_rc

                # Valid iid= returns DynComValue with exact refcount conservation!
                with dxgi.get_parent(iid_mem, ownership="com", iid=IMalloc.IID) as raw_parent:
                    assert isinstance(raw_parent, DynComValue)
                    assert not raw_parent.is_null()
                assert _iunknown_refcount(malloc_addr) == base_rc

                # Returning an object failing QI releases the callee's +1 (zero leak!)
                return_bad_iid[0] = True
                assert bogus_obj.refcount == 1
                with pytest.raises(OSError) as qi_exc:
                    dxgi.get_parent(iid_mem, ownership="com", as_type=IMalloc)
                assert qi_exc.value.winerror == E_NOINTERFACE
                assert bogus_obj.refcount == 1
        finally:
            dxgi_raw.release()
            malloc_owner.release()
            real_malloc.release()

    _run_in_sta(worker)


# ======================================================================
# 5. Multi-output NamedTuple & sibling extraction rollback (IDWriteFontFace)
# ======================================================================


def test_font_face_multi_output_namedtuple_and_span_overlap(
    generated_unsafe_pkg: Path,
) -> None:
    from com.unsafe import (
        DynComUnsafeError,
        IDWriteFontFaceUnsafe,
        PointerOutput,
        UnsafeOwnedPointer,
    )

    def worker() -> None:
        ff_calls = [0]
        null_second = [False]
        table_bytes = (ctypes.c_ubyte * 16)(*range(16))

        TRY_GET_FONT_TABLE_FN = ctypes.WINFUNCTYPE(
            ctypes.c_int32,
            ctypes.c_void_p,
            ctypes.c_uint32,
            ctypes.POINTER(ctypes.c_void_p),
            ctypes.POINTER(ctypes.c_uint32),
            ctypes.POINTER(ctypes.c_void_p),
            ctypes.POINTER(ctypes.c_int32),
        )

        def on_try_get_font_table(
            _this: int,
            _tag: int,
            pp_data: Any,
            p_size: Any,
            pp_ctx: Any,
            p_exists: Any,
        ) -> int:
            ff_calls[0] += 1
            pp_data[0] = ctypes.addressof(table_bytes)
            p_size[0] = 16
            p_exists[0] = 1
            if null_second[0]:
                pp_ctx[0] = 0
            else:
                ctx_mem = ole32.CoTaskMemAlloc(8)
                assert ctx_mem
                pp_ctx[0] = ctx_mem
            return S_OK

        slot = next(
            m["absoluteSlot"]
            for m in IDWriteFontFaceUnsafe.support["methods"]
            if m["name"] == "TryGetFontTable"
        )
        ff_fixture = _FullVtableComObject(
            str(IDWriteFontFaceUnsafe.IID),
            18,
            {slot: TRY_GET_FONT_TABLE_FN(on_try_get_font_table)},
        )
        ff_raw = ff_fixture.adopt_as_com_value()
        try:
            with (
                IDWriteFontFaceUnsafe.from_value(ff_raw) as ff,
                DynComRawMemory.allocate(16, 4) as shared_buf,
            ):
                size_mem = shared_buf.slice(0, 4, 4)
                exists_mem = shared_buf.slice(4, 4, 4)

                # Overlapping writable spans rejected BEFORE dispatch!
                with pytest.raises(ValueError, match="overlap"):
                    ff.try_get_font_table(
                        0x68656164,
                        size_mem,
                        size_mem,
                        table_data=PointerOutput.borrowed(),
                        table_context=PointerOutput.co_task_mem(),
                    )
                assert ff_calls[0] == 0

                # Happy path: NamedTuple supports both attribute access & unpacking!
                res = ff.try_get_font_table(
                    0x68656164,
                    size_mem,
                    exists_mem,
                    table_data=PointerOutput.borrowed(),
                    table_context=PointerOutput.co_task_mem(),
                )
                assert res.table_data.address == ctypes.addressof(table_bytes)
                assert isinstance(res.table_context, UnsafeOwnedPointer)
                td, tc = res
                assert td.address == ctypes.addressof(table_bytes)
                assert size_mem.read_u32(0) == 16
                assert exists_mem.read_i32(0) == 1
                tc.release()

                # Sibling extraction failure: table_data ("raw") already extracted when
                # table_context (nullable=False) is null -> attached to DynComUnsafeError!
                null_second[0] = True
                with pytest.raises(DynComUnsafeError) as exc_info:
                    ff.try_get_font_table(
                        0x68656164,
                        size_mem,
                        exists_mem,
                        table_data=PointerOutput.raw(),
                        table_context=PointerOutput.co_task_mem(nullable=False),
                    )
                assert len(exc_info.value.unsafe_outputs) == 1
                assert exc_info.value.unsafe_outputs[0].parameter == "tableData"
                assert (
                    exc_info.value.unsafe_outputs[0].take().address
                    == ctypes.addressof(table_bytes)
                )
        finally:
            ff_raw.release()

    _run_in_sta(worker)


# ======================================================================
# 6. DirectReturn pointer & handle (`ID3DBlobUnsafe`, `ID2D1HwndRenderTargetUnsafe`)
# ======================================================================


def test_direct_return_pointer_and_handle(generated_unsafe_pkg: Path) -> None:
    from com.unsafe import ID2D1HwndRenderTargetUnsafe, ID3DBlobUnsafe

    def worker() -> None:
        # (a) ID3DBlob: GetBufferPointer (slot 3) -> void*, GetBufferSize (slot 4) -> usize
        payload = (ctypes.c_ubyte * 12)(*b"HELLO_D3DBLB")
        blob_calls = [0]
        GET_PTR_FN = ctypes.WINFUNCTYPE(ctypes.c_void_p, ctypes.c_void_p)
        GET_SZ_FN = ctypes.WINFUNCTYPE(ctypes.c_size_t, ctypes.c_void_p)

        def on_get_ptr(_this: int) -> int:
            blob_calls[0] += 1
            return ctypes.addressof(payload)

        def on_get_size(_this: int) -> int:
            return 12

        blob_fixture = _FullVtableComObject(
            str(ID3DBlobUnsafe.IID),
            5,
            {3: GET_PTR_FN(on_get_ptr), 4: GET_SZ_FN(on_get_size)},
        )
        blob_raw = blob_fixture.adopt_as_com_value()
        try:
            with ID3DBlobUnsafe.from_value(blob_raw) as blob:
                with pytest.raises(TypeError, match="does not allow ownership"):
                    blob.get_buffer_pointer(ownership="co_task_mem")  # type: ignore[call-overload]
                with pytest.raises(TypeError):
                    blob.get_buffer_pointer(ownership="borrowed", slot=None)  # type: ignore[call-overload]
                assert blob_calls[0] == 0

                ptr = blob.get_buffer_pointer(ownership="borrowed")
                assert ptr.address == ctypes.addressof(payload)
                assert blob.get_buffer_size() == 12
                with DynComRawMemory.from_unsafe_pointer(ptr, 12, 1) as view:
                    assert view.read_bytes(0, 12) == b"HELLO_D3DBLB"
        finally:
            blob_raw.release()

        # (b) ID2D1HwndRenderTarget: GetHwnd -> HWND
        hwnd_calls = [0]
        GET_HWND_FN = ctypes.WINFUNCTYPE(ctypes.c_void_p, ctypes.c_void_p)

        def on_get_hwnd(_this: int) -> int:
            hwnd_calls[0] += 1
            return 0x000A0B0C

        hwnd_slot = next(
            m["absoluteSlot"]
            for m in ID2D1HwndRenderTargetUnsafe.support["methods"]
            if m["name"] == "GetHwnd"
        )
        hwnd_fixture = _FullVtableComObject(
            str(ID2D1HwndRenderTargetUnsafe.IID),
            hwnd_slot + 2,
            {hwnd_slot: GET_HWND_FN(on_get_hwnd)},
        )
        hwnd_raw = hwnd_fixture.adopt_as_com_value()
        try:
            with ID2D1HwndRenderTargetUnsafe.from_value(hwnd_raw) as rt:
                with pytest.raises(TypeError, match="does not allow cleanup"):
                    rt.get_hwnd(cleanup="CloseHandle")  # type: ignore[call-overload]
                assert hwnd_calls[0] == 0

                h = rt.get_hwnd(cleanup="borrowed")
                assert h.address == 0x000A0B0C
                assert hwnd_calls[0] == 1
        finally:
            hwnd_raw.release()

    _run_in_sta(worker)


# ======================================================================
# 7. InterfaceReplacement: pre-dispatch in-place rollback (`_rollback_transfer`),
#    post-entry replacement, unchanged violation, & owner non-aliasing
# ======================================================================


def test_interface_replacement_rollback_and_post_entry(
    generated_unsafe_pkg: Path,
) -> None:
    from com.unsafe import (
        ISdoMachine2Unsafe,
        IWICBitmapEncoderUnsafe,
        InterfaceReplacement,
    )

    def worker() -> None:
        # IWICBitmapEncoder::CreateNewFrame(ppIFrameEncode, ppIEncoderOptions) at slot 10
        # Default metadata IID for ppIEncoderOptions is IPropertyBag2:
        # 22F55882-280B-11D0-A8A9-00A0C90C2004
        IID_IPROPERTY_BAG2 = "22F55882-280B-11D0-A8A9-00A0C90C2004"

        prop_old = _FullVtableComObject(IID_IPROPERTY_BAG2, 8, {})
        prop_new = _FullVtableComObject(IID_IPROPERTY_BAG2, 8, {})

        enc_calls = [0]
        enc_behavior = ["replace_consumes"]
        CREATE_FRAME_FN = ctypes.WINFUNCTYPE(
            ctypes.c_int32,
            ctypes.c_void_p,
            ctypes.POINTER(ctypes.c_void_p),
            ctypes.POINTER(ctypes.c_void_p),
        )

        def on_create_new_frame(
            _this: int,
            _pp_frame: Any,
            pp_opts: Any,
        ) -> int:
            enc_calls[0] += 1
            old_addr = pp_opts[0]
            if enc_behavior[0] == "replace_consumes":
                # Callee consumes old +1 (Release) and writes new +1 (AddRef)
                assert old_addr == prop_old.address
                prop_old.refcount -= 1
                prop_new.refcount += 1
                pp_opts[0] = prop_new.address
                return S_OK
            if enc_behavior[0] == "replace_preserves":
                # Callee does NOT release old; writes new +1
                assert old_addr == prop_old.address
                prop_new.refcount += 1
                pp_opts[0] = prop_new.address
                return S_OK
            if enc_behavior[0] == "keep_unchanged":
                return S_OK
            if enc_behavior[0] == "violate_unchanged":
                prop_new.refcount += 1
                pp_opts[0] = prop_new.address
                return S_OK
            return E_FAIL

        create_slot = next(
            m["absoluteSlot"]
            for m in IWICBitmapEncoderUnsafe.support["methods"]
            if m["name"] == "CreateNewFrame"
        )
        enc_fixture = _FullVtableComObject(
            str(IWICBitmapEncoderUnsafe.IID),
            create_slot + 3,
            {create_slot: CREATE_FRAME_FN(on_create_new_frame)},
        )
        enc_raw = enc_fixture.adopt_as_com_value()
        try:
            with (
                IWICBitmapEncoderUnsafe.from_value(enc_raw) as enc,
                DynComRawMemory.allocate(PTR_SIZE, PTR_SIZE) as frame_slot,
            ):
                # (a) Pre-dispatch in-place rollback of `consumes_old`!
                # Release `enc` BEFORE calling so `activate_records` performs Phase 2
                # `_transfer_for_dispatch` and then `_invoke_all_tracked` fails pre-dispatch
                # (`not _dispatch_entered`), rolling back `owner` IN PLACE!
                enc_temp = IWICBitmapEncoderUnsafe.from_value(enc_raw)
                enc_temp.release()
                owner_rollback = prop_old.adopt_as_owned_pointer()
                rc_before = prop_old.refcount
                with pytest.raises(RuntimeError):
                    enc_temp.create_new_frame(
                        frame_slot,
                        InterfaceReplacement(owner_rollback, mode="consumes_old"),
                    )
                assert enc_calls[0] == 0
                assert not owner_rollback.is_released, "consumes_old owner must be restored in-place!"
                assert owner_rollback.address == prop_old.address
                assert prop_old.refcount == rc_before

                # (b) Post-entry `consumes_old` replacement (using the restored owner!)
                enc_behavior[0] = "replace_consumes"
                with enc.create_new_frame(
                    frame_slot,
                    InterfaceReplacement(owner_rollback, mode="consumes_old"),
                ) as rep:
                    assert owner_rollback.is_released
                    assert rep.previous is None
                    assert rep.current is not None
                    assert rep.current.address == prop_new.address
                assert prop_old.refcount == 1
                assert prop_new.refcount == 1

                # (c) Post-entry `preserves_old` replacement
                enc_behavior[0] = "replace_preserves"
                owner_pres = prop_old.adopt_as_owned_pointer()
                with enc.create_new_frame(
                    frame_slot,
                    InterfaceReplacement(owner_pres, mode="preserves_old"),
                ) as rep2:
                    assert rep2.previous is owner_pres
                    assert rep2.current is not None
                    assert rep2.current.address == prop_new.address
                assert prop_old.refcount == 1
                assert prop_new.refcount == 1

                # (d) `unchanged` contract: succeeds when unchanged, cleans up on violation!
                owner_unch = prop_old.adopt_as_owned_pointer()
                enc_behavior[0] = "keep_unchanged"
                rep3 = enc.create_new_frame(
                    frame_slot,
                    InterfaceReplacement(owner_unch, mode="unchanged"),
                )
                assert rep3.previous is owner_unch
                assert rep3.current is owner_unch

                enc_behavior[0] = "violate_unchanged"
                with pytest.raises(RuntimeError, match="unchanged"):
                    enc.create_new_frame(
                        frame_slot,
                        InterfaceReplacement(owner_unch, mode="unchanged"),
                    )
                # Dirty replacement pointer was automatically released; original owner still live!
                assert prop_new.refcount == 1
                assert not owner_unch.is_released
                owner_unch.release()
                assert prop_old.refcount == 1
        finally:
            enc_raw.release()

        # (e) Owner non-aliasing across dual replacement (ISdoMachine2::SyncConfigAgainstTemplates)
        sdo_calls = [0]
        sync_slot = next(
            m["absoluteSlot"]
            for m in ISdoMachine2Unsafe.support["methods"]
            if m["name"] == "SyncConfigAgainstTemplates"
        )
        SYNC_FN = ctypes.WINFUNCTYPE(
            ctypes.c_int32,
            ctypes.c_void_p,
            ctypes.c_void_p,
            ctypes.POINTER(ctypes.c_void_p),
            ctypes.POINTER(ctypes.c_void_p),
            ctypes.c_int16,
        )

        def on_sync(
            _this: int,
            _bstr: int,
            _pp_cfg: Any,
            _pp_tpl: Any,
            _forced: int,
        ) -> int:
            sdo_calls[0] += 1
            return S_OK

        sdo_fixture = _FullVtableComObject(
            str(ISdoMachine2Unsafe.IID),
            sync_slot + 4,
            {sync_slot: SYNC_FN(on_sync)},
        )
        sdo_raw = sdo_fixture.adopt_as_com_value()
        try:
            with (
                ISdoMachine2Unsafe.from_value(sdo_raw) as sdo,
                prop_old.adopt_as_owned_pointer() as shared_owner,
                prop_new.adopt_as_owned_pointer() as second_owner,
            ):
                # Passing the SAME owner to both replacement slots fails closed BEFORE dispatch!
                with pytest.raises(ValueError, match="multiple InterfaceReplacement"):
                    sdo.sync_config_against_templates(
                        "svc",
                        InterfaceReplacement(shared_owner, mode="unchanged"),
                        InterfaceReplacement(shared_owner, mode="unchanged"),
                        0,
                    )
                assert sdo_calls[0] == 0

                # Distinct owners succeed and return a NamedTuple!
                sdo_res = sdo.sync_config_against_templates(
                    "svc",
                    InterfaceReplacement(shared_owner, mode="unchanged"),
                    InterfaceReplacement(second_owner, mode="unchanged"),
                    0,
                )
                assert sdo_calls[0] == 1
                assert sdo_res.config_root.current is shared_owner
                assert sdo_res.templates_root.current is second_owner
        finally:
            sdo_raw.release()

    _run_in_sta(worker)


# ======================================================================
# 8. CountedBuffer fixed-length (CountConst = 128) & bounded memory checks
# ======================================================================


def test_still_image_counted_buffer_fixed_length_and_bounded_memory(
    generated_unsafe_pkg: Path,
) -> None:
    from com.unsafe import IStillImageWUnsafe

    def worker() -> None:
        sti_calls = [0]
        LAUNCH_FN = ctypes.WINFUNCTYPE(
            ctypes.c_int32,
            ctypes.c_void_p,
            ctypes.c_void_p,
            ctypes.POINTER(ctypes.c_uint32),
            ctypes.c_void_p,
        )

        def on_launch(
            _this: int,
            p_dev: int,
            p_evt_code: Any,
            p_evt_name: int,
        ) -> int:
            sti_calls[0] += 1
            dev_utf16 = "Scanner0\0".encode("utf-16-le")
            evt_utf16 = "ScanBtn\0".encode("utf-16-le")
            ctypes.memmove(p_dev, dev_utf16, len(dev_utf16))
            ctypes.memmove(p_evt_name, evt_utf16, len(evt_utf16))
            if p_evt_code:
                p_evt_code[0] = 42
            return S_OK

        launch_slot = next(
            m["absoluteSlot"]
            for m in IStillImageWUnsafe.support["methods"]
            if m["name"] == "GetSTILaunchInformation"
        )
        sti_fixture = _FullVtableComObject(
            str(IStillImageWUnsafe.IID),
            16,
            {launch_slot: LAUNCH_FN(on_launch)},
        )
        sti_raw = sti_fixture.adopt_as_com_value()
        try:
            with (
                IStillImageWUnsafe.from_value(sti_raw) as sti,
                DynComRawMemory.allocate(256, 2) as dev_ok,
                DynComRawMemory.allocate(256, 2) as evt_ok,
                DynComRawMemory.allocate(254, 2) as too_small,
                DynComRawMemory.allocate(256, 1) as misaligned,
                DynComRawMemory.allocate(4, 4) as code_mem,
            ):
                # 1. Raw DynComRawPointer rejected BEFORE dispatch!
                with pytest.raises(TypeError, match="DynComRawMemory"):
                    sti.get_sti_launch_information(dev_ok.pointer(), code_mem, evt_ok)  # type: ignore[arg-type]
                # 2. Undersized buffer (< 128 * 2 = 256 bytes) rejected BEFORE dispatch!
                with pytest.raises(ValueError, match="256 bytes"):
                    sti.get_sti_launch_information(too_small, code_mem, evt_ok)
                # 3. Misaligned buffer (alignment 1 < 2) rejected BEFORE dispatch!
                with pytest.raises(ValueError, match="alignment"):
                    sti.get_sti_launch_information(misaligned, code_mem, evt_ok)
                # 4. Overlapping writable buffers rejected BEFORE dispatch!
                with pytest.raises(ValueError, match="overlap"):
                    sti.get_sti_launch_information(dev_ok, code_mem, dev_ok)
                assert sti_calls[0] == 0

                # 5. Valid 256-byte align-2 buffers + optional pdwEventCode succeed!
                sti.get_sti_launch_information(dev_ok, code_mem, evt_ok)
                assert sti_calls[0] == 1
                assert code_mem.read_u32(0) == 42
                assert dev_ok.read_bytes(0, 18).decode("utf-16-le") == "Scanner0\0"
                assert evt_ok.read_bytes(0, 16).decode("utf-16-le") == "ScanBtn\0"

                # Optional pdwEventCode=None passes native NULL!
                sti.get_sti_launch_information(dev_ok, None, evt_ok)
                assert sti_calls[0] == 2
        finally:
            sti_raw.release()

    _run_in_sta(worker)


# ======================================================================
# 9. PEP 517 `--emit-wheel` install, import, and importlib.resources
# ======================================================================


def test_emitted_wheel_installs_imports_and_exposes_support_json(
    generated_unsafe_pkg: Path,
    tmp_path: Path,
) -> None:
    wheels = list((generated_unsafe_pkg / "dist").glob("*.whl"))
    assert len(wheels) == 1, wheels
    wheel_path = wheels[0]

    # Verify wheel RECORD contains support.json and unsafe modules.
    with zipfile.ZipFile(wheel_path) as zf:
        names = set(zf.namelist())
        pkg_name = generated_unsafe_pkg.name.replace("-", "_")
        assert f"{pkg_name}/com/unsafe/support.json" in names
        assert f"{pkg_name}/com/unsafe/_runtime.py" in names
        assert f"{pkg_name}/com/unsafe/__init__.py" in names
        rec_name = next(n for n in names if n.endswith(".dist-info/RECORD"))
        record_text = zf.read(rec_name).decode("utf-8")
        assert f"{pkg_name}/com/unsafe/support.json" in record_text

    # Unpack wheel into an isolated site directory (simulating `pip install`) and
    # verify live import + importlib.resources.files(...) in a clean subprocess!
    site_dir = tmp_path / "site"
    with zipfile.ZipFile(wheel_path) as zf:
        zf.extractall(site_dir)

    probe = f"""
import importlib.resources
import json
import sys

sys.path.insert(0, {str(site_dir)!r})
import {pkg_name}
import {pkg_name}.com as safe_com
import {pkg_name}.com.unsafe as unsafe_com

assert "IMalloc" in safe_com.__all__
assert "unsafe" not in safe_com.__all__
assert not any("Unsafe" in n for n in safe_com.__all__)

assert unsafe_com.ID3DBlobUnsafe.support["schemaVersion"] == 13
res_text = (
    importlib.resources.files("{pkg_name}.com.unsafe")
    .joinpath("support.json")
    .read_text(encoding="utf-8")
)
doc = json.loads(res_text)
assert doc["schemaVersion"] == 13
assert any(
    i["interfaceName"] == "Windows.Win32.Graphics.Direct3D.ID3DBlob"
    for i in doc["interfaces"]
)
print("wheel-import-ok")
"""
    res = subprocess.run(
        [sys.executable, "-c", probe],
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode == 0, f"wheel probe failed:\n{res.stdout}\n{res.stderr}"
    assert "wheel-import-ok" in res.stdout


# ======================================================================
# 10. Optional strict mypy / pyright check (honors DYNWINRT_REQUIRE_PYRIGHT)
# ======================================================================


def test_generated_unsafe_optional_typecheck(
    generated_unsafe_pkg: Path,
    tmp_path: Path,
) -> None:
    require_pyright = os.environ.get("DYNWINRT_REQUIRE_PYRIGHT") == "1"
    pyright = os.environ.get("DYNWINRT_PYRIGHT") or shutil.which("pyright")
    if pyright is None:
        if require_pyright:
            pytest.fail("DYNWINRT_REQUIRE_PYRIGHT=1 but pyright was not found")
        pytest.skip("pyright not available in this environment")

    stubs_dir = tmp_path / "stubs"
    shutil.copytree(REPO_ROOT / "bindings" / "py" / "python" / "dynwinrt", stubs_dir / "dynwinrt")
    shutil.copy(REPO_ROOT / "bindings" / "py" / "dynwinrt.pyi", stubs_dir / "dynwinrt" / "__init__.pyi")
    cfg = tmp_path / "pyrightconfig.json"
    cfg.write_text(
        json.dumps(
            {
                "extraPaths": [str(generated_unsafe_pkg), str(stubs_dir)],
                "typeCheckingMode": "strict",
            }
        ),
        encoding="utf-8",
    )
    res = subprocess.run(
        [pyright, "-p", str(cfg), str(generated_unsafe_pkg / "com")],
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode == 0, f"pyright strict failed:\n{res.stdout}\n{res.stderr}"
