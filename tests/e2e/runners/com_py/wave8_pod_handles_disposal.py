# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Wave 8 E2E parity (Python):
- POD named field accessors, live nested/array sub-views, readonly BIND_OPTS.cb_struct, PEP 688 memoryview
- Branded Win32 handles (HWND, HICON, HBITMAP) + transactional adopt_owned_handle
- Deterministic `with` disposal (including DynComDispatchInvokeResult)
"""

from __future__ import annotations

import ctypes
from pathlib import Path
import struct
import sys

from _helpers import setup_generated_imports, test_hwnd

CLSID_SHELL_LINK = "00021401-0000-0000-C000-000000000046"
CLSID_DOM_DOCUMENT_60 = "88d96a05-f192-11d4-a65f-0040963251e5"
IID_NULL = "00000000-0000-0000-0000-000000000000"
SLGP_RAWPATH = 4
DISPATCH_METHOD = 1
THB_ICON = 0x2
THB_TOOLTIP = 0x4
THB_FLAGS = 0x8
PKEY_APP_USER_MODEL_ID_FMTID = "9f4c2855-9f79-4b39-a8d0-e1d42de1d5f3"


def main() -> None:
    setup_generated_imports()

    from dynwinrt import WinGUID
    from dynwinrt.com import (
        CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED,
        ComApartment,
        DynComDispatchInvokeResult,
        DynComDispatchParams,
        DynComOwnedHandle,
        DynComPropVariant,
        DynComVariant,
        HBITMAP,
        HICON,
        HWND,
        project_as,
    )
    from dynwinrt.com.abi import (
        DynComInterface,
        DynComMethodSig,
        DynComType,
        DynComValue,
        co_create_instance,
    )
    from dynwinrt.com.unsafe import DynComRawMemory, adopt_owned_handle
    from com import (
        BIND_OPTS,
        BIND_OPTSArray,
        IDispatch,
        IPropertyStore,
        IShellLinkW,
        ITaskbarList3,
        PROPERTYKEY,
        RECT,
        RECTArray,
        TBPFLAG,
        THUMBBUTTON,
        TaskbarList,
        WIN32_FIND_DATAW,
    )

    with ComApartment(COINIT_APARTMENTTHREADED):
        # ------------------------------------------------------------------
        # 1. POD named field accessors, live array sub-views, readonly BIND_OPTS.cb_struct, PEP 688
        # ------------------------------------------------------------------
        with RECT(left=10, top=20, right=110, bottom=220) as rect:
            assert (rect.left, rect.top, rect.right, rect.bottom) == (10, 20, 110, 220)
            rect.right = 150
            assert rect.right == 150
            assert struct.unpack("<iiii", rect.to_bytes()) == (10, 20, 150, 220)
            assert rect.native_struct.byte_size == 16
        assert rect.is_released is True

        with RECTArray(2) as rects:
            first_view = rects[0]
            first_view.left = 42
            first_view.bottom = 99
            assert rects[0].left == 42
            assert rects[0].bottom == 99
            assert struct.unpack_from("<i", rects.to_bytes(), 0)[0] == 42
            assert struct.unpack_from("<i", rects.to_bytes(), 12)[0] == 99
            assert len(rects.native_array) == 2

            if sys.version_info >= (3, 12):
                with memoryview(rects) as mv:
                    assert rects.active_buffer_exports == 1
                    assert struct.unpack_from("<i", mv, 0)[0] == 42
                    assert struct.unpack_from("<i", mv, 12)[0] == 99
                assert rects.active_buffer_exports == 0
        assert rects.is_released is True

        with BIND_OPTS(grf_flags=1, grf_mode=2, dw_tick_count_deadline=500) as opts:
            assert opts.cb_struct == 16 == opts.byte_size
            assert opts.grf_flags == 1
            assert opts.grf_mode == 2
            assert opts.dw_tick_count_deadline == 500
            try:
                setattr(opts, "cb_struct", 8)
                raise AssertionError("Expected AttributeError when setting readonly cb_struct")
            except AttributeError:
                pass
            try:
                opts.native_struct.set_field("cbStruct", 8)
                raise AssertionError("Expected ValueError for native_struct.set_field('cbStruct', 8)")
            except ValueError:
                pass
            assert opts.cb_struct == 16

            # Cross-layout mismatch must fail closed.
            try:
                RECT.from_native(opts.native_struct)
                raise AssertionError("Expected TypeError for cross-layout RECT.from_native")
            except TypeError:
                pass
        assert opts.is_released is True

        with BIND_OPTSArray(2) as opts_arr:
            assert opts_arr[0].cb_struct == 16
            assert opts_arr[1].cb_struct == 16

        # ------------------------------------------------------------------
        # 2. Live nested POD sub-view (WIN32_FIND_DATAW.ft_creation_time) + IShellLinkW + IPropertyStore
        # ------------------------------------------------------------------
        with co_create_instance(CLSID_SHELL_LINK, IShellLinkW.IID) as raw_link:
            with IShellLinkW.from_value(raw_link) as link:
                link.set_path(sys.executable)

                with WIN32_FIND_DATAW() as fd:
                    # Live nested sub-view writes straight into parent storage.
                    fd.ft_creation_time.dw_low_date_time = 0x12345678
                    fd.ft_creation_time.dw_high_date_time = 0x01D9ABCD
                    assert fd.ft_creation_time.dw_low_date_time == 0x12345678
                    assert fd.ft_creation_time.dw_high_date_time == 0x01D9ABCD

                    actual_path, returned_fd = link.get_path(32768, fd, SLGP_RAWPATH)
                    assert returned_fd is not None
                    with returned_fd:
                        assert actual_path.lower() == sys.executable.lower()
                        assert (
                            returned_fd.c_file_name_text.lower()
                            == Path(sys.executable).name.lower()
                        )

                # Live IPropertyStore round-trip with PROPERTYKEY named fields.
                with PROPERTYKEY(fmtid=PKEY_APP_USER_MODEL_ID_FMTID, pid=5) as pkey:
                    assert pkey.fmtid.to_string().lower() == PKEY_APP_USER_MODEL_ID_FMTID
                    assert pkey.pid == 5
                    with project_as(link, IPropertyStore) as store:
                        with DynComPropVariant.from_str("Microsoft.DynWinRT.Wave8.E2E") as pv_in:
                            store.set_value(pkey, pv_in)
                        with store.get_value(pkey) as pv_out:
                            assert pv_out.to_str() == "Microsoft.DynWinRT.Wave8.E2E"
                        store.commit()

        # ------------------------------------------------------------------
        # 3. Branded Win32 handles (HWND, HICON, HBITMAP) + transactional adopt_owned_handle
        # ------------------------------------------------------------------
        user32 = ctypes.WinDLL("user32", use_last_error=True)
        user32.LoadIconW.argtypes = [ctypes.c_void_p, ctypes.c_void_p]
        user32.LoadIconW.restype = ctypes.c_void_p
        raw_hicon = int(user32.LoadIconW(None, ctypes.c_void_p(32512)) or 0)
        assert raw_hicon != 0

        with test_hwnd() as raw_hwnd:
            hwnd: HWND = HWND(raw_hwnd)
            hicon_app: HICON = HICON(raw_hicon)

            with THUMBBUTTON(
                dw_mask=THB_ICON | THB_TOOLTIP | THB_FLAGS,
                i_id=7,
                h_icon=hicon_app,
                sz_tip_text="Wave8",
                dw_flags=0,
            ) as btn:
                assert btn.h_icon == hicon_app
                assert btn.sz_tip_text == "Wave8"

            with TaskbarList(CLSCTX_INPROC_SERVER) as taskbar:
                with project_as(taskbar, ITaskbarList3) as t3:
                    t3.hr_init()
                    t3.set_progress_state(hwnd, TBPFLAG.TBPF_NORMAL)
                    t3.set_overlay_icon(hwnd, hicon_app, "Wave8")
                    with RECT(left=0, top=0, right=32, bottom=32) as clip:
                        t3.set_thumbnail_clip(hwnd, clip)
                    t3.set_thumbnail_clip(hwnd, None)
                    t3.set_progress_state(hwnd, TBPFLAG.TBPF_NOPROGRESS)

        # Live GDI HBITMAP adopted via transactional adopt_owned_handle + deterministic `with` cleanup.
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
        gdi32.DeleteObject.restype = ctypes.c_int

        raw_hbmp = int(gdi32.CreateBitmap(2, 2, 1, 32, None) or 0)
        assert raw_hbmp != 0
        hbmp: HBITMAP = HBITMAP(raw_hbmp)
        adopted = False
        try:
            bmp_info = ctypes.create_string_buffer(64)
            assert gdi32.GetObjectW(ctypes.c_void_p(hbmp), 64, bmp_info) > 0
            owned_hbmp: DynComOwnedHandle[HBITMAP] = adopt_owned_handle(hbmp, "DeleteObject")
            adopted = True
            with owned_hbmp:
                assert owned_hbmp.value == hbmp
                assert owned_hbmp.is_released is False
            assert owned_hbmp.is_released is True
            assert gdi32.GetObjectW(ctypes.c_void_p(hbmp), 64, bmp_info) == 0
        finally:
            if not adopted:
                gdi32.DeleteObject(ctypes.c_void_p(hbmp))

        # ------------------------------------------------------------------
        # 4. Deterministic `with` disposal of DynComDispatchInvokeResult & DynComRawMemory
        # ------------------------------------------------------------------
        dispatch_sig = (
            DynComMethodSig()
            .add_in(DynComType.i32())
            .add_in(DynComType.refiid())
            .add_in(DynComType.u32())
            .add_in(DynComType.u16())
            .add_in(DynComType.dispatch_params())
            .add_optional_out(DynComType.variant())
            .add_optional_out(DynComType.excep_info())
            .add_optional_out(DynComType.u32())
            .capture_dispatch_invoke_hresult()
        )
        dispatch_iface = DynComInterface.register_iunknown(
            "Windows.Win32.System.Com.IDispatch",
            IDispatch.IID,
        ).add_method_at(6, "Invoke", dispatch_sig)

        with co_create_instance(CLSID_DOM_DOCUMENT_60, IDispatch.IID) as raw_doc:
            with IDispatch.from_value(raw_doc) as doc:
                (dispid_load_xml,) = doc.get_ids_of_names(IID_NULL, ["loadXML"], 0)
            iid_null = WinGUID.parse(IID_NULL)
            with (
                DynComVariant.from_bstr("<root><w8>ok</w8></root>") as xml_arg,
                DynComDispatchParams([xml_arg]) as params,
            ):
                inv_result = dispatch_iface.method(6).invoke_dispatch(
                    raw_doc,
                    [
                        DynComValue.from_i32(dispid_load_xml),
                        DynComValue.from_refiid(iid_null),
                        DynComValue.from_u32(0),
                        DynComValue.from_u16(DISPATCH_METHOD),
                        DynComValue.from_dispatch_params(params),
                        DynComValue.from_bool(True),
                        DynComValue.from_bool(True),
                        DynComValue.from_bool(True),
                    ],
                )
                with inv_result:
                    assert isinstance(inv_result, DynComDispatchInvokeResult)
                    assert inv_result.is_released is False
                    assert inv_result.hresult == 0
                    result_var = inv_result.take_result()
                    assert result_var is not None
                    with result_var:
                        assert result_var.to_bool() is True
                assert inv_result.is_released is True
                try:
                    inv_result.take_result()
                except RuntimeError as exc:
                    assert "released" in str(exc).lower()
                else:
                    raise AssertionError(
                        "Expected RuntimeError reading released DynComDispatchInvokeResult"
                    )

        with DynComRawMemory.allocate(16, 8) as mem:
            mem.write_u32(0, 0xDEADBEEF)
            assert mem.read_u32(0) == 0xDEADBEEF
        assert mem.is_released is True

    print("wave8-pod-handles-disposal ok")


if __name__ == "__main__":
    main()
