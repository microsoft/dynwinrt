# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""E2E: IWICImagingFactory activation, stream creation, and IWICBitmap creation/query."""

from __future__ import annotations

import ctypes

from _helpers import setup_generated_imports

CLSID_WIC_IMAGING_FACTORY = "cacaf262-9370-4615-a13b-9f5539da4c0a"
GUID_WIC_PIXEL_FORMAT_32BPP_BGRA = "6fddc324-4e03-4bfe-b185-3d77768dc90f"
GUID_CONTAINER_FORMAT_PNG = "1b7cfaf4-713f-473c-bbcd-6137425faeaf"
GUID_VENDOR_MICROSOFT = "f0e749ca-edef-4589-a73a-ee0e626a2a2b"
IID_IPROPERTYBAG2 = "22f55882-280b-11d0-a8a9-00a0c90c2004"


def main() -> None:
    setup_generated_imports()

    from dynwinrt import WinGUID, get_runtime_diagnostics
    from dynwinrt.com import (
        COINIT_APARTMENTTHREADED,
        ComApartment,
        DynComBitmapCopy,
        project_as,
    )
    from dynwinrt.com.abi import (
        DynComInterface, DynComMethodSig, DynComType, DynComValue, co_create_instance,
    )
    from com import IWICBitmap, IWICBitmapFrameEncode, IWICImagingFactory, IWICPalette, IWICStream, WICBitmapCreateCacheOption
    from com.unsafe import IWICBitmapEncoderUnsafe

    with ComApartment(COINIT_APARTMENTTHREADED):
        before = get_runtime_diagnostics().com
        raw_factory = co_create_instance(
            CLSID_WIC_IMAGING_FACTORY,
            IWICImagingFactory.IID,
        )
        with IWICImagingFactory.from_value(raw_factory) as factory:
            raw_factory.release()
            with factory.create_palette() as raw_palette, project_as(raw_palette, IWICPalette) as palette:
                palette.initialize_predefined(2, False)  # WICBitmapPaletteTypeFixedBW
                assert palette.get_colors(4) == [0xff000000, 0xffffffff]

            # Keep the writable backing bytes alive until the stream and encoder are released.
            png = ctypes.create_string_buffer(4096)
            with (
                factory.create_stream() as wic_stream,
                factory.create_encoder(GUID_CONTAINER_FORMAT_PNG, GUID_VENDOR_MICROSOFT) as raw_encoder,
                IWICBitmapEncoderUnsafe.from_value(raw_encoder) as encoder,
            ):
                assert not wic_stream.is_null()
                stream = DynComInterface.register_iunknown("IWICStream", IWICStream.IID)
                init = DynComMethodSig().add_in(DynComType.data_pointer()).add_in(DynComType.u32())
                stream.add_method_at(16, "InitializeFromMemory", init).method(16).invoke(
                    wic_stream,
                    [DynComValue.from_data_pointer(ctypes.addressof(png)), DynComValue.from_u32(len(png))],
                )
                encoder.initialize(wic_stream, 2)  # WICBitmapEncoderNoCache
                # Request the default bag with an initially NULL IPropertyBag2* slot.
                abi = DynComInterface.register_iunknown("IWICBitmapEncoder", IWICBitmapEncoderUnsafe.IID)
                create = (
                    DynComMethodSig()
                    .add_out(DynComType.interface_type(IWICBitmapFrameEncode.IID))
                    .add_out(DynComType.interface_type(IID_IPROPERTYBAG2))
                )
                create_frame = abi.add_method_at(10, "CreateNewFrame", create).method(10)
                raw_frame, options = create_frame.invoke_all(raw_encoder)
                with raw_frame, options, project_as(raw_frame, IWICBitmapFrameEncode) as frame:
                    frame.initialize(options)
                    frame.set_size(1, 1)
                    try:
                        frame.set_pixel_format(None)
                    except (TypeError, ValueError):
                        pass
                    else:
                        raise AssertionError("A required GUID pointer accepted None")
                    fmt = frame.set_pixel_format(WinGUID.parse(GUID_WIC_PIXEL_FORMAT_32BPP_BGRA))
                    assert isinstance(fmt, WinGUID)
                    assert fmt.to_string().lower() == GUID_WIC_PIXEL_FORMAT_32BPP_BGRA
                    frame.write_pixels(1, 4, b"\x00\x00\xff\xff")
                    frame.commit()
                    encoder.commit()
            assert png.raw.startswith(b"\x89PNG\r\n\x1a\n")
            assert 0 < png.raw.index(b"IDAT") < png.raw.index(b"IEND")

            # Create an in-memory 4x2 BGRA bitmap with known pixel bytes and query it.
            width, height = 4, 2
            stride = width * 4
            pixels = bytes(range(stride * height))
            with factory.create_bitmap_from_memory(
                width,
                height,
                GUID_WIC_PIXEL_FORMAT_32BPP_BGRA,
                stride,
                pixels,
            ) as raw_bmp:
                with project_as(raw_bmp, IWICBitmap) as bmp:
                    assert bmp.get_size() == (width, height)
                    assert (
                        bmp.get_pixel_format().to_string().lower()
                        == GUID_WIC_PIXEL_FORMAT_32BPP_BGRA
                    )
                    bmp.set_resolution(144.0, 96.0)
                    assert bmp.get_resolution() == (144.0, 96.0)
                    copied = bmp.copy_pixels(None, stride, len(pixels))
                    assert copied == pixels

                    # Phase 3 bounded borrowed-copy transaction: full bitmap & cropped sub-rect.
                    full_copy = bmp.read_locked_bgra8_copy(0, 0, width, height)
                    assert isinstance(full_copy, DynComBitmapCopy)
                    assert full_copy.width == width
                    assert full_copy.height == height
                    assert full_copy.stride == stride
                    assert full_copy.data == pixels

                    sub_copy = bmp.read_locked_bgra8_copy(1, 1, 2, 1)
                    assert sub_copy.width == 2
                    assert sub_copy.height == 1
                    assert sub_copy.stride == 8
                    assert sub_copy.data == pixels[stride + 4 : stride + 12]

                    try:
                        bmp.read_locked_bgra8_copy(0, 0, width + 1, height)
                    except OSError:
                        pass
                    else:
                        raise AssertionError("Out-of-bounds read_locked_bgra8_copy must fail")

            # Also create an empty cached bitmap via create_bitmap.
            with factory.create_bitmap(
                16,
                8,
                GUID_WIC_PIXEL_FORMAT_32BPP_BGRA,
                WICBitmapCreateCacheOption.WICBitmapCacheOnLoad,
            ) as raw_empty:
                with project_as(raw_empty, IWICBitmap) as empty_bmp:
                    assert empty_bmp.get_size() == (16, 8)

        assert get_runtime_diagnostics().com == before

    print("wic-imaging-factory ok")


if __name__ == "__main__":
    main()
