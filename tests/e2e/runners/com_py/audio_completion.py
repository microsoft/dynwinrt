# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""E2E: Generated `--lang py` native one-shot audio completion (`activate_audio_interface_async`)
+ borrowed-copy facades (`IAudioRenderClient`, `IAudioCaptureClient`, `IMFMediaBuffer`) + zero
`dynwinrt.com.unsafe` import verification."""

from __future__ import annotations

import asyncio
from pathlib import Path
import sys

from _helpers import setup_generated_imports


def _assert_zero_com_unsafe_imports(com_dir: Path) -> None:
    unsafe_dir = (com_dir / "unsafe").resolve()
    checked = 0
    for path in sorted(com_dir.rglob("*")):
        if not path.is_file() or path.suffix not in (".py", ".pyi"):
            continue
        if unsafe_dir in path.resolve().parents:
            continue
        text = path.read_text(encoding="utf-8")
        assert "com.unsafe" not in text, (
            f"Safe generated Python COM file {path} must never import dynwinrt.com.unsafe"
        )
        checked += 1
    assert checked > 0, f"No generated Python COM files found under {com_dir}"


def main() -> None:
    args = setup_generated_imports()
    _assert_zero_com_unsafe_imports(Path(args.generated) / "com")

    # Ensure importing generated safe COM bindings NEVER loads dynwinrt.com.unsafe.
    sys.modules.pop("dynwinrt.com.unsafe", None)

    from dynwinrt import DynWinRTMethodSig, DynWinRTType, DynWinRTValue, RO_INIT_SINGLETHREADED, RoApartment, WinGUID
    from dynwinrt.com import COINIT_APARTMENTTHREADED, ComApartment
    from com import (
        IAudioCaptureClient,
        IAudioClient,
        IAudioEndpointVolume,
        IAudioRenderClient,
        IMFMediaBuffer,
        ITaskbarList3,
        activate_audio_interface_async,
    )

    assert "dynwinrt.com.unsafe" not in sys.modules, (
        "Importing safe generated Python COM bindings must not import dynwinrt.com.unsafe"
    )
    assert hasattr(IAudioRenderClient, "write_frames_copy")
    assert hasattr(IAudioRenderClient, "write_silence")
    assert hasattr(IAudioCaptureClient, "read_packet_copy")
    assert hasattr(IMFMediaBuffer, "read_copy")
    assert hasattr(IMFMediaBuffer, "replace_copy")

    async def _run_completion_checks() -> None:
        # 1. Fail closed eagerly on unregistered Python types.
        try:
            activate_audio_interface_async("dev", int)
        except TypeError:
            pass
        else:
            raise AssertionError("Unregistered interface class must raise TypeError")

        # 2. Fail closed eagerly on disallowed COM interface classes.
        try:
            activate_audio_interface_async("dev", ITaskbarList3)
        except ValueError as exc:
            assert getattr(exc, "stage", None) == "input", exc
        else:
            raise AssertionError("Disallowed target interface must raise ValueError")

        # 3. Live MMDevAPI.dll call with a synthetic nonexistent endpoint path fails cleanly.
        synthetic_path = (
            "\\\\?\\SWD#MMDEVAPI#{0.0.0.00000000}.{00000000-0000-0000-0000-000000000000}"
        )
        try:
            await activate_audio_interface_async(synthetic_path, IAudioClient)
        except OSError as exc:
            assert exc.winerror is not None and exc.winerror < 0, exc
            assert getattr(exc, "stage", None) in {"start", "activation", "result"}, exc
        else:
            raise AssertionError("Synthetic audio endpoint unexpectedly activated")

        # 4. Best-effort live activation of the real Windows default render endpoint when present.
        factory = DynWinRTValue.activation_factory("Windows.Media.Devices.MediaDevice")
        statics_iid = WinGUID.parse("aa2d9a40-909f-4bba-bf8b-0c0d296f14f0")
        statics = DynWinRTType.register_interface("IMediaDeviceStatics", statics_iid)
        s0 = DynWinRTMethodSig().add_out(DynWinRTType.hstring())
        s1 = DynWinRTMethodSig().add_in(DynWinRTType.i32_type()).add_out(DynWinRTType.hstring())
        (
            statics.add_method("GetAudioCaptureSelector", s0)
            .add_method("GetAudioRenderSelector", s0)
            .add_method("GetDefaultAudioCaptureId", s1)
            .add_method("GetDefaultAudioRenderId", s1)
        )
        statics_obj = factory.cast(statics_iid)
        try:
            default_id = statics.method(9).invoke(
                statics_obj, [DynWinRTValue.from_i32(0)]
            ).to_string()
        finally:
            statics_obj.release()
            factory.release()

        if default_id:
            with await activate_audio_interface_async(default_id, IAudioClient) as client:
                with client.get_mix_format() as mix_fmt:
                    assert mix_fmt.channels >= 1
                    assert mix_fmt.samples_per_second >= 8000
            with await activate_audio_interface_async(
                default_id, IAudioEndpointVolume
            ) as vol:
                assert vol.get_channel_count() >= 1

    with RoApartment(RO_INIT_SINGLETHREADED):
        with ComApartment(COINIT_APARTMENTTHREADED):
            asyncio.run(_run_completion_checks())

    print("audio-completion ok")


if __name__ == "__main__":
    main()
