# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Strict mypy + pyright consumer verification for generated Python Classic COM bindings."""

from __future__ import annotations

import asyncio
from typing import assert_type

from dynwinrt import DynWinRTValue, WinGUID
from dynwinrt.com import (
    CLSCTX_INPROC_SERVER,
    DynComAllocation,
    DynComBitmapCopy,
    DynComCapturePacketCopy,
    DynComDispatch,
    DynComDispatchParams,
    DynComFormatEtc,
    DynComOwnedHandle,
    DynComPropVariant,
    DynComSafeArray,
    DynComSinkHandle,
    DynComStatStg,
    DynComStgMedium,
    DynComVariant,
    HBITMAP,
    HICON,
    HWND,
    co_get_object,
    from_capsule,
    get_error_info,
    get_running_object_table,
    project_as,
    to_capsule,
)
from dynwinrt.com.abi import DynComValue
from dynwinrt.com.unsafe import (
    DynComRawMemory,
    DynComRawOwnedComPointer,
    DynComRawPointer,
)
from com import (
    BIND_OPTS,
    BIND_OPTSArray,
    FDE_OVERWRITE_RESPONSE,
    FDE_SHAREVIOLATION_RESPONSE,
    FILEOPENDIALOGOPTIONS,
    FILEOPERATION_FLAGS,
    FileOpenDialog,
    FileOperation,
    IAudioCaptureClient,
    IAudioClient,
    IAudioEndpointVolume,
    IAudioRenderClient,
    IBindCtx,
    IClassFactory,
    ICreateErrorInfo,
    IDataObject,
    IDataTransferManagerInterop,
    IDispatch,
    IDropTarget,
    IEnumString,
    IErrorInfo,
    IFileDialogEvents,
    IFileDialogEventsHandlers,
    IFileOpenDialog,
    IFileOperation2,
    IInitializeWithWindow,
    IMalloc,
    IMFMediaBuffer,
    IPersistFile,
    IPropertyStore,
    IRegisteredTask,
    ISequentialStream,
    IShellItem2,
    IShellLinkW,
    IStream,
    ISystemMediaTransportControlsInterop,
    ITaskbarList3,
    ITaskbarList4,
    IUIAutomation,
    IUIAutomationAndCondition,
    IUIAutomationCondition,
    IUIAutomationElement,
    IUIAutomationOrCondition,
    IWICBitmap,
    IWICImagingFactory,
    IWICStream,
    IWbemContext,
    POINTL,
    PROPERTYKEY,
    RECT,
    RECTArray,
    SHOW_WINDOW_CMD,
    STREAM_SEEK,
    SYSTEMTIME,
    TBPFLAG,
    THUMBBUTTON,
    TaskbarList,
    WICBitmapCreateCacheOption,
    WICRect,
    WIN32_FIND_DATAW,
    activate_audio_interface_async,
    create_pointl,
    create_propertykey,
    create_rect,
    create_thumbbutton_array,
    create_win32_find_dataw,
)
from com.unsafe import (
    ID3DX11FFTUnsafe,
    IWICBitmapEncoderUnsafe,
    IWICBitmapLockUnsafe,
    InterfaceReplacement,
    UnsafeInterfaceReplacementResult,
)


def check_automation(automation: IUIAutomation, array: DynComSafeArray, handler: DynComValue) -> None:
    with (
        automation.get_root_element() as raw_root,
        project_as(raw_root, IUIAutomationElement) as root,
        automation.create_true_condition() as condition,
        automation.create_and_condition(condition, condition) as combined,
        project_as(combined, IUIAutomationAndCondition) as child_filter,
    ):
        assert_type(root, IUIAutomationElement)
        assert_type(condition, DynComValue)
        automation.add_focus_changed_event_handler(None, handler)
        automation.get_root_element_build_cache(None)  # type: ignore[arg-type]
        assert_type(child_filter.get_children_as_native_array(), list[IUIAutomationCondition])
        child_filter.get_children_as_native_array(2)  # type: ignore[call-arg]
    assert_type(automation.int_safe_array_to_native_array(array), list[int])
    assert_type(automation.safe_array_to_rect_native_array(array), list[RECT])
    automation.int_safe_array_to_native_array([1, 2])  # type: ignore[arg-type]


def check_callee_counts(task: IRegisteredTask, start: SYSTEMTIME, end: SYSTEMTIME, condition: IUIAutomationOrCondition) -> None:
    assert_type(task.get_run_times(start, end, 2), tuple[int, list[SYSTEMTIME]])
    task.get_run_times(start, end)  # type: ignore[call-arg]
    assert_type(condition.get_children_as_native_array(), list[IUIAutomationCondition])


def check_shell_item(raw: DynComValue, key: PROPERTYKEY) -> None:
    with project_as(raw, IShellItem2) as item:
        assert_type(item.get_string(key), str)
        assert_type(item.get_u_int64(key), int)
        assert_type(item.get_property(key), DynComPropVariant)
        item.get_string("System.FileName")  # type: ignore[arg-type]


def check_taskbar_and_dialogs(hwnd: HWND) -> None:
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


def check_variant_outputs(context: IWbemContext) -> None:
    context.set_value("sample", 0, DynComVariant.from_decimal(28, True, 42, 1))
    assert_type(context.get_value("sample", 0), DynComVariant)
    assert_type(context.next(0), tuple[str, DynComVariant])
    assert_type(context.get_value("sample", 0).to_decimal(), tuple[int, bool, int, int])
    assert_type(DynComVariant.from_currency(-10000).to_currency(), int)
    assert_type(DynComVariant.from_date(-2.75).to_date(), float)
    assert_type(DynComVariant.missing().to_error(), int)


def check_dispatch_wic_infra_interop(
    dispatch: IDispatch,
    factory: IWICImagingFactory,
    malloc: IMalloc,
    cf: IClassFactory,
    cei: ICreateErrorInfo,
    ei: IErrorInfo,
    enum_str: IEnumString,
    init_win: IInitializeWithWindow,
    hwnd: HWND,
) -> None:
    with DynComDispatch(dispatch) as dynamic:
        assert_type(dynamic.get_disp_id("xml"), int)
        dynamic.put("async", False)
        assert_type(dynamic.call("loadXML", "<root/>"), DynComVariant | None)
        dynamic.get("Item", [])  # type: ignore[arg-type]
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
    assert_type(get_error_info(), DynComValue | None)
    assert_type(get_running_object_table(), DynComValue)
    assert_type(co_get_object("clsid:00021401-0000-0000-c000-000000000046", IClassFactory.IID), DynComValue)


class _SampleDialogEvents:
    def on_file_ok(self, pfd: DynComValue) -> int | None:
        return 0

    def on_folder_changing(self, pfd: DynComValue, folder: DynComValue) -> int | None:
        return None

    def on_folder_change(self, pfd: DynComValue) -> int | None:
        return None

    def on_selection_change(self, pfd: DynComValue) -> int | None:
        return None

    def on_share_violation(
        self, pfd: DynComValue, psi: DynComValue
    ) -> FDE_SHAREVIOLATION_RESPONSE:
        return FDE_SHAREVIOLATION_RESPONSE.FDESVR_DEFAULT

    def on_type_change(self, pfd: DynComValue) -> int | None:
        return None

    def on_overwrite(
        self, pfd: DynComValue, psi: DynComValue
    ) -> FDE_OVERWRITE_RESPONSE:
        return FDE_OVERWRITE_RESPONSE.FDEOR_DEFAULT


async def check_phase3_sinks_borrowed_and_completion(
    dialog: FileOpenDialog,
    bmp: IWICBitmap,
    render_client: IAudioRenderClient,
    capture_client: IAudioCaptureClient,
    mf_buf: IMFMediaBuffer,
) -> None:
    proto_handlers: IFileDialogEventsHandlers = _SampleDialogEvents()
    with IFileDialogEvents.implement(proto_handlers) as events:
        assert_type(events, IFileDialogEvents)
        assert_type(events.native_value, DynComValue)
        assert_type(events.sink_handle, DynComSinkHandle | None)
        cookie = dialog.advise(events)
        dialog.unadvise(cookie)

    secondary = IFileDialogEvents.implementation(
        {
            "on_file_ok": lambda pfd: 0,
            "on_folder_changing": lambda pfd, folder: None,
            "on_folder_change": lambda pfd: None,
            "on_selection_change": lambda pfd: None,
            "on_share_violation": lambda pfd, psi: 0,
            "on_type_change": lambda pfd: None,
            "on_overwrite": lambda pfd, psi: 0,
        }
    )
    with IDropTarget.implement(
        {
            "drag_enter": lambda data_obj, key_state, pt, effect: effect,
            "drag_over": lambda key_state, pt, effect: effect,
            "drag_leave": lambda: None,
            "drop": lambda data_obj, key_state, pt, effect: effect,
        },
        secondary,
    ) as target:
        assert_type(target.as_interface(IFileDialogEvents), IFileDialogEvents)
        pt: POINTL = create_pointl()
        _eff = target.drag_over(0, pt, 0)
        _ = _eff

    assert_type(bmp.read_locked_bgra8_copy(0, 0, 4, 2), DynComBitmapCopy)
    render_client.write_frames_copy(b"\x00" * 16)
    render_client.write_silence(4)
    assert_type(capture_client.read_packet_copy(), DynComCapturePacketCopy | None)
    assert_type(mf_buf.read_copy(), bytes)
    mf_buf.replace_copy(b"abcd")

    fut_client: asyncio.Future[IAudioClient] = activate_audio_interface_async(
        "dev", IAudioClient
    )
    client: IAudioClient = await fut_client
    fut_vol: asyncio.Future[IAudioEndpointVolume] = activate_audio_interface_async(
        "dev", IAudioEndpointVolume
    )
    vol: IAudioEndpointVolume = await fut_vol
    _ = (client, vol)


def check_wave8_pod_handles_and_unsafe(
    raw_lock: DynComValue,
    raw_encoder: DynComValue,
    raw_stream: DynComValue,
    raw_fft: DynComValue,
    raw_input_uav: DynComValue,
    raw_output_uav: DynComValue,
    bind_ctx: IBindCtx,
    owned_bmp: DynComOwnedHandle[HBITMAP],
) -> None:
    with RECT(left=1, top=2, right=3, bottom=4) as rect:
        assert_type(rect.left, int)
        rect.right = 10
        assert_type(rect.native_struct.byte_size, int)
    with RECTArray(2) as rects:
        assert_type(rects[0], RECT)
    with BIND_OPTS(grf_flags=1) as opts:
        assert_type(opts.cb_struct, int)
        bind_ctx.set_bind_options(opts)
    with BIND_OPTSArray(1) as opts_arr:
        assert_type(opts_arr[0].cb_struct, int)
    with WIN32_FIND_DATAW() as fd:
        assert_type(fd.ft_creation_time.dw_low_date_time, int)
        assert_type(fd.c_file_name_text, str)
    with PROPERTYKEY(fmtid="9f4c2855-9f79-4b39-a8d0-e1d42de1d5f3", pid=5) as pkey:
        assert_type(pkey.pid, int)
    with THUMBBUTTON(h_icon=HICON(0)) as btn:
        assert_type(btn.h_icon, HICON)
    assert_type(owned_bmp.value, HBITMAP)
    with WICRect(x=0, y=0, width=4, height=2) as wic_rect:
        assert_type(wic_rect.width, int)

    # IWICBitmapLock::GetDataPointer returns a lock-owned borrowed pixel pointer.
    with IWICBitmapLockUnsafe.from_value(raw_lock) as lock_unsafe:
        with DynComRawMemory.allocate(4, 4) as cb_mem:
            borrowed = lock_unsafe.get_data_pointer(cb_mem, ownership="borrowed")
            assert_type(borrowed, DynComRawPointer)

    # IWICBitmapEncoderUnsafe metadata-complete outbound methods.
    with (
        IWICBitmapEncoderUnsafe.from_value(raw_encoder) as enc_unsafe,
        IWICStream.from_value(raw_stream) as stream,
    ):
        enc_unsafe.initialize(stream, 2)
        enc_unsafe.commit()

    # ID3DX11FFT::ForwardTransform accepts a caller-supplied ID3D11UnorderedAccessView* in
    # *ppOutputBuffer and leaves the slot unchanged (genuine InOut IFoo** replacement contract).
    with (
        ID3DX11FFTUnsafe.from_value(raw_fft) as fft_unsafe,
        DynComRawOwnedComPointer.add_ref(raw_output_uav) as uav_owner,
    ):
        rep = fft_unsafe.forward_transform(
            raw_input_uav,
            InterfaceReplacement(uav_owner, mode="unchanged"),
        )
        assert_type(rep, UnsafeInterfaceReplacementResult)
        rep.release()
