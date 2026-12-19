# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Stock-Windows flat Win32 factories returning owned Classic COM objects."""

from contextlib import ExitStack
import sys
from unittest import TestCase
from uuid import uuid4

from _helpers import setup_generated_imports

CLSID_SHELL_LINK = "00021401-0000-0000-c000-000000000046"
IID_ISHELLLINKW = "000214f9-0000-0000-c000-000000000046"
IID_IBINDCTX = "0000000e-0000-0000-c000-000000000046"
IID_IMONIKER = "0000000f-0000-0000-c000-000000000046"
IID_IMFSAMPLE = "c40a00f2-b93a-4d80-ae8c-5a1c634f58e4"
IID_IMFMEDIATYPE = "44ae0fa8-ea31-4109-8d2e-4cae4997c555"
D2D1_FACTORY_TYPE_SINGLE_THREADED = 0
DWRITE_FACTORY_TYPE_SHARED = 0


def main() -> None:
    root = setup_generated_imports()
    sys.path.insert(0, str(root.parent / "com_py"))

    from com import IBindCtx, IDWriteFontCollection, IMFSample, IShellItem, IStream, SIGDN, STREAM_SEEK
    from com.unsafe import ID2D1FactoryUnsafe, IDWriteFactoryUnsafe
    from dynwinrt.com import (
        COINIT_APARTMENTTHREADED, ComApartment, DynComSafeArray, DynComVariant, from_winrt, project_as, to_winrt,
    )
    from dynwinrt.com.abi import DynComValue, co_create_instance
    from dynwinrt.com.unsafe import DynComRaw, DynComRawMemory, DynComRawOwnedComPointer, DynComRawPointer
    from dynwinrt.win32 import DynWin32CallError
    from dynwinrt.win32.abi import DynWin32
    from win32.windows.win32.graphics.direct2_d import D2D1_FACTORY_OPTIONS, d2_d1_create_factory
    from win32.windows.win32.graphics.direct_write import d_write_create_factory
    from win32.windows.win32.media.media_foundation import (
        init_media_foundation,
        mf_create_media_type,
        mf_create_sample,
    )
    from win32.windows.win32.media.media_foundation.apis import _bind_MFCreateSample_plan
    from win32.windows.win32.system.com import (
        co_is_handler_connected,
        create_anti_moniker,
        create_bind_ctx,
        create_file_moniker,
        create_item_moniker,
    )
    from win32.windows.win32.ui.shell import (
        i_unknown_set_site,
        sh_create_item_from_parsing_name,
        sh_create_stream_on_file_ex,
        sh_create_stream_on_file_w,
    )
    from win32.windows.win32.ui.shell.apis import _bind_IUnknown_SetSite_plan

    case = TestCase()
    raises = case.assertRaisesRegex

    def check_shell_items(path: str) -> None:
        missing = sh_create_item_from_parsing_name(path + ".missing", None)
        try:
            assert missing.status < 0 and missing.shell_item is None
        finally:
            if missing.shell_item is not None:
                missing.shell_item.release()
        ctx = create_bind_ctx()
        assert ctx.bind_ctx is not None, ctx.status
        with ctx.bind_ctx as value:
            assert ctx.status == 0 and isinstance(value, DynComValue)
            for bind_ctx in (None, value):
                call = sh_create_item_from_parsing_name(path, bind_ctx)
                assert call.shell_item is not None, call.status
                with call.shell_item as raw:
                    assert call.status == 0
                    with project_as(raw, IShellItem) as item:
                        assert item.get_display_name(SIGDN.SIGDN_FILESYSPATH) == path
            check_interface(value, IID_IBINDCTX)  # The input was borrowed.

    def check_graphics_factories() -> None:
        # Only the generated raw companions expose these two factory methods.
        for options in (None, D2D1_FACTORY_OPTIONS(debug_level=0)):
            call = d2_d1_create_factory(D2D1_FACTORY_TYPE_SINGLE_THREADED, options)
            assert call.factory is not None, call.status
            with call.factory as raw:
                assert call.status == 0
                with (
                    ID2D1FactoryUnsafe.from_value(raw) as factory,
                    DynComRawMemory.allocate(4, 4) as x,
                    DynComRawMemory.allocate(4, 4) as y,
                ):
                    factory.get_desktop_dpi(x, y)
                    assert x.read_f32(0) > 0 and y.read_f32(0) > 0

        created = d_write_create_factory(DWRITE_FACTORY_TYPE_SHARED)
        assert created.factory is not None, created.status
        with created.factory as raw:
            assert created.status == 0
            size = DynComRaw.pointer_size()
            with IDWriteFactoryUnsafe.from_value(raw) as write, DynComRawMemory.allocate(size, size) as slot:
                write.get_system_font_collection(slot, 0)
                # A successful GetSystemFontCollection transfers one IDWriteFontCollection reference.
                with (
                    DynComRawOwnedComPointer.assume_transferred(slot.read_pointer(0), IDWriteFontCollection.IID) as owner,
                    owner.into_managed() as collection,
                    project_as(collection, IDWriteFontCollection) as fonts,
                ):
                    assert fonts.get_font_family_count() > 0

    def check_interface(value: DynComValue, iid: str) -> None:
        assert isinstance(value, DynComValue)
        assert isinstance(co_is_handler_connected(value), bool)
        with value.query_interface(iid) as queried:
            assert not queried.is_released()
            assert isinstance(co_is_handler_connected(queried), bool)

    def check_site(sample: DynComValue, media_type: DynComValue) -> None:
        with co_create_instance(CLSID_SHELL_LINK, IID_ISHELLLINKW) as link, create_bind_ctx().bind_ctx as ordinary:
            assert i_unknown_set_site(link, ordinary).status == 0
            for retained in (sample, media_type):
                with raises(ValueError, "subsystem-dependent"):
                    i_unknown_set_site(link, retained)
            iid = "00000000-0000-0000-c000-000000000046"
            borrowed = DynWin32.com_object(sample, iid, False, True)
            with raises(ValueError, "subsystem-dependent"):
                _bind_IUnknown_SetSite_plan().invoke_i32([DynWin32.com_object(link, iid), borrowed])
            assert i_unknown_set_site(link, None).status == 0

    def probe() -> None:
        # Use the generated owned-output contract without opening a new MF context.
        call = _bind_MFCreateSample_plan().invoke([])
        assert DynWin32.to_int(call.return_value) == 0
        DynWin32.to_com_object(call.outputs[0]).release()

    def check_raw_guards(alias: DynComValue, iid: str) -> None:
        guarded = "cannot detach a subsystem-dependent COM reference"
        with raises(ValueError, guarded):
            DynComRawOwnedComPointer.add_ref(alias)
        with raises(ValueError, guarded):
            DynComRawOwnedComPointer.query_interface(alias, iid)
        with raises(ValueError, guarded):
            DynComRawPointer.from_managed_borrowed(alias)

    def check_last_alias(alias: DynComValue, iid: str) -> None:
        with alias:
            probe()
            check_interface(alias, iid)
            check_raw_guards(alias, iid)
        with raises(DynWin32CallError, "Media Foundation subsystem is not initialized"):
            probe()

    def check_receiver(value: DynComValue, sample: DynComValue) -> None:
        with project_as(value, IBindCtx) as ctx:
            with raises(ValueError, "receiver without subsystem retention"):
                ctx.register_object_param("k", sample)

    def check_sample_attribute() -> None:
        key = str(uuid4())
        with ExitStack() as owners:
            with init_media_foundation() as mf:
                a = owners.enter_context(mf_create_sample(mf).sample)
                projection = owners.enter_context(project_as(a, IMFSample))
                with mf_create_sample(mf).sample as b:
                    with create_bind_ctx().bind_ctx as raw:
                        check_receiver(raw, b)
                    projection.set_unknown(key, b)
                alias = projection.get_unknown(key, IID_IMFSAMPLE)
                projection.delete_item(key)
        check_last_alias(alias, IID_IMFSAMPLE)

    def check_bind_ctx_attribute() -> None:
        key = str(uuid4())
        with init_media_foundation() as mf, mf_create_sample(mf).sample as a, project_as(a, IMFSample) as projection:
            with mf_create_sample(mf).sample as b, create_bind_ctx().bind_ctx as c:
                projection.set_unknown(key, c)
                with projection.get_unknown(key, IID_IBINDCTX) as alias:
                    projection.delete_item(key)
                    queried = alias.query_interface(IID_IBINDCTX)
                    for value in (alias, queried):
                        check_receiver(value, b)
                        check_raw_guards(value, IID_IBINDCTX)
        check_last_alias(queried, IID_IBINDCTX)

    def check_mixed_array() -> None:
        with init_media_foundation() as mf, mf_create_sample(mf).sample as b, create_bind_ctx().bind_ctx as c:
            with DynComSafeArray.from_unknown([c, b]) as array:
                ordinary, retained = array.to_interfaces()
        with ordinary:
            check_receiver(ordinary, retained)
            DynComRawOwnedComPointer.add_ref(ordinary).release()
            # MF must shut down while the ordinary element is still live.
            check_last_alias(retained, IID_IMFSAMPLE)
            check_interface(ordinary, IID_IBINDCTX)

    def nested_variant(value: DynComValue) -> DynComVariant:
        with DynComVariant.from_unknown(value) as item, DynComSafeArray.from_variant([item]) as array:
            return DynComVariant.from_safe_array(array)

    def nested_interface(variant: DynComVariant) -> DynComValue:
        with variant.to_safe_array() as array, array.to_variants()[0] as item:
            alias = item.to_interface()
            assert alias is not None
            return alias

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
            check_site(sample.sample, media_type.media_type)
        assert sample.sample.is_released() and media_type.media_type.is_released()
        check_sample_attribute()
        check_bind_ctx_attribute()
        check_mixed_array()
        for create, iid in (
            (lambda ctx: mf_create_sample(ctx).sample, IID_IMFSAMPLE),
            (lambda ctx: mf_create_media_type(ctx).media_type, IID_IMFMEDIATYPE),
        ):
            with init_media_foundation() as ctx, create(ctx) as source:
                bridge = to_winrt(source)
            try:
                probe()
                alias = from_winrt(bridge)
            finally:
                bridge.release()
            check_last_alias(alias, iid)
            for wrap, extract in (
                (DynComVariant.from_unknown, lambda variant: variant.to_interface()),
                (lambda value: DynComSafeArray.from_unknown([value]), lambda array: array.to_interfaces()[0]),
                (nested_variant, nested_interface),
            ):
                with ExitStack() as owners:
                    with init_media_foundation() as ctx, create(ctx) as source:
                        container = owners.enter_context(wrap(source))
                    probe()
                    alias = extract(container)
                check_last_alias(alias, iid)

    path = root / f"stream-流-{uuid4().hex}.bin"
    payload = "Flat Win32 → IStream\0Python".encode()
    stgm_share_exclusive = 0x10
    stgm_create_readwrite = 0x1002
    file_attribute_normal = 0x80
    for create in (
        lambda: sh_create_item_from_parsing_name(str(path), None),
        lambda: d2_d1_create_factory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None),
        lambda: d_write_create_factory(DWRITE_FACTORY_TYPE_SHARED),
    ):
        with case.assertRaises(OSError) as error:
            create()
        assert error.exception.winerror == -2147221008  # CO_E_NOTINITIALIZED
    with ComApartment(COINIT_APARTMENTTHREADED):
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
            check_shell_items(str(path))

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
        check_graphics_factories()
        check_media_foundation()
    print("PASS flat Win32 -> Classic COM factories")


if __name__ == "__main__":
    main()
