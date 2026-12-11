# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""E2E: IWICImagingFactory activation, stream creation, and IWICBitmap creation/query."""

from __future__ import annotations

from _helpers import setup_generated_imports

CLSID_WIC_IMAGING_FACTORY = "cacaf262-9370-4615-a13b-9f5539da4c0a"
GUID_WIC_PIXEL_FORMAT_32BPP_BGRA = "6fddc324-4e03-4bfe-b185-3d77768dc90f"


def main() -> None:
    setup_generated_imports()

    from dynwinrt.com import (
        COINIT_APARTMENTTHREADED,
        ComApartment,
        DynComBitmapCopy,
        project_as,
    )
    from dynwinrt.com.abi import co_create_instance
    from com import IWICBitmap, IWICImagingFactory, WICBitmapCreateCacheOption

    with ComApartment(COINIT_APARTMENTTHREADED):
        raw_factory = co_create_instance(
            CLSID_WIC_IMAGING_FACTORY,
            IWICImagingFactory.IID,
        )
        with IWICImagingFactory.from_value(raw_factory) as factory:
            raw_factory.release()

            with factory.create_stream() as wic_stream:
                assert not wic_stream.is_null()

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

    print("wic-imaging-factory ok")


if __name__ == "__main__":
    main()
