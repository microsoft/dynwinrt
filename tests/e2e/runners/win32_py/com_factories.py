# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Stock-Windows flat Win32 factories returning owned Classic COM objects."""

from contextlib import ExitStack
import sys
from uuid import uuid4

from _helpers import setup_generated_imports

IID_IBINDCTX = "0000000e-0000-0000-c000-000000000046"
IID_IMONIKER = "0000000f-0000-0000-c000-000000000046"
IID_IMFSAMPLE = "c40a00f2-b93a-4d80-ae8c-5a1c634f58e4"
IID_IMFMEDIATYPE = "44ae0fa8-ea31-4109-8d2e-4cae4997c555"


def main() -> None:
    root = setup_generated_imports()
    sys.path.insert(0, str(root.parent / "com_py"))

    from com import IStream, STREAM_SEEK
    from dynwinrt.com import COINIT_MULTITHREADED, ComApartment, project_as
    from dynwinrt.com.abi import DynComValue
    from win32.windows.win32.media.media_foundation import (
        init_media_foundation,
        mf_create_media_type,
        mf_create_sample,
    )
    from win32.windows.win32.system.com import (
        co_is_handler_connected,
        create_anti_moniker,
        create_bind_ctx,
        create_file_moniker,
        create_item_moniker,
    )
    from win32.windows.win32.ui.shell import (
        sh_create_stream_on_file_ex,
        sh_create_stream_on_file_w,
    )

    def check_interface(value: DynComValue, iid: str) -> None:
        assert isinstance(value, DynComValue)
        assert isinstance(co_is_handler_connected(value), bool)
        with value.query_interface(iid) as queried:
            assert not queried.is_released()

    def check_media_foundation() -> None:
        try:
            mf = init_media_foundation()
        except OSError as exc:
            if exc.winerror not in (-2147024770, -2147024769):  # MOD_NOT_FOUND / PROC_NOT_FOUND
                raise
            print(f"SKIP optional Media Foundation factories: {exc}")
            return
        with ExitStack() as owners:
            try:
                sample = mf_create_sample(mf)
                assert sample.status == 0 and sample.sample is not None
                owners.enter_context(sample.sample)
                media_type = mf_create_media_type(mf)
                assert media_type.status == 0 and media_type.media_type is not None
                owners.enter_context(media_type.media_type)
            finally:
                mf.close()
            assert mf.closed
            check_interface(sample.sample, IID_IMFSAMPLE)
            check_interface(media_type.media_type, IID_IMFMEDIATYPE)
        assert sample.sample.is_released() and media_type.media_type.is_released()

    path = root / f"stream-流-{uuid4().hex}.bin"
    payload = "Flat Win32 → IStream\0Python".encode()
    stgm_share_exclusive = 0x10
    stgm_create_readwrite = 0x1002
    file_attribute_normal = 0x80
    with ComApartment(COINIT_MULTITHREADED):
        try:
            missing = sh_create_stream_on_file_w(str(path), stgm_share_exclusive)
            assert missing.status < 0 and missing.stream is None
            created = sh_create_stream_on_file_ex(
                str(path), stgm_create_readwrite | stgm_share_exclusive, file_attribute_normal, True
            )
            assert created.status == 0 and created.stream is not None
            with created.stream as raw, project_as(raw, IStream) as writer:
                assert isinstance(co_is_handler_connected(raw), bool)
                raw.release()
                assert writer.write(payload) == (0, len(payload))
                assert writer.seek(0, STREAM_SEEK.STREAM_SEEK_SET) == 0
                assert writer.read(len(payload)) == (0, payload)
                with writer.stat(1) as stat:
                    assert stat.size == len(payload)
            assert path.read_bytes() == payload
            opened = sh_create_stream_on_file_w(str(path), stgm_share_exclusive)
            assert opened.status == 0 and opened.stream is not None
            with opened.stream as raw, project_as(raw, IStream) as reader:
                assert reader.read(len(payload)) == (0, payload)
            assert opened.stream.is_released()

            ctx = create_bind_ctx()
            assert ctx.status == 0 and ctx.bind_ctx is not None
            with ctx.bind_ctx as value:
                check_interface(value, IID_IBINDCTX)
            for create in (
                lambda: create_file_moniker(str(path)),
                lambda: create_item_moniker("!", "part"),
                create_anti_moniker,
            ):
                call = create()
                assert call.status == 0 and call.moniker is not None
                with call.moniker as value:
                    check_interface(value, IID_IMONIKER)
        finally:
            path.unlink(missing_ok=True)
        check_media_foundation()
    print("PASS flat Win32 -> Classic COM factories")


if __name__ == "__main__":
    main()
