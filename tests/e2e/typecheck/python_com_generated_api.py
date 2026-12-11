# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Strict mypy + pyright consumer verification for generated Python Classic COM bindings."""

from __future__ import annotations

from typing import assert_type

from dynwinrt import DynWinRTValue, WinGUID
from dynwinrt.com import (
    CLSCTX_INPROC_SERVER,
    DynComAllocation,
    DynComDispatchParams,
    DynComFormatEtc,
    DynComPropVariant,
    DynComStatStg,
    DynComStgMedium,
    DynComVariant,
    from_capsule,
    project_as,
    to_capsule,
)
from dynwinrt.com.unsafe import DynComValue
from com import (
    FILEOPENDIALOGOPTIONS,
    FILEOPERATION_FLAGS,
    FileOpenDialog,
    FileOperation,
    IClassFactory,
    ICreateErrorInfo,
    IDataObject,
    IDataTransferManagerInterop,
    IDispatch,
    IEnumString,
    IErrorInfo,
    IFileOpenDialog,
    IFileOperation2,
    IInitializeWithWindow,
    IMalloc,
    IPersistFile,
    IPropertyStore,
    ISequentialStream,
    IShellLinkW,
    IStream,
    ISystemMediaTransportControlsInterop,
    ITaskbarList3,
    ITaskbarList4,
    IWICBitmap,
    IWICImagingFactory,
    SHOW_WINDOW_CMD,
    STREAM_SEEK,
    TBPFLAG,
    TaskbarList,
    WICBitmapCreateCacheOption,
    create_propertykey,
    create_rect,
    create_thumbbutton_array,
    create_win32_find_dataw,
)


def check_taskbar_and_dialogs(hwnd: int) -> None:
    with TaskbarList(CLSCTX_INPROC_SERVER) as tb:
        assert_type(tb.supports(ITaskbarList3), bool)
        assert_type(tb.try_as(ITaskbarList4), ITaskbarList4 | None)
        with tb.as_interface(ITaskbarList3) as t3:
            t3.hr_init()
            t3.set_progress_state(hwnd, TBPFLAG.TBPF_NORMAL | TBPFLAG.TBPF_PAUSED)
            t3.set_progress_value(hwnd, 30, 100)
            t3.mark_fullscreen_window(hwnd, False)
            t3.set_thumbnail_tooltip(hwnd, "tip")
            with create_rect() as rect:
                t3.set_thumbnail_clip(hwnd, rect)
            t3.set_thumbnail_clip(hwnd, None)
            with create_thumbbutton_array(2) as buttons:
                t3.thumb_bar_add_buttons(hwnd, buttons)
                t3.thumb_bar_update_buttons(hwnd, buttons)
        cap = to_capsule(tb, name="test.com")
        raw = from_capsule(cap, iid=ITaskbarList3.IID, name="test.com", adopt=False)
        raw.release()

    with FileOperation() as op:
        assert_type(op.as_interface(IFileOperation2), IFileOperation2)
        op.set_operation_flags(
            FILEOPERATION_FLAGS.FOF_NO_UI
            | FILEOPERATION_FLAGS.FOFX_DONTDISPLAYLOCATIONS
        )
        assert_type(op.get_any_operations_aborted(), bool)

    with FileOpenDialog() as dlg:
        assert_type(dlg.as_interface(IFileOpenDialog), IFileOpenDialog)
        opts: FILEOPENDIALOGOPTIONS = dlg.get_options()
        dlg.set_options(opts | FILEOPENDIALOGOPTIONS.FOS_NOCHANGEDIR)
        dlg.set_title("title")
        dlg.set_file_name("file.txt")
        assert_type(dlg.get_file_name(), str)


def check_shell_store_stream_data(
    raw: DynComValue,
    store: IPropertyStore,
    stream: IStream,
    data_obj: IDataObject,
) -> None:
    with IShellLinkW.from_value(raw) as link:
        link.set_description("desc")
        assert_type(link.get_description(), str)
        link.set_show_cmd(SHOW_WINDOW_CMD.SW_SHOWMAXIMIZED)
        assert_type(link.get_show_cmd(), SHOW_WINDOW_CMD)
        with create_win32_find_dataw() as fd:
            got_path, out_fd = link.get_path(260, fd, 0)
            assert_type(got_path, str)
            if out_fd is not None:
                out_fd.release()
        _, null_fd = link.get_path(260, None, 0)
        _ = null_fd
        with project_as(link, IPersistFile) as pf:
            assert_type(pf.get_class_id(), WinGUID)
            assert_type(pf.is_dirty(), int)
            hr_cur, cur_file = pf.get_cur_file()
            assert_type(hr_cur, int)
            assert_type(cur_file, str)

    with create_propertykey() as key, DynComPropVariant.from_str("v") as pv:
        store.set_value(key, pv)
        assert_type(store.get_value(key), DynComPropVariant)
        assert_type(store.get_count(), int)
        store.commit()

    hr_w, written = stream.write(b"abc")
    assert_type(hr_w, int)
    assert_type(written, int)
    assert_type(stream.seek(0, STREAM_SEEK.STREAM_SEEK_SET), int)
    hr_r, payload = stream.read(16)
    assert_type(hr_r, int)
    assert_type(payload, bytes)
    assert_type(stream.stat(1), DynComStatStg)
    with project_as(stream, ISequentialStream) as seq:
        _, _ = seq.read(4)

    with DynComFormatEtc.hglobal(13) as fmt, DynComStgMedium.hglobal(b"a\0") as med:
        data_obj.set_data(fmt, med)
        assert_type(data_obj.query_get_data(fmt), int)
        assert_type(data_obj.get_data(fmt), DynComStgMedium)
        hr_c, canon_fmt = data_obj.get_canonical_format_etc(fmt)
        assert_type(hr_c, int)
        assert_type(canon_fmt, DynComFormatEtc)


def check_dispatch_wic_infra_interop(
    dispatch: IDispatch,
    factory: IWICImagingFactory,
    malloc: IMalloc,
    cf: IClassFactory,
    cei: ICreateErrorInfo,
    ei: IErrorInfo,
    enum_str: IEnumString,
    init_win: IInitializeWithWindow,
    hwnd: int,
) -> None:
    ids: list[int] = dispatch.get_ids_of_names(
        "00000000-0000-0000-0000-000000000000", ["loadXML"], 0
    )
    with DynComDispatchParams([]) as params:
        inv_res: DynComVariant | None = dispatch.invoke(
            ids[0],
            "00000000-0000-0000-0000-000000000000",
            0,
            2,
            params,
            result=True,
            excep_info=True,
            arg_err=True,
        )
        _ = inv_res

    with factory.create_bitmap(
        8,
        4,
        "6fddc324-4e03-4bfe-b185-3d77768dc90f",
        WICBitmapCreateCacheOption.WICBitmapCacheOnLoad,
    ) as raw_bmp:
        with project_as(raw_bmp, IWICBitmap) as bmp:
            w, h = bmp.get_size()
            assert_type(w, int)
            assert_type(h, int)
            assert_type(bmp.get_pixel_format(), WinGUID)
            assert_type(bmp.copy_pixels(None, 32, 128), bytes)

    alloc: DynComAllocation | None = malloc.alloc(64)
    if alloc is not None:
        assert_type(malloc.get_size(alloc), int)
        assert_type(malloc.did_alloc(alloc), int)
        grown = malloc.realloc(alloc, 128)
        malloc.free(grown)
    malloc.heap_minimize()

    assert_type(cf.create_instance(None, IShellLinkW.IID), DynComValue)
    cf.lock_server(True)

    cei.set_source("src")
    cei.set_description("desc")
    assert_type(ei.get_guid(), WinGUID)
    assert_type(ei.get_source(), str)
    assert_type(enum_str.next(4), list[str])

    init_win.initialize(hwnd)
    with IDataTransferManagerInterop.create() as dtm:
        assert_type(dtm.get_for_window(hwnd), DynWinRTValue)
    with ISystemMediaTransportControlsInterop.create() as smtc:
        assert_type(smtc.get_for_window(hwnd), DynWinRTValue)
