# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Wave 8 E2E parity (Python):
Live stock-Windows generated `*Unsafe` v2 companion invocation (WIC in-memory CPU path):
- 3-layer boundary, manifest v2, support schema v14, PEP 562 lazy index, read-only .support
- IWICBitmapLockUnsafe: metadata-complete + manual pointerOutput (ownership="borrowed")
- IWICBitmapEncoderUnsafe: metadata-complete + pre-dispatch InterfaceReplacement rollback + live HRESULT error
"""

from __future__ import annotations

import json
from pathlib import Path
import tempfile
from types import MappingProxyType
from uuid import UUID

from _helpers import setup_generated_imports

CLSID_WIC_IMAGING_FACTORY = "cacaf262-9370-4615-a13b-9f5539da4c0a"
GUID_WIC_PIXEL_FORMAT_32BPP_BGRA = "6fddc324-4e03-4bfe-b185-3d77768dc90f"
GUID_CONTAINER_FORMAT_PNG = "1b7cfaf4-713f-473c-bbcd-6137425faeaf"
GUID_VENDOR_MICROSOFT = "f0e749ca-edef-4589-a73a-ee0e626a2a2b"
WIC_BITMAP_LOCK_READ = 1
WIC_BITMAP_ENCODER_NO_CACHE = 2


def main() -> None:
    args = setup_generated_imports()
    com_root = Path(args.generated).resolve() / "com"

    from dynwinrt.com import (
        COINIT_APARTMENTTHREADED,
        ComApartment,
        project_as,
    )
    from dynwinrt.com.abi import co_create_instance
    from dynwinrt.com.unsafe import (
        DynComRaw,
        DynComRawMemory,
        DynComRawOwnedComPointer,
    )
    import com as safe_com
    import com.unsafe as unsafe_com
    from com import IWICBitmap, IWICImagingFactory, IWICStream, WICRect
    from com.unsafe import (
        DynComUnsafeError,
        HandleOutput,
        IWICBitmapEncoderUnsafe,
        IWICBitmapLockUnsafe,
        InterfaceReplacement,
        PointerOutput,
        UnsafeFailedHandle,
        UnsafeFailureOutput,
        UnsafeInterfaceReplacementResult,
        UnsafeOwnedPointer,
    )

    # ------------------------------------------------------------------
    # 1. 3-layer boundary, manifest v2, support schema v14, PEP 562 lazy index
    # ------------------------------------------------------------------
    assert not hasattr(safe_com, "IWICBitmapLockUnsafe")
    assert not hasattr(safe_com, "IWICBitmapEncoderUnsafe")
    assert "IWICBitmapLockUnsafe" not in safe_com.__all__
    assert "IWICBitmapEncoderUnsafe" not in safe_com.__all__
    assert "IWICBitmapLockUnsafe" in unsafe_com.__all__
    assert "IWICBitmapEncoderUnsafe" in unsafe_com.__all__
    assert all(
        cls is not None
        for cls in (
            PointerOutput,
            HandleOutput,
            InterfaceReplacement,
            UnsafeOwnedPointer,
            UnsafeInterfaceReplacementResult,
            UnsafeFailureOutput,
            UnsafeFailedHandle,
            DynComUnsafeError,
        )
    )
    assert isinstance(IWICBitmapLockUnsafe.support, MappingProxyType)

    manifest = json.loads((com_root / ".dynwinrt-com-py-manifest.json").read_text("utf-8"))
    assert manifest["version"] == 2
    support = json.loads((com_root / "unsafe" / "support.json").read_text("utf-8"))
    assert support["schemaVersion"] == 14
    for iface in support["interfaces"]:
        for method in iface["methods"]:
            for req in method["strategyRequirements"]:
                assert req["strategy"] != "unmodeledManualContract"
                assert req["strategy"] != "UnsafeRawCall"

    width, height = 4, 2
    stride = width * 4
    expected_pixels = bytes(range(stride * height))

    with ComApartment(COINIT_APARTMENTTHREADED):
        with co_create_instance(CLSID_WIC_IMAGING_FACTORY, IWICImagingFactory.IID) as raw_factory:
            with IWICImagingFactory.from_value(raw_factory) as factory:
                # --------------------------------------------------------------
                # 2. Live IWICBitmap -> IWICBitmapLockUnsafe
                # --------------------------------------------------------------
                with factory.create_bitmap_from_memory(
                    width,
                    height,
                    GUID_WIC_PIXEL_FORMAT_32BPP_BGRA,
                    stride,
                    expected_pixels,
                ) as raw_bmp:
                    with project_as(raw_bmp, IWICBitmap) as bmp:
                        with (
                            WICRect(x=0, y=0, width=width, height=height) as lock_rect,
                            bmp.lock(lock_rect, WIC_BITMAP_LOCK_READ) as raw_lock,
                            IWICBitmapLockUnsafe.from_value(raw_lock) as lock_unsafe,
                        ):
                            with (
                                DynComRawMemory.allocate(4, 4) as w_mem,
                                DynComRawMemory.allocate(4, 4) as h_mem,
                            ):
                                lock_unsafe.get_size(w_mem, h_mem)
                                assert w_mem.read_u32(0) == width
                                assert h_mem.read_u32(0) == height

                            with DynComRawMemory.allocate(4, 4) as stride_mem:
                                lock_unsafe.get_stride(stride_mem)
                                assert stride_mem.read_u32(0) == stride

                            with DynComRawMemory.allocate(16, 4) as fmt_mem:
                                lock_unsafe.get_pixel_format(fmt_mem)
                                assert (
                                    fmt_mem.read_bytes(0, 16)
                                    == UUID(GUID_WIC_PIXEL_FORMAT_32BPP_BGRA).bytes_le
                                )

                            # Manual v2 pointerOutput with keyword-only ownership="borrowed".
                            with DynComRawMemory.allocate(4, 4) as cb_mem:
                                data_ptr = lock_unsafe.get_data_pointer(
                                    cb_mem,
                                    ownership="borrowed",
                                )
                                assert cb_mem.read_u32(0) == len(expected_pixels)
                                assert not data_ptr.is_null
                                with DynComRawMemory.from_unsafe_pointer(
                                    data_ptr,
                                    len(expected_pixels),
                                    1,
                                ) as pixel_view:
                                    assert (
                                        pixel_view.read_bytes(0, len(expected_pixels))
                                        == expected_pixels
                                    )

                                # Pre-dispatch fail-closed checks: overlapping writable spans.
                                ptr_size = DynComRaw.pointer_size()
                                with DynComRawMemory.allocate(ptr_size, ptr_size) as overlap:
                                    try:
                                        lock_unsafe.get_data_pointer(
                                            overlap,
                                            ownership="borrowed",
                                            slot=overlap,
                                        )
                                        raise AssertionError(
                                            "Expected ValueError for overlapping writable spans"
                                        )
                                    except ValueError as exc:
                                        assert "overlap" in str(exc).lower()
                                        # The generated rollback frame holds both the error and
                                        # its temporary pointer arguments. Break the cycle now.
                                        exc.__traceback__ = None

                # --------------------------------------------------------------
                # 3. Live IWICBitmapEncoderUnsafe
                # --------------------------------------------------------------
                generic_write = 0x40000000
                with tempfile.TemporaryDirectory(prefix="dynwinrt-w8-wic-") as tmp_dir:
                    with (
                        factory.create_encoder(
                            GUID_CONTAINER_FORMAT_PNG,
                            GUID_VENDOR_MICROSOFT,
                        ) as raw_encoder,
                        IWICBitmapEncoderUnsafe.from_value(raw_encoder) as encoder,
                    ):
                        with DynComRawMemory.allocate(16, 4) as fmt_mem:
                            encoder.get_container_format(fmt_mem)
                            assert (
                                fmt_mem.read_bytes(0, 16)
                                == UUID(GUID_CONTAINER_FORMAT_PNG).bytes_le
                            )

                        with factory.create_stream() as raw_stream:
                            with project_as(raw_stream, IWICStream) as stream:
                                stream.initialize_from_filename(
                                    str(Path(tmp_dir) / "out.png"),
                                    generic_write,
                                )
                                encoder.initialize(raw_stream, WIC_BITMAP_ENCODER_NO_CACHE)

                                # Pre-dispatch InterfaceReplacement rollback check ONLY: overlapping
                                # slots intentionally reject BEFORE native CreateNewFrame is entered.
                                # Do not pass a populated InterfaceReplacement owner to live
                                # CreateNewFrame (WIC requires NULL or a pointer to NULL).
                                ptr_size = DynComRaw.pointer_size()
                                with (
                                    DynComRawOwnedComPointer.add_ref(raw_stream) as owner,
                                    DynComRawMemory.allocate(ptr_size, ptr_size) as shared_slot,
                                ):
                                    orig_addr = owner.address
                                    try:
                                        encoder.create_new_frame(
                                            shared_slot,
                                            InterfaceReplacement(
                                                owner,
                                                mode="consumes_old",
                                                slot=shared_slot,
                                            ),
                                        )
                                        raise AssertionError(
                                            "Expected ValueError for overlapping replacement slot"
                                        )
                                    except ValueError as exc:
                                        assert "overlap" in str(exc).lower()
                                        exc.__traceback__ = None
                                    assert owner.is_released is False
                                    assert owner.address == orig_addr

                                # Live WIC HRESULT failure on Commit() with no frame added.
                                try:
                                    encoder.commit()
                                    raise AssertionError(
                                        "Expected OSError from empty encoder.commit()"
                                    )
                                except OSError as exc:
                                    hr = getattr(exc, "winerror", None)
                                    assert isinstance(hr, int) and hr < 0

    print("wave8-unsafe-companion ok")


if __name__ == "__main__":
    main()
