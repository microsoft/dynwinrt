# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Comprehensive tests for W7-7 Python Classic COM borrowed-copy transactions
(`DynComBorrowedCopyPlan`, `DynComCapturePacketCopy`, `DynComBitmapCopy`,
`DynComMethodSig.with_context_effect`) and bounded native one-shot completion
(`activate_audio_interface_async`, `DynComAsync.activate_audio_interface`)."""

from __future__ import annotations

from collections.abc import Callable
import asyncio
import contextvars
import copy
import ctypes
from importlib import import_module
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import threading
import time
import uuid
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
    DynComAudioFormat,
    DynComBitmapCopy,
    DynComCapturePacketCopy,
    DynComDispatchParams,
    DynComSafeArray,
    DynComVariant,
    activate_audio_interface_async,
    from_capsule,
    from_winrt,
    to_capsule,
    to_winrt,
)
from dynwinrt.com.abi import (
    DynComAsync,
    DynComBorrowedCopyPlan,
    DynComInterface,
    DynComMethodSig,
    DynComType,
    DynComValue,
    co_create_instance,
    malloc_alloc,
    set_error_info,
)

# Stock-Windows CLSIDs / IIDs / pixel formats
IID_IUNKNOWN = "00000000-0000-0000-C000-000000000046"
CLSID_WIC_IMAGING_FACTORY = "CACAF262-9370-4615-A13B-9F5539DA4C0A"
IID_IWIC_IMAGING_FACTORY = "EC5EC8A9-C395-4314-9C77-54D7A935FF70"
GUID_WIC_PIXEL_FORMAT_32BPP_BGRA = "6FDDC324-4E03-4BFE-B185-3D77768DC90F"
GUID_WIC_PIXEL_FORMAT_24BPP_BGR = "6FDDC324-4E03-4BFE-B185-3D77768DC90C"

IID_IAUDIO_CLIENT = "1CB9AD4C-DBFA-4C32-B178-C2F568A703B2"
IID_IAUDIO_CLIENT3 = "7ED4EE07-8E67-4CD4-8C1A-2B7A5987AD42"
IID_IAUDIO_RENDER_CLIENT = "F294ACFC-3146-4483-A7BF-ADDCA7C260E2"
IID_IAUDIO_CAPTURE_CLIENT = "C8ADBD64-E71E-48A0-A4DE-185C395CD317"
IID_IAUDIO_ENDPOINT_VOLUME = "5CDF2C82-841E-4546-9722-0CF74078229A"
IID_IMF_MEDIA_BUFFER = "045FA593-8799-42B8-BC8D-8968C6453507"

CO_E_NOTINITIALIZED = -2147221008  # 0x800401F0
E_ACCESSDENIED = -2147024891  # 0x80070005
E_FAIL = -2147467259  # 0x80004005
E_NOINTERFACE = -2147467262  # 0x80004002

_REPO_ROOT = Path(__file__).resolve().parents[3]
_REGISTRY_PATH = _REPO_ROOT / "crates" / "dynwinrt-com-contracts" / "src" / "registry.json"
_REGISTRY: dict[str, Any] = json.loads(_REGISTRY_PATH.read_text(encoding="utf-8"))

_NATIVE_MOD: Any = import_module("dynwinrt.dynwinrt")
_NATIVE_COM: Any = getattr(_NATIVE_MOD, "_com")
_HAS_TEST_HOOKS: bool = hasattr(_NATIVE_COM, "DynComBorrowedCopyTestFixture")


def _copy_descriptor(copy_id: str) -> dict[str, Any]:
    for entry in _REGISTRY["copies"]:
        if entry["id"] == copy_id:
            return copy.deepcopy(entry)
    raise AssertionError(f"Unknown copy descriptor id: {copy_id}")


def _effect_descriptor(effect: str) -> dict[str, Any]:
    for entry in _REGISTRY["evidence"]:
        if entry.get("effect") == effect:
            return {
                "version": 1,
                "effect": effect,
                "metadata_sha256": _REGISTRY["copies"][0]["metadata_sha256"],
                "fingerprint": entry["fingerprint"],
            }
    raise AssertionError(f"Unknown context effect: {effect}")


def _completion_descriptor() -> dict[str, Any]:
    return {
        "version": 1,
        "kind": "audio-activation",
        "library": "MMDevAPI.dll",
        "export": "ActivateAudioInterfaceAsync",
        "calling_convention": "system",
        "has_this": False,
        "start_parameters": [
            "utf16-path",
            "ref-iid",
            "null-prop-variant",
            "native-signal",
            "owned-operation",
        ],
        "handler": {
            "iid": "41d949ab-9862-444a-80f6-c261334da5eb",
            "root": "IUnknown",
            "slot": 3,
            "input": "borrowed-operation",
            "return_type": "hresult",
        },
        "result": {
            "iid": "72a22d78-cde4-431d-b8cc-843a71199b6d",
            "root": "IUnknown",
            "slot": 3,
            "outputs": [
                "hresult",
                "nullable-owned-interface",
            ],
            "return_type": "hresult",
        },
        "allowed_targets": [
            "1cb9ad4c-dbfa-4c32-b178-c2f568a703b2",
            "5cdf2c82-841e-4546-9722-0cf74078229a",
        ],
    }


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


def _create_live_wic_bitmap(
    width: int,
    height: int,
    pixel_format: str,
    stride: int,
    pixels: bytes,
) -> DynComValue:
    factory_iface = DynComInterface.register_iunknown(
        "IWICImagingFactory", IID_IWIC_IMAGING_FACTORY
    ).add_method_at(
        20,
        "CreateBitmapFromMemory",
        DynComMethodSig()
        .add_in(DynComType.u32())
        .add_in(DynComType.u32())
        .add_in(DynComType.refguid())
        .add_in(DynComType.u32())
        .add_in(DynComType.u32())
        .add_input_buffer(DynComType.u8(), 4, count_in_bytes=True)
        .add_out(DynComType.owned_com_pointer()),
    )
    create_from_mem = factory_iface.method(20)
    with co_create_instance(CLSID_WIC_IMAGING_FACTORY, IID_IWIC_IMAGING_FACTORY) as factory:
        bitmap = create_from_mem.invoke(
            factory,
            [
                DynComValue.from_u32(width),
                DynComValue.from_u32(height),
                DynComValue.from_refguid(pixel_format),
                DynComValue.from_u32(stride),
                DynComValue.from_input_buffer(pixels),
            ],
        )
        assert bitmap is not None
        return bitmap


def _create_live_mf_memory_buffer(max_length: int) -> DynComValue:
    mfplat = ctypes.WinDLL("Mfplat.dll")
    mf_create = mfplat.MFCreateMemoryBuffer
    mf_create.argtypes = [ctypes.c_uint32, ctypes.POINTER(ctypes.c_void_p)]
    mf_create.restype = ctypes.c_int32
    raw_ptr = ctypes.c_void_p()
    hr = mf_create(max_length, ctypes.byref(raw_ptr))
    assert hr == 0, f"MFCreateMemoryBuffer failed: {hr:#x}"
    assert raw_ptr.value

    new_cap = ctypes.pythonapi.PyCapsule_New
    new_cap.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_void_p]
    new_cap.restype = ctypes.py_object
    capsule = new_cap(raw_ptr.value, b"dynwinrt.com.IUnknown", None)
    return from_capsule(capsule, adopt=True)


# ======================================================================
# 1. Strict WinRT root isolation, export partitioning & test-hooks gate
# ======================================================================


def test_winrt_root_isolation_and_export_partitioning() -> None:
    root_all = set(dynwinrt.__all__)
    native_all = set(_NATIVE_MOD.__all__)
    com_all = set(com.__all__)
    abi_all = set(com_abi.__all__)
    unsafe_all = set(com_unsafe.__all__)

    new_symbols = {
        "DynComBorrowedCopyPlan",
        "DynComCapturePacketCopy",
        "DynComBitmapCopy",
        "DynComAsync",
        "activate_audio_interface_async",
        "DynComBorrowedCopyTestFixture",
        "_test_com_completion_configure",
        "_test_com_completion_stats",
    }
    assert root_all.isdisjoint(new_symbols)
    assert native_all.isdisjoint(new_symbols)
    for name in new_symbols:
        assert not hasattr(dynwinrt, name)

    # Safe Tier 1 exports value types + activate_audio_interface_async, never low-level plans.
    assert {
        "DynComCapturePacketCopy",
        "DynComBitmapCopy",
        "activate_audio_interface_async",
    }.issubset(com_all)
    assert "DynComBorrowedCopyPlan" not in com_all
    assert "DynComAsync" not in com_all
    assert not hasattr(com, "DynComBorrowedCopyPlan")
    assert not hasattr(com, "DynComAsync")

    # `dynwinrt.com.abi` exports low-level plan/async facades without re-exporting safe value types.
    assert {"DynComBorrowedCopyPlan", "DynComAsync"}.issubset(abi_all)
    assert {
        "DynComCapturePacketCopy",
        "DynComBitmapCopy",
        "activate_audio_interface_async",
    }.isdisjoint(abi_all)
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

    # Never expose test-hooks fixtures on public Python modules.
    for mod in (com, com_abi, com_unsafe):
        assert not hasattr(mod, "DynComBorrowedCopyTestFixture")
        assert not hasattr(mod, "_test_com_completion_configure")

    if os.environ.get("DYNWINRT_EXPECT_NO_TEST_HOOKS") == "1":
        assert not _HAS_TEST_HOOKS, "production .pyd must not ship test-hooks fixtures"
        assert not hasattr(_NATIVE_COM, "_test_com_completion_configure")
        assert not hasattr(_NATIVE_COM, "_test_com_borrowed_descriptor")


# ======================================================================
# 2. Borrowed-copy & ContextEffect descriptor admission / fail-closed
# ======================================================================


def test_borrowed_copy_plan_admits_all_four_contracts_and_rejects_drift() -> None:
    for copy_id in ("audio-render", "audio-capture", "bitmap-bgra8", "media-buffer"):
        plan = DynComBorrowedCopyPlan.prepare(json.dumps(_copy_descriptor(copy_id)))
        assert "DynComBorrowedCopyPlan" in repr(plan)

    edits: list[Any] = [
        lambda d: d.__setitem__("version", 1),
        lambda d: d.__setitem__("id", "unreviewed"),
        lambda d: d["calls"][0].__setitem__("evidence", "unknown.Lock"),
        lambda d: d["calls"][0]["bindings"][1].__setitem__("unit", "frames"),
        lambda d: d["calls"][0]["bindings"][1].__setitem__("name", "current"),
        lambda d: d["operations"][0]["after"][0].__setitem__("length", "forward-output"),
        lambda d: d["operations"][1].__setitem__("commit", []),
        lambda d: d["operations"][0].__setitem__("cleanup", None),
        lambda d: d.__setitem__("extra", True),
    ]
    for edit in edits:
        changed = _copy_descriptor("media-buffer")
        edit(changed)
        with pytest.raises(ValueError, match="regenerate"):
            DynComBorrowedCopyPlan.prepare(json.dumps(changed))

    with pytest.raises(TypeError):
        DynComBorrowedCopyPlan.prepare(123)  # type: ignore[arg-type]


def test_context_effect_descriptor_validation_and_abi_checks() -> None:
    for effect in ("audio-initialize", "audio-initialize-shared", "audio-get-service"):
        sig = DynComMethodSig().with_context_effect(json.dumps(_effect_descriptor(effect)))
        assert isinstance(sig, DynComMethodSig)

    mutators: tuple[Callable[[dict[str, Any]], None], ...] = (
        lambda d: d.__setitem__("version", 2),
        lambda d: d.__setitem__("effect", "unknown-effect"),
        lambda d: d.__setitem__("metadata_sha256", "0" * 64),
        lambda d: d.__setitem__("fingerprint", "bad"),
        lambda d: d.__setitem__("extra", 1),
    )
    for mutate in mutators:
        changed = _effect_descriptor("audio-initialize")
        mutate(changed)
        with pytest.raises(ValueError):
            DynComMethodSig().with_context_effect(json.dumps(changed))

    # Wrong IID / slot / ABI fails closed at interface registration.
    wrong_iface = DynComInterface.register_iunknown(
        "FakeAudioClient", "109302CE-8B8E-4E90-AD9C-5B988ABC94B1"
    )
    bad_sig = (
        DynComMethodSig()
        .add_in(DynComType.refiid())
        .add_out(DynComType.owned_com_pointer())
        .with_context_effect(json.dumps(_effect_descriptor("audio-get-service")))
    )
    with pytest.raises(OSError):
        wrong_iface.add_method_at(14, "GetService", bad_sig)


# ======================================================================
# 3. Live stock-Windows IWICBitmap borrowed-copy tests (STA + MTA)
# ======================================================================


def test_live_wic_bitmap_read_locked_bgra8_copy_sta_and_mta() -> None:
    plan = DynComBorrowedCopyPlan.prepare(json.dumps(_copy_descriptor("bitmap-bgra8")))

    def sta_work() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            # 3x2 32bpp BGRA bitmap: row 0 = [0..11], row 1 = [12..23]
            pixels = bytes(range(24))
            with _create_live_wic_bitmap(
                3, 2, GUID_WIC_PIXEL_FORMAT_32BPP_BGRA, 12, pixels
            ) as bmp:
                full = plan.read_locked_bgra8_copy(bmp, 0, 0, 3, 2)
                assert isinstance(full, DynComBitmapCopy)
                assert full.width == 3
                assert full.height == 2
                assert full.stride == 12
                assert full.data == pixels
                assert "width=3" in repr(full)
                assert "stride=12" in repr(full)

                # Sub-rectangle x=1, y=0, width=2, height=2 -> tightly packed stride=8.
                cropped = plan.read_locked_bgra8_copy(bmp, 1, 0, 2, 2)
                assert cropped.width == 2
                assert cropped.height == 2
                assert cropped.stride == 8
                assert cropped.data == pixels[4:12] + pixels[16:24]

                # Bounds, negative/zero, and non-integer argument rejection.
                with pytest.raises(OSError, match="dimensions"):
                    plan.read_locked_bgra8_copy(bmp, 0, 0, 4, 2)
                with pytest.raises(OSError, match="nonnegative|positive"):
                    plan.read_locked_bgra8_copy(bmp, -1, 0, 2, 2)
                with pytest.raises(OSError, match="nonnegative|positive"):
                    plan.read_locked_bgra8_copy(bmp, 0, 0, 0, 2)
                with pytest.raises(TypeError):
                    plan.read_locked_bgra8_copy(bmp, 0, 0, 2.5, 2)  # type: ignore[arg-type]
                with pytest.raises(TypeError):
                    plan.read_locked_bgra8_copy(bmp, True, 0, 2, 2)

                # Wrong thread rejects before touching native COM.
                with pytest.raises(RuntimeError, match="owning COM apartment thread"):
                    _run_in_thread(lambda: plan.read_locked_bgra8_copy(bmp, 0, 0, 1, 1))

            # Released DynComValue rejects cleanly.
            with pytest.raises(RuntimeError, match="released"):
                plan.read_locked_bgra8_copy(bmp, 0, 0, 1, 1)

            # Non-BGRA8 bitmap (24bppBGR) fails closed.
            with _create_live_wic_bitmap(
                2, 2, GUID_WIC_PIXEL_FORMAT_24BPP_BGR, 8, bytes(16)
            ) as bgr24:
                with pytest.raises(OSError, match="32bpp BGRA"):
                    plan.read_locked_bgra8_copy(bgr24, 0, 0, 2, 2)

            # Foreign-thread drop of a DynComValue carrying an OwnedContextSlot
            # drains safely on the owning apartment thread at ComApartment exit.
            foreign_box: list[Any] = [
                _create_live_wic_bitmap(
                    2, 2, GUID_WIC_PIXEL_FORMAT_32BPP_BGRA, 8, bytes(16)
                )
            ]
            assert plan.read_locked_bgra8_copy(foreign_box[0], 0, 0, 2, 2).stride == 8

            def drop_foreign() -> None:
                foreign_box.clear()

            _run_in_thread(drop_foreign)

    def mta_work() -> None:
        with ComApartment(COINIT_MULTITHREADED):
            with _create_live_wic_bitmap(
                2, 2, GUID_WIC_PIXEL_FORMAT_32BPP_BGRA, 8, bytes(16)
            ) as bmp:
                with pytest.raises(OSError, match="STA apartment"):
                    plan.read_locked_bgra8_copy(bmp, 0, 0, 2, 2)

    _run_in_thread(sta_work)
    _run_in_thread(mta_work)


# ======================================================================
# 4. Live stock-Windows IMFMediaBuffer read_copy / replace_copy tests
# ======================================================================


def test_live_mf_media_buffer_read_copy_and_replace_copy() -> None:
    plan = DynComBorrowedCopyPlan.prepare(json.dumps(_copy_descriptor("media-buffer")))

    def work() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            with _create_live_mf_memory_buffer(16) as media:
                assert plan.read_copy(media) == b""

                # Mutable bytearray + memoryview slice are snapshotted pre-detach.
                mutable = bytearray(b"\x01\x02\x03\x04\x05\x06")
                plan.replace_copy(media, mutable)
                mutable[0] = 0xFF
                assert plan.read_copy(media) == b"\x01\x02\x03\x04\x05\x06"

                view = memoryview(bytearray(b"\xAA\xBB\xCC\xDD\xEE"))[1:4]
                plan.replace_copy(media, view)
                assert plan.read_copy(media) == b"\xBB\xCC\xDD"

                plan.replace_copy(media, b"")
                assert plan.read_copy(media) == b""

                # Over-capacity & invalid buffer type fail closed.
                with pytest.raises(OSError, match="capacity"):
                    plan.replace_copy(media, bytes(17))
                with pytest.raises(TypeError):
                    plan.replace_copy(media, "not-a-buffer")  # type: ignore[arg-type]

    _run_in_thread(work)


# ======================================================================
# 5. Live asyncio activate_audio_interface_async & DynComAsync tests
# ======================================================================


def test_activate_audio_interface_async_validation_and_live_mmdevapi() -> None:
    desc_json = json.dumps(_completion_descriptor())

    # Outside asyncio event loop -> RuntimeError.
    def no_loop_work() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            with pytest.raises(RuntimeError, match="no running event loop"):
                activate_audio_interface_async("dev", IID_IAUDIO_CLIENT)

    _run_in_thread(no_loop_work)

    # Inside asyncio in a truly uninitialized process (no process-wide implicit MTA)
    # -> OSError(CO_E_NOTINITIALIZED, stage="apartment").
    uninit_code = r"""
import asyncio
import dynwinrt
import dynwinrt.com as com

async def run():
    try:
        await com.activate_audio_interface_async(
            "dev", "1cb9ad4c-dbfa-4c32-b178-c2f568a703b2"
        )
    except OSError as exc:
        assert exc.winerror == -2147221008, exc.winerror
        info = dynwinrt.inspect_error(exc)
        assert (info.code, info.surface, info.stage) == ("ERR_COM_NOT_INITIALIZED", "com", "apartment")
        assert getattr(exc, "stage", None) == "apartment", getattr(exc, "stage", None)
        return
    raise AssertionError("expected OSError(CO_E_NOTINITIALIZED)")

asyncio.run(run())
"""
    proc = subprocess.run(
        [sys.executable, "-c", uninit_code],
        capture_output=True,
        text=True,
        timeout=30,
        check=False,
    )
    assert proc.returncode == 0, f"stdout={proc.stdout}\nstderr={proc.stderr}"

    # Descriptor drift, bad inputs, unsupported targets, and real MMDevAPI error handling.
    def sta_async_work() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            async def run() -> None:
                # Input validation
                with pytest.raises(TypeError):
                    await activate_audio_interface_async(123, IID_IAUDIO_CLIENT)  # type: ignore[arg-type]
                with pytest.raises(ValueError) as nul_err:
                    await activate_audio_interface_async("a\0b", IID_IAUDIO_CLIENT)
                assert getattr(nul_err.value, "stage", None) == "input"
                with pytest.raises(ValueError) as bad_target:
                    await activate_audio_interface_async("dev", IID_IUNKNOWN)
                assert getattr(bad_target.value, "stage", None) == "input"

                # Accepts WinGUID, uuid.UUID, and str IID forms (validated before native start).
                desc_edits: tuple[Callable[[dict[str, Any]], None], ...] = (
                    lambda d: d.__setitem__("version", 2),
                    lambda d: d.__setitem__("has_this", True),
                    lambda d: d.__setitem__("library", "C:\\untrusted\\MMDevAPI.dll"),
                    lambda d: d["handler"].__setitem__("slot", 4),
                    lambda d: d.__setitem__("extra", 1),
                )
                for bad_desc_edit in desc_edits:
                    tampered = _completion_descriptor()
                    bad_desc_edit(tampered)
                    with pytest.raises(ValueError) as desc_err:
                        await DynComAsync.activate_audio_interface(
                            json.dumps(tampered),
                            "dev",
                            uuid.UUID(IID_IAUDIO_CLIENT),
                        )
                    assert getattr(desc_err.value, "stage", None) == "descriptor"

                # Live MMDevAPI.dll call with a synthetic nonexistent device path fails
                # cleanly with a real Windows HRESULT (at start or activation stage).
                with pytest.raises(OSError) as live_err:
                    await DynComAsync.activate_audio_interface(
                        desc_json,
                        "\\\\?\\SWD#MMDEVAPI#{0.0.0.00000000}.{00000000-0000-0000-0000-000000000000}",
                        WinGUID.parse(IID_IAUDIO_CLIENT),
                    )
                assert live_err.value.winerror is not None
                assert live_err.value.winerror < 0
                assert getattr(live_err.value, "stage", None) in {
                    "start",
                    "activation",
                    "result",
                }

            asyncio.run(run())

    _run_in_thread(sta_async_work)


def test_live_default_audio_endpoint_activation_smoke() -> None:
    """Best-effort live smoke against the real Windows default render endpoint
    when an audio render device is present on the host."""

    def work() -> None:
        with dynwinrt.RoApartment(dynwinrt.RO_INIT_SINGLETHREADED):
            with ComApartment(COINIT_APARTMENTTHREADED):
                factory = dynwinrt.DynWinRTValue.activation_factory(
                    "Windows.Media.Devices.MediaDevice"
                )
                statics_iid = WinGUID.parse("aa2d9a40-909f-4bba-bf8b-0c0d296f14f0")
                statics = dynwinrt.DynWinRTType.register_interface(
                    "IMediaDeviceStatics",
                    statics_iid,
                )
                s0 = dynwinrt.DynWinRTMethodSig().add_out(dynwinrt.DynWinRTType.hstring())
                s1 = (
                    dynwinrt.DynWinRTMethodSig()
                    .add_in(dynwinrt.DynWinRTType.i32_type())
                    .add_out(dynwinrt.DynWinRTType.hstring())
                )
                (
                    statics.add_method("GetAudioCaptureSelector", s0)
                    .add_method("GetAudioRenderSelector", s0)
                    .add_method("GetDefaultAudioCaptureId", s1)
                    .add_method("GetDefaultAudioRenderId", s1)
                )
                statics_obj = factory.cast(statics_iid)
                try:
                    render_path = (
                        statics.method(9)
                        .invoke(statics_obj, [dynwinrt.DynWinRTValue.from_i32(0)])
                        .to_string()
                    )
                finally:
                    statics_obj.release()
                    factory.release()
                if not render_path:
                    pytest.skip("No default audio render endpoint present on this host")

                volume_iface = DynComInterface.register_iunknown(
                    "IAudioEndpointVolume", IID_IAUDIO_ENDPOINT_VOLUME
                ).add_method_at(
                    5,
                    "GetChannelCount",
                    DynComMethodSig().add_out(DynComType.u32()),
                )

                async def activate() -> int:
                    fut = activate_audio_interface_async(
                        render_path, uuid.UUID(IID_IAUDIO_ENDPOINT_VOLUME)
                    )
                    assert isinstance(fut, asyncio.Future)
                    vol = await fut
                    try:
                        ch_val = volume_iface.method(5).invoke(vol, [])
                        assert ch_val is not None
                        return ch_val.to_int()
                    finally:
                        vol.release()

                channels = asyncio.run(activate())
                assert channels > 0

    _run_in_thread(work)


# ======================================================================
# 6. Subprocess atexit shutdown safety (clean exit with pending completion)
# ======================================================================


def test_subprocess_atexit_and_apartment_close_clean_exit() -> None:
    code = r"""
import asyncio
import dynwinrt.com as com

with com.ComApartment(com.COINIT_APARTMENTTHREADED):
    async def main():
        # Start against invalid device path and cancel immediately before exit.
        try:
            fut = com.activate_audio_interface_async(
                "\\\\?\\SWD#MMDEVAPI#{0.0.0.00000000}.{00000000-0000-0000-0000-000000000000}",
                "1cb9ad4c-dbfa-4c32-b178-c2f568a703b2",
            )
            fut.cancel()
        except OSError:
            pass
    asyncio.run(main())
"""
    proc = subprocess.run(
        [sys.executable, "-c", code],
        capture_output=True,
        text=True,
        timeout=30,
        check=False,
    )
    assert proc.returncode == 0, f"stdout={proc.stdout}\nstderr={proc.stderr}"


# ======================================================================
# 7. Deterministic test-hooks fixture tests (run when test-hooks enabled)
# ======================================================================


@pytest.mark.skipif(not _HAS_TEST_HOOKS, reason="requires test-hooks build")
def test_fixture_audio_render_capture_provenance_and_poison() -> None:
    FixtureCls: Any = _NATIVE_COM.DynComBorrowedCopyTestFixture
    render_plan = DynComBorrowedCopyPlan.prepare(_NATIVE_COM._test_com_borrowed_descriptor("audio-render"))
    capture_plan = DynComBorrowedCopyPlan.prepare(_NATIVE_COM._test_com_borrowed_descriptor("audio-capture"))
    media_plan = DynComBorrowedCopyPlan.prepare(_NATIVE_COM._test_com_borrowed_descriptor("media-buffer"))

    init_desc = _NATIVE_COM._test_com_effect_descriptor("audio-initialize")
    init_shared_desc = _NATIVE_COM._test_com_effect_descriptor("audio-initialize-shared")
    get_service_desc = _NATIVE_COM._test_com_effect_descriptor("audio-get-service")

    audio_client_iface = (
        DynComInterface.register_iunknown("IAudioClient", IID_IAUDIO_CLIENT)
        .add_method_at(
            3,
            "Initialize",
            DynComMethodSig()
            .add_in(DynComType.i32())
            .add_in(DynComType.u32())
            .add_in(DynComType.i64())
            .add_in(DynComType.i64())
            .add_in(DynComType.audio_format())
            .add_nullable_in(DynComType.refguid())
            .with_context_effect(init_desc),
        )
        .add_method_at(
            14,
            "GetService",
            DynComMethodSig()
            .add_in(DynComType.refiid())
            .add_out(DynComType.owned_com_pointer())
            .with_context_effect(get_service_desc),
        )
    )
    audio_client3_iface = (
        DynComInterface.register_iunknown("IAudioClient3", IID_IAUDIO_CLIENT3)
        .add_method_at(
            20,
            "InitializeSharedAudioStream",
            DynComMethodSig()
            .add_in(DynComType.u32())
            .add_in(DynComType.u32())
            .add_in(DynComType.audio_format())
            .add_nullable_in(DynComType.refguid())
            .with_context_effect(init_shared_desc),
        )
        .add_method_at(
            14,
            "GetService",
            DynComMethodSig()
            .add_in(DynComType.refiid())
            .add_out(DynComType.owned_com_pointer())
            .with_context_effect(get_service_desc),
        )
    )

    def work() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            # Render + alias survival + exact frames + silence + poison
            f = FixtureCls()
            client = f.object("client")
            render_alias = f.object("render")
            fmt = DynComAudioFormat.pcm(2, 48000, 16)
            audio_client_iface.method(3).invoke(
                client,
                [
                    DynComValue.from_i32(0),
                    DynComValue.from_u32(0),
                    DynComValue.from_i64(10000),
                    DynComValue.from_i64(0),
                    DynComValue.from_audio_format(fmt),
                    DynComValue.from_refguid(None),
                ],
            )
            render = audio_client_iface.method(14).invoke(
                client, [DynComValue.from_refiid(IID_IAUDIO_RENDER_CLIENT)]
            )
            assert render is not None
            client.release()
            render.release()
            f.release_owners()
            assert "drop.client" not in f.events()

            payload = bytearray(b"\x01\x02\x03\x04\x05\x06\x07\x08")
            with pytest.raises(OSError, match="frame count"):
                render_plan.write_frames_copy(render_alias, payload, 1)
            render_plan.write_frames_copy(render_alias, payload, 2)
            assert f.bytes()[:8] == bytes(payload)
            render_plan.write_silence(render_alias, 2)
            assert "render.release.2.2" in f.events()
            render_alias.release()
            assert "drop.client" in f.events()

            # Capture: empty -> None, silent -> data=None, data -> owned bytes & timestamps
            fc = FixtureCls()
            c_client = fc.object("client")
            audio_client3_iface.method(20).invoke(
                c_client,
                [
                    DynComValue.from_u32(0),
                    DynComValue.from_u32(2),
                    DynComValue.from_audio_format(fmt),
                    DynComValue.from_refguid(None),
                ],
            )
            capture = audio_client3_iface.method(14).invoke(
                c_client, [DynComValue.from_refiid(IID_IAUDIO_CAPTURE_CLIENT)]
            )
            assert capture is not None
            fc.configure("captureHr", 0x08890001)
            assert capture_plan.read_packet_copy(capture) is None
            fc.configure("captureHr", 0)
            fc.configure("captureFlags", 6)
            fc.configure("captureNull", 1)
            silent = capture_plan.read_packet_copy(capture)
            assert isinstance(silent, DynComCapturePacketCopy)
            assert silent.kind == "silent"
            assert silent.data is None
            assert silent.timestamps_valid is False
            assert silent.device_position is None
            assert silent.qpc_position is None
            assert silent.frames == 2

            fc.configure("captureFlags", 1)
            fc.configure("captureNull", 0)
            pkt = capture_plan.read_packet_copy(capture)
            assert isinstance(pkt, DynComCapturePacketCopy)
            assert pkt.kind == "data"
            assert pkt.data == bytes(range(8))
            assert pkt.timestamps_valid is True
            assert pkt.device_position == 123
            assert pkt.qpc_position == 456
            capture.release()
            c_client.release()

            # Media buffer poison propagates to aliases, DynComVariant, interface_array,
            # AND Automation clones/extractions created BEFORE poisoning!
            fm = FixtureCls()
            fm_clean = FixtureCls()
            media = fm.object("media")
            alias = fm.object("mediaUnknown")
            clean_media = fm_clean.object("media")
            input_var = DynComVariant.from_unknown(alias)
            clean_var = DynComVariant.from_unknown(clean_media)
            input_arr = DynComValue.from_interface_array(IID_IMF_MEDIA_BUFFER, [alias])
            sa_of_unk = DynComSafeArray.from_unknown([alias])
            var_of_sa = DynComVariant.from_safe_array(sa_of_unk)
            sa_of_vars = DynComSafeArray.from_variant([input_var, clean_var])
            dp = DynComDispatchParams([input_var, clean_var])

            # Extract clones/children BEFORE forcing Unlock to fail (poison).
            dp_copy = dp.copy()
            dp_args = dp.arguments()
            sa_vars = sa_of_vars.to_variants()
            sa_list = sa_of_vars.to_list()
            extracted_sa = var_of_sa.to_safe_array()
            extracted_sa_py = var_of_sa.to_python()
            extracted_unk = input_var.to_interface()
            extracted_unk_py = input_var.to_python()
            extracted_ifaces = sa_of_unk.to_interfaces()
            assert extracted_unk is not None
            assert isinstance(extracted_unk_py, DynComValue)
            assert isinstance(extracted_sa_py, DynComSafeArray)
            assert extracted_ifaces[0] is not None

            # Deeply nested (6-layer Variant<SafeArray<Variant<...>>>, depth=12 > 8)
            # extraction must fail closed by conservatively inheriting parent provenance.
            deep_outer = DynComVariant.from_unknown(alias)
            deep_layers: list[Any] = [deep_outer]
            for _ in range(6):
                deep_sa = DynComSafeArray.from_variant([deep_outer])
                deep_layers.append(deep_sa)
                deep_outer = DynComVariant.from_safe_array(deep_sa)
                deep_layers.append(deep_outer)
            deep_dp = DynComDispatchParams([deep_outer])
            deep_extracted = deep_dp.arguments()[0]

            # Now poison `media` and release the original wrapper.
            fm.configure("mediaUnlockHr", 0x80004005)
            with pytest.raises(OSError):
                media_plan.read_copy(media)
            media.release()

            # Every pre-existing alias, clone, and extracted child (including deep!) MUST see poison.
            with pytest.raises(OSError, match="poisoned"):
                media_plan.read_copy(alias)
            with pytest.raises(OSError, match="poisoned"):
                DynComValue.from_variant(deep_extracted)
            with pytest.raises(OSError, match="poisoned"):
                DynComValue.from_dispatch_params(deep_dp)
            with pytest.raises(OSError, match="poisoned"):
                DynComValue.from_variant(input_var)
            with pytest.raises(OSError, match="poisoned"):
                DynComValue.from_interface_array(IID_IMF_MEDIA_BUFFER, [alias])
            with pytest.raises(OSError, match="poisoned"):
                DynComValue.from_dispatch_params(dp)
            with pytest.raises(OSError, match="poisoned"):
                DynComValue.from_dispatch_params(dp_copy)
            with pytest.raises(OSError, match="poisoned"):
                DynComValue.from_variant(dp_args[0])
            with pytest.raises(OSError, match="poisoned"):
                DynComValue.from_variant(sa_vars[0])
            with pytest.raises(OSError, match="poisoned"):
                DynComValue.from_variant(sa_list[0])
            with pytest.raises(OSError, match="poisoned"):
                DynComValue.from_safe_array(extracted_sa)
            with pytest.raises(OSError, match="poisoned"):
                DynComValue.from_safe_array(extracted_sa_py)
            with pytest.raises(OSError, match="poisoned"):
                media_plan.read_copy(extracted_unk)
            with pytest.raises(OSError, match="poisoned"):
                media_plan.read_copy(extracted_unk_py)
            with pytest.raises(OSError, match="poisoned"):
                media_plan.read_copy(extracted_ifaces[0])

            # Clean sibling variants extracted alongside poisoned ones remain healthy!
            clean_wrapped_1 = DynComValue.from_variant(dp_args[1])
            clean_wrapped_2 = DynComValue.from_variant(sa_vars[1])
            clean_wrapped_1.release()
            clean_wrapped_2.release()

            for item in (
                deep_extracted,
                deep_dp,
                *reversed(deep_layers),
                extracted_ifaces[0],
                extracted_unk_py,
                extracted_unk,
                extracted_sa_py,
                extracted_sa,
                *sa_list,
                *sa_vars,
                *dp_args,
                dp_copy,
                dp,
                sa_of_vars,
                var_of_sa,
                sa_of_unk,
                input_arr,
                clean_var,
                input_var,
                clean_media,
                alias,
            ):
                item.release()
            fm_clean.release_owners()
            fm.release_owners()
            assert "drop.media" in fm.events()

    _run_in_thread(work)


@pytest.mark.skipif(not _HAS_TEST_HOOKS, reason="requires test-hooks build")
def test_fixture_poisoned_object_blocks_all_receiver_and_laundering_paths() -> None:
    """Poisoned borrowed-copy COM objects must fail closed across cast/try_cast,
    set_error_info, IMalloc extraction, and both post-poison and pre-poison
    to_capsule/from_capsule and to_winrt/from_winrt round-trips."""
    FixtureCls: Any = _NATIVE_COM.DynComBorrowedCopyTestFixture
    media_plan = DynComBorrowedCopyPlan.prepare(
        _NATIVE_COM._test_com_borrowed_descriptor("media-buffer")
    )

    def poison_media(fixture: Any, obj: DynComValue) -> None:
        fixture.configure("mediaUnlockHr", 0x80004005)
        with pytest.raises(OSError):
            media_plan.read_copy(obj)
        fixture.configure("mediaUnlockHr", 0)

    def work() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            # 1. Direct receiver boundaries on a poisoned object: cast, try_cast,
            #    set_error_info, malloc_alloc, to_capsule, to_winrt all fail closed.
            f1 = FixtureCls()
            media1 = f1.object("media")
            pre_cast = media1.cast(IID_IUNKNOWN)
            pre_try_cast = media1.try_cast(IID_IMF_MEDIA_BUFFER)
            assert pre_try_cast is not None
            poison_media(f1, media1)

            with pytest.raises(OSError, match="poisoned"):
                media1.cast(IID_IUNKNOWN)
            with pytest.raises(OSError, match="poisoned"):
                media1.try_cast(IID_IUNKNOWN)
            with pytest.raises(OSError, match="poisoned"):
                to_capsule(media1)
            with pytest.raises(OSError, match="poisoned"):
                to_winrt(media1)
            with pytest.raises(OSError, match="poisoned"):
                media1.to_winrt_value()
            with pytest.raises(OSError, match="poisoned"):
                set_error_info(media1)
            with pytest.raises(OSError, match="poisoned"):
                malloc_alloc(media1, 16)

            # Release original media1; pre-poison cast/try_cast views STILL see poison!
            media1.release()
            f1.release_owners()
            with pytest.raises(OSError, match="poisoned"):
                media_plan.read_copy(pre_cast)
            with pytest.raises(OSError, match="poisoned"):
                pre_cast.cast(IID_IMF_MEDIA_BUFFER)
            with pytest.raises(OSError, match="poisoned"):
                media_plan.read_copy(pre_try_cast)
            pre_cast.release()
            pre_try_cast.release()
            assert "drop.media" in f1.events()

            # 2. Pre-poison PyCapsule laundering: cap = to_capsule(media), then poison
            #    + release media + release fixture owners; from_capsule must fail closed
            #    (borrow, adopt, and QI+adopt) rather than reviving as Idle!
            f2 = FixtureCls()
            media2 = f2.object("media")
            cap2 = to_capsule(media2)
            poison_media(f2, media2)
            media2.release()
            f2.release_owners()
            assert "drop.media" not in f2.events()

            with pytest.raises(OSError, match="poisoned"):
                from_capsule(cap2, adopt=False)
            with pytest.raises(OSError, match="poisoned"):
                from_capsule(cap2, IID_IUNKNOWN, adopt=False)
            with pytest.raises(OSError, match="poisoned"):
                from_capsule(cap2, IID_IUNKNOWN, adopt=True)
            with pytest.raises(OSError, match="poisoned"):
                from_capsule(cap2, adopt=True)
            del cap2
            assert "drop.media" in f2.events()

            # 3. Pre-poison to_winrt() laundering: w = to_winrt(media) (+ w2 = w.cast),
            #    then poison + release media + release fixture owners; from_winrt,
            #    DynComValue.from_winrt_value, to_capsule(w), and w.cast must fail closed!
            f3 = FixtureCls()
            media3 = f3.object("media")
            winrt_val = to_winrt(media3)
            winrt_cast = winrt_val.cast(WinGUID.parse(IID_IUNKNOWN))
            poison_media(f3, media3)
            media3.release()
            f3.release_owners()
            assert "drop.media" not in f3.events()

            with pytest.raises(OSError, match="poisoned"):
                from_winrt(winrt_val)
            with pytest.raises(OSError, match="poisoned"):
                DynComValue.from_winrt_value(winrt_val)
            with pytest.raises(OSError, match="poisoned"):
                to_capsule(winrt_val)
            with pytest.raises(OSError, match="poisoned"):
                winrt_val.cast(WinGUID.parse(IID_IUNKNOWN))
            with pytest.raises(OSError, match="poisoned"):
                from_winrt(winrt_cast)

            winrt_cast.release()
            winrt_val.release()
            assert "drop.media" in f3.events()

            # 4. Agile COM object bridged via to_winrt(): worker thread calling
            #    cast() / cast_base() / identity_raw() MUST fail closed BEFORE native
            #    QueryInterface both pre-poison and post-poison (never stripping
            #    com_context or reviving a poisoned object).
            f4 = FixtureCls()
            agile_media = f4.object("agile-media")
            winrt_agile = to_winrt(agile_media)
            qi_before_worker_pre = f4.agile_qi_count()

            def try_worker_casts() -> None:
                with ComApartment(COINIT_MULTITHREADED):
                    with pytest.raises(OSError, match="different COM apartment or thread"):
                        winrt_agile.cast(WinGUID.parse(IID_IUNKNOWN))
                    with pytest.raises(OSError, match="different COM apartment or thread"):
                        winrt_agile.cast_base(WinGUID.parse(IID_IUNKNOWN))
                    with pytest.raises(OSError, match="different COM apartment or thread"):
                        winrt_agile.identity_raw()

            _run_in_thread(try_worker_casts)
            assert f4.agile_qi_count() == qi_before_worker_pre

            # Poison on owner thread, release agile_media so only winrt_agile keeps it alive.
            poison_media(f4, agile_media)
            agile_media.release()
            assert "drop.agile-media" not in f4.events()

            qi_before_worker_post = f4.agile_qi_count()
            _run_in_thread(try_worker_casts)
            assert f4.agile_qi_count() == qi_before_worker_post

            # Back on owner thread, winrt_agile still enforces poisoned state.
            with pytest.raises(OSError, match="poisoned"):
                from_winrt(winrt_agile)
            with pytest.raises(OSError, match="poisoned"):
                winrt_agile.cast(WinGUID.parse(IID_IUNKNOWN))
            with pytest.raises(OSError, match="poisoned"):
                winrt_agile.cast_base(WinGUID.parse(IID_IUNKNOWN))
            with pytest.raises(OSError, match="poisoned"):
                winrt_agile.identity_raw()

            winrt_agile.release()
            assert "drop.agile-media" in f4.events()

    _run_in_thread(work)


def test_agile_to_winrt_worker_thread_cast_fails_closed() -> None:
    """Even in production builds (without test-hooks), an agile COM object
    bridged via `to_winrt()` must fail closed on worker-thread `cast()` /
    `cast_base()` so its retained borrowed-copy context slot cannot be stripped."""

    def work() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            raw_buf = DynWinRTValue.from_bytes(b"abcd")
            com_buf = from_winrt(raw_buf)
            winrt_agile = to_winrt(com_buf)
            com_buf.release()
            raw_buf.release()

            # Owner thread cast works and preserves bridging back via from_winrt().
            owner_cast = winrt_agile.cast(WinGUID.parse(IID_IUNKNOWN))
            back = from_winrt(owner_cast)
            back.release()
            owner_cast.release()

            def worker_cast() -> None:
                with ComApartment(COINIT_MULTITHREADED):
                    with pytest.raises(OSError, match="different COM apartment or thread"):
                        winrt_agile.cast(WinGUID.parse(IID_IUNKNOWN))
                    with pytest.raises(OSError, match="different COM apartment or thread"):
                        winrt_agile.cast_base(WinGUID.parse(IID_IUNKNOWN))

            _run_in_thread(worker_cast)
            winrt_agile.release()

    _run_in_thread(work)


@pytest.mark.skipif(not _HAS_TEST_HOOKS, reason="requires test-hooks build")
def test_fixture_native_completion_modes_cancellation_and_teardown() -> None:
    configure = _NATIVE_COM._test_com_completion_configure
    stats = _NATIVE_COM._test_com_completion_stats
    release_held = _NATIVE_COM._test_com_completion_release
    desc_json = _NATIVE_COM._test_com_completion_descriptor()
    test_path = "dynwinrt-test-render"

    audio_client_iface = DynComInterface.register_iunknown(
        "IAudioClient", IID_IAUDIO_CLIENT
    ).add_method_at(4, "GetBufferSize", DynComMethodSig().add_out(DynComType.u32()))
    endpoint_iface = DynComInterface.register_iunknown(
        "IAudioEndpointVolume", IID_IAUDIO_ENDPOINT_VOLUME
    ).add_method_at(5, "GetChannelCount", DynComMethodSig().add_out(DynComType.u32()))

    async def wait_clean(expected_results: int) -> None:
        deadline = time.monotonic() + 10.0
        while time.monotonic() < deadline:
            s = stats()
            if s["operation_created"] == s["operation_dropped"] and s["signals_live"] == 0:
                break
            await asyncio.sleep(0.005)
        s = stats()
        assert s["pending"] == 0
        assert s["result_created"] == expected_results
        assert s["result_dropped"] == expected_results
        assert s["wrong_thread"] == 0
        assert s["marshaling_errors"] == 0
        assert s["callback_errors"] == 0

    def run_for_apartment(apt_type: int) -> None:
        tag: contextvars.ContextVar[str] = contextvars.ContextVar("tag", default="")

        async def scenario() -> None:
            for mode in ("mta", "early", "duplicate"):
                configure(mode)
                token = tag.set(mode)
                try:
                    fut = activate_audio_interface_async(test_path, IID_IAUDIO_CLIENT)
                    assert stats()["result_calls"] == 0
                    val = await fut
                    assert tag.get() == mode
                    try:
                        frames = audio_client_iface.method(4).invoke(val, [])
                        assert frames is not None and frames.to_int() == 384
                    finally:
                        val.release()
                finally:
                    tag.reset(token)
                await wait_clean(1)

            # IAudioEndpointVolume target
            configure("mta")
            vol = await DynComAsync.activate_audio_interface(
                desc_json, test_path, IID_IAUDIO_ENDPOINT_VOLUME
            )
            try:
                ch = endpoint_iface.method(5).invoke(vol, [])
                assert ch is not None and ch.to_int() == 2
            finally:
                vol.release()
            await wait_clean(1)

            # All failure modes preserve exact stage & winerror and leak zero objects.
            failure_cases = [
                ("start-failure", "start", E_ACCESSDENIED, 0),
                ("early-start-failure", "start", E_ACCESSDENIED, 0),
                ("start-null", "start", None, 0),
                ("outer-failure", "result", E_FAIL, 0),
                ("outer-failure-written", "result", E_FAIL, 1),
                ("inner-failure", "activation", E_ACCESSDENIED, 0),
                ("inner-failure-written", "activation", E_ACCESSDENIED, 1),
                ("null-result", "result", None, 0),
                ("projection-failure", "projection", E_NOINTERFACE, 1),
            ]
            for mode, expected_stage, expected_hr, expected_created in failure_cases:
                configure(mode)
                with pytest.raises((OSError, RuntimeError)) as exc_info:
                    await activate_audio_interface_async(test_path, IID_IAUDIO_CLIENT)
                assert getattr(exc_info.value, "stage", None) == expected_stage, mode
                if expected_hr is not None:
                    assert isinstance(exc_info.value, OSError)
                    assert exc_info.value.winerror == expected_hr, mode
                await wait_clean(expected_created)

            # Cancellation releases pending record cleanly before held job fires.
            configure("held")
            before = dynwinrt.get_runtime_diagnostics().com.pending_completions
            fut = activate_audio_interface_async(test_path, IID_IAUDIO_CLIENT)
            assert dynwinrt.get_runtime_diagnostics().com.pending_completions == before + 1
            fut.cancel()
            await asyncio.sleep(0)
            assert stats()["pending"] == 0
            assert dynwinrt.get_runtime_diagnostics().com.pending_completions == before
            release_held()
            await wait_clean(0)

            # MAX_PENDING (256) cap enforced cleanly.
            configure("held")
            pending_futs = [
                activate_audio_interface_async(test_path, IID_IAUDIO_CLIENT)
                for _ in range(256)
            ]
            with pytest.raises(RuntimeError, match="limit.*256"):
                activate_audio_interface_async(test_path, IID_IAUDIO_CLIENT)
            for f in pending_futs:
                f.cancel()
            await asyncio.sleep(0)
            release_held()
            await wait_clean(0)

        try:
            with ComApartment(apt_type):
                asyncio.run(scenario())

            # Apartment close while a completion is held rejects future and cleans up.
            async def teardown_scenario() -> None:
                configure("held")
                apt = ComApartment(apt_type)
                apt.__enter__()
                fut = activate_audio_interface_async(test_path, IID_IAUDIO_CLIENT)
                assert stats()["pending"] == 1
                apt.close()
                assert stats()["pending"] == 0
                with pytest.raises(RuntimeError) as close_err:
                    await fut
                assert getattr(close_err.value, "stage", None) == "dispatch"
                release_held()
                await wait_clean(0)

            asyncio.run(teardown_scenario())

            # Closed event loop leaves a dangling held future; next loop prunes it
            # before enforcing MAX_PENDING (256) and ComApartment drains cleanly.
            with ComApartment(apt_type):
                configure("held")

                async def leave_dangling() -> None:
                    _ = activate_audio_interface_async(test_path, IID_IAUDIO_CLIENT)

                asyncio.run(leave_dangling())
                assert stats()["pending"] == 1

                async def verify_pruned() -> None:
                    futs = [
                        activate_audio_interface_async(test_path, IID_IAUDIO_CLIENT)
                        for _ in range(256)
                    ]
                    assert stats()["pending"] == 256
                    for f in futs:
                        f.cancel()
                    await asyncio.sleep(0)
                    release_held()
                    await wait_clean(0)

                asyncio.run(verify_pruned())
        finally:
            configure(None)

    _run_in_thread(lambda: run_for_apartment(COINIT_APARTMENTTHREADED))
    _run_in_thread(lambda: run_for_apartment(COINIT_MULTITHREADED))


@pytest.mark.skipif(not _HAS_TEST_HOOKS, reason="requires test-hooks build")
def test_shutdown_python_callbacks_settles_live_completion_futures() -> None:
    """Explicit `shutdown_python_callbacks()` must settle outstanding Futures
    on both the calling thread and other threads' live asyncio loops rather
    than stranding them permanently pending."""
    code = r"""
import asyncio
import threading
import dynwinrt
import dynwinrt.com as com
from importlib import import_module

_com = import_module("dynwinrt.dynwinrt")._com
IID_IAUDIO_CLIENT = "1cb9ad4c-dbfa-4c32-b178-c2f568a703b2"

# 1. Cross-thread scenario: worker thread holds a pending completion on its own loop;
#    main thread calls shutdown_python_callbacks(); worker's await MUST wake up!
worker_ready = threading.Event()
worker_errors = []

def worker():
    try:
        with com.ComApartment(com.COINIT_APARTMENTTHREADED):
            _com._test_com_completion_configure("held")
            async def run_worker():
                fut = com.activate_audio_interface_async("dynwinrt-test-render", IID_IAUDIO_CLIENT)
                worker_ready.set()
                try:
                    await asyncio.wait_for(fut, timeout=10.0)
                    raise AssertionError("expected RuntimeError on shutdown")
                except RuntimeError as exc:
                    assert getattr(exc, "stage", None) == "dispatch", getattr(exc, "stage", None)
            asyncio.run(run_worker())
    except BaseException as exc:
        worker_errors.append(exc)
    finally:
        worker_ready.set()

t = threading.Thread(target=worker)
t.start()
assert worker_ready.wait(timeout=10.0)

# 2. Same-thread scenario: start a pending completion on main thread, then call
#    shutdown_python_callbacks() and verify fut.done() is immediately True!
with com.ComApartment(com.COINIT_APARTMENTTHREADED):
    _com._test_com_completion_configure("held")
    async def run_main():
        fut = com.activate_audio_interface_async("dynwinrt-test-render", IID_IAUDIO_CLIENT)
        assert not fut.done()
        dynwinrt.shutdown_python_callbacks()
        assert fut.done(), "shutdown_python_callbacks() must not strand live Future pending"
        try:
            await fut
            raise AssertionError("expected RuntimeError on shutdown")
        except RuntimeError as exc:
            assert getattr(exc, "stage", None) == "dispatch", getattr(exc, "stage", None)
    asyncio.run(run_main())

t.join(timeout=10.0)
assert not t.is_alive(), "worker thread hung waiting for shutdown settlement"
assert not worker_errors, f"worker error: {worker_errors}"
_com._test_com_completion_release()
"""
    proc = subprocess.run(
        [sys.executable, "-c", code],
        capture_output=True,
        text=True,
        timeout=30,
        check=False,
    )
    assert proc.returncode == 0, f"stdout={proc.stdout}\nstderr={proc.stderr}"


@pytest.mark.skipif(not _HAS_TEST_HOOKS, reason="requires test-hooks build")
def test_create_future_concurrent_shutdown_toctou_fails_closed() -> None:
    """Pausing inside `loop.create_future()` while another thread runs
    `shutdown_python_callbacks()` to completion must fail closed with
    RuntimeError and leave zero pending/live operations (never return a dead
    pending Future)."""
    code = r"""
import asyncio
import threading
import dynwinrt
import dynwinrt.com as com
from importlib import import_module

_com = import_module("dynwinrt.dynwinrt")._com
IID_IAUDIO_CLIENT = "1cb9ad4c-dbfa-4c32-b178-c2f568a703b2"

entered_create_future = threading.Event()
shutdown_done = threading.Event()
shutdown_errors = []

def run_shutdown():
    try:
        assert entered_create_future.wait(timeout=10.0)
        dynwinrt.shutdown_python_callbacks()
    except BaseException as exc:
        shutdown_errors.append(exc)
    finally:
        shutdown_done.set()

t = threading.Thread(target=run_shutdown)
t.start()

with com.ComApartment(com.COINIT_APARTMENTTHREADED):
    _com._test_com_completion_configure("held")

    async def run_main():
        loop = asyncio.get_running_loop()
        orig_create_future = loop.create_future

        def paused_create_future():
            entered_create_future.set()
            assert shutdown_done.wait(timeout=10.0)
            return orig_create_future()

        loop.create_future = paused_create_future
        try:
            try:
                fut = com.activate_audio_interface_async(
                    "dynwinrt-test-render", IID_IAUDIO_CLIENT
                )
            except RuntimeError as exc:
                assert getattr(exc, "stage", None) == "dispatch", getattr(exc, "stage", None)
            else:
                raise AssertionError(f"Expected RuntimeError after concurrent shutdown, got {fut!r}")
        finally:
            loop.create_future = orig_create_future

        s = _com._test_com_completion_stats()
        assert s["pending"] == 0, s
        assert s["start_calls"] == 0, s
        assert s["operation_created"] == 0, s
        assert s["signals_live"] == 0, s

    asyncio.run(run_main())

t.join(timeout=10.0)
assert not t.is_alive()
assert not shutdown_errors, f"shutdown errors: {shutdown_errors}"
"""
    proc = subprocess.run(
        [sys.executable, "-c", code],
        capture_output=True,
        text=True,
        timeout=30,
        check=False,
    )
    assert proc.returncode == 0, f"stdout={proc.stdout}\nstderr={proc.stderr}"


# ======================================================================
# 8. Strict mypy & pyright positive + negative stub checks
# ======================================================================


def _resolve_pyright_command() -> list[str] | None:
    configured = os.environ.get("DYNWINRT_PYRIGHT")
    if configured:
        path = Path(configured)
        if len(path.parts) > 1:
            assert path.is_file(), f"Configured DYNWINRT_PYRIGHT does not exist: {path}"
        return [configured]
    for candidate in ("pyright.cmd", "pyright"):
        found = shutil.which(candidate)
        if found:
            return [found]
    for name in ("pyright.exe", "pyright.cmd"):
        sibling = Path(sys.executable).parent / name
        if sibling.is_file():
            return [str(sibling)]
    if importlib.util.find_spec("pyright") is not None:
        return [sys.executable, "-m", "pyright"]
    return None


def test_com_borrowed_completion_stubs_mypy_and_pyright_strict(tmp_path: Path) -> None:
    positive = tmp_path / "borrowed_completion_positive.py"
    positive.write_text(
        """
from __future__ import annotations

import asyncio
from typing import Literal
import uuid

from dynwinrt import WinGUID
import dynwinrt.com as com
import dynwinrt.com.abi as com_abi


async def exercise(val: com_abi.DynComValue, desc: str) -> None:
    sig: com_abi.DynComMethodSig = (
        com_abi.DynComMethodSig()
        .add_in(com_abi.DynComType.refiid())
        .add_out(com_abi.DynComType.owned_com_pointer())
        .with_context_effect(desc)
    )
    _ = sig

    plan: com_abi.DynComBorrowedCopyPlan = com_abi.DynComBorrowedCopyPlan.prepare(desc)
    plan.write_frames_copy(val, b"\\x00" * 8)
    plan.write_frames_copy(val, bytearray(8), 2)
    plan.write_frames_copy(val, memoryview(bytearray(8)), 2)
    plan.write_silence(val, 4)

    pkt: com.DynComCapturePacketCopy | None = plan.read_packet_copy(val)
    if pkt is not None:
        kind: Literal["data", "silent"] = pkt.kind
        data: bytes | None = pkt.data
        frames: int = pkt.frames
        flags: int = pkt.flags
        ts_ok: bool = pkt.timestamps_valid
        dev_pos: int | None = pkt.device_position
        qpc_pos: int | None = pkt.qpc_position
        _ = (kind, data, frames, flags, ts_ok, dev_pos, qpc_pos)

    raw_bytes: bytes = plan.read_copy(val)
    plan.replace_copy(val, bytearray(raw_bytes))

    bmp: com.DynComBitmapCopy = plan.read_locked_bgra8_copy(val, 0, 0, 2, 2)
    bmp_data: bytes = bmp.data
    bmp_w: int = bmp.width
    bmp_h: int = bmp.height
    bmp_s: int = bmp.stride
    _ = (bmp_data, bmp_w, bmp_h, bmp_s)

    fut_str: asyncio.Future[com_abi.DynComValue] = com.activate_audio_interface_async(
        "dev", "1cb9ad4c-dbfa-4c32-b178-c2f568a703b2"
    )
    fut_uuid: asyncio.Future[com_abi.DynComValue] = com.activate_audio_interface_async(
        "dev", uuid.UUID("5cdf2c82-841e-4546-9722-0cf74078229a")
    )
    fut_guid: asyncio.Future[com_abi.DynComValue] = com_abi.DynComAsync.activate_audio_interface(
        desc, "dev", WinGUID.parse("1cb9ad4c-dbfa-4c32-b178-c2f568a703b2")
    )
    _a: com_abi.DynComValue = await fut_str
    _b: com_abi.DynComValue = await fut_uuid
    _c: com_abi.DynComValue = await fut_guid
    _ = (_a, _b, _c)
""".strip()
        + "\n",
        encoding="utf-8",
    )

    mypy_negative = tmp_path / "borrowed_completion_mypy_negative.py"
    mypy_negative.write_text(
        """
from __future__ import annotations

from typing import Literal

import dynwinrt.com as com
import dynwinrt.com.abi as com_abi


def check_errors(
    val: com_abi.DynComValue,
    plan: com_abi.DynComBorrowedCopyPlan,
    pkt: com.DynComCapturePacketCopy,
    bmp: com.DynComBitmapCopy,
) -> None:
    _leak1 = com.DynComBorrowedCopyPlan  # type: ignore[attr-defined]
    _leak2 = com.DynComAsync  # type: ignore[attr-defined]
    com.activate_audio_interface_async(123, "1cb9ad4c-dbfa-4c32-b178-c2f568a703b2")  # type: ignore[arg-type]
    com.activate_audio_interface_async("dev", 123)  # type: ignore[arg-type]
    com_abi.DynComAsync.activate_audio_interface(123, "dev", "1cb9ad4c-dbfa-4c32-b178-c2f568a703b2")  # type: ignore[arg-type]
    com_abi.DynComBorrowedCopyPlan.prepare(123)  # type: ignore[arg-type]
    com_abi.DynComMethodSig().with_context_effect(123)  # type: ignore[arg-type]
    plan.write_frames_copy(val, "not-a-buffer")  # type: ignore[arg-type]
    plan.write_silence(val, 1.5)  # type: ignore[arg-type]
    plan.read_locked_bgra8_copy(val, 0, 0, 2.5, 2)  # type: ignore[arg-type]
    bad_kind: Literal["other"] = pkt.kind  # type: ignore[assignment]
    bmp.stride = 4  # type: ignore[misc]
    _ = (_leak1, _leak2, bad_kind)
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
                str(mypy_negative),
            ],
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
        )
        assert result.returncode == 0, f"mypy {py_ver}:\n{result.stdout}\n{result.stderr}"

    pyright_cmd = _resolve_pyright_command()
    if pyright_cmd is None:
        assert os.environ.get("DYNWINRT_REQUIRE_PYRIGHT") != "1", (
            "pyright is required (DYNWINRT_REQUIRE_PYRIGHT=1); set DYNWINRT_PYRIGHT or install pyright"
        )
        return

    pyright_config = tmp_path / "pyrightconfig.json"
    pyright_config.write_text(
        '{"typeCheckingMode": "strict", "reportUnnecessaryTypeIgnoreComment": true}\n',
        encoding="utf-8",
    )
    pyright_negative = tmp_path / "borrowed_completion_pyright_negative.py"
    pyright_negative.write_text(
        """
from __future__ import annotations

from typing import Literal

import dynwinrt.com as com
import dynwinrt.com.abi as com_abi


def check_errors(
    val: com_abi.DynComValue,
    plan: com_abi.DynComBorrowedCopyPlan,
    pkt: com.DynComCapturePacketCopy,
    bmp: com.DynComBitmapCopy,
) -> None:
    com.DynComBorrowedCopyPlan  # pyright: ignore[reportAttributeAccessIssue, reportUnknownMemberType]
    com.DynComAsync  # pyright: ignore[reportAttributeAccessIssue, reportUnknownMemberType]
    com.activate_audio_interface_async(123, "1cb9ad4c-dbfa-4c32-b178-c2f568a703b2")  # pyright: ignore[reportArgumentType]
    com.activate_audio_interface_async("dev", 123)  # pyright: ignore[reportArgumentType]
    com_abi.DynComAsync.activate_audio_interface(123, "dev", "1cb9ad4c-dbfa-4c32-b178-c2f568a703b2")  # pyright: ignore[reportArgumentType]
    com_abi.DynComBorrowedCopyPlan.prepare(123)  # pyright: ignore[reportArgumentType]
    com_abi.DynComMethodSig().with_context_effect(123)  # pyright: ignore[reportArgumentType]
    plan.write_frames_copy(val, "not-a-buffer")  # pyright: ignore[reportArgumentType]
    plan.write_silence(val, 1.5)  # pyright: ignore[reportArgumentType]
    plan.read_locked_bgra8_copy(val, 0, 0, 2.5, 2)  # pyright: ignore[reportArgumentType]
    bad_kind: Literal["other"] = pkt.kind  # pyright: ignore[reportAssignmentType]
    bmp.stride = 4  # pyright: ignore[reportAttributeAccessIssue]
    _ = bad_kind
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
            check=False,
        )
        assert pr.returncode == 0, f"pyright {py_ver}:\n{pr.stdout}\n{pr.stderr}"
