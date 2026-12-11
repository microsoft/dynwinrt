# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""E2E: TaskbarList / ITaskbarList3 coclass activation, QI, nullable RECT, and THUMBBUTTON POD array."""

from __future__ import annotations

from _helpers import setup_generated_imports, test_hwnd


def main() -> None:
    setup_generated_imports()

    from dynwinrt.com import CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, ComApartment
    from com import (
        IShellLinkW,
        ITaskbarList,
        ITaskbarList3,
        ITaskbarList4,
        TBPFLAG,
        TaskbarList,
        create_rect,
        create_thumbbutton_array,
    )

    thb_tooltip = 0x4
    thb_flags = 0x8
    thbf_enabled = 0x0

    with ComApartment(COINIT_APARTMENTTHREADED), test_hwnd() as hwnd:
        with TaskbarList(CLSCTX_INPROC_SERVER) as taskbar:
            assert taskbar.supports(ITaskbarList) is True
            assert taskbar.supports(ITaskbarList3) is True
            assert taskbar.supports(ITaskbarList4) is True
            assert taskbar.supports(IShellLinkW) is False
            assert taskbar.try_as(IShellLinkW) is None

            maybe_v3 = taskbar.try_as(ITaskbarList3)
            assert maybe_v3 is not None
            maybe_v3.release()

            with taskbar.as_interface(ITaskbarList3) as t3:
                t3.hr_init()
                t3.set_progress_state(hwnd, TBPFLAG.TBPF_NORMAL)
                t3.set_progress_value(hwnd, 30, 100)
                t3.set_progress_state(hwnd, TBPFLAG.TBPF_NOPROGRESS)
                t3.mark_fullscreen_window(hwnd, False)
                t3.set_thumbnail_tooltip(hwnd, "dynwinrt Python COM E2E")

                with create_rect() as rect:
                    rect["left"] = 0
                    rect["top"] = 0
                    rect["right"] = 32
                    rect["bottom"] = 32
                    t3.set_thumbnail_clip(hwnd, rect)
                t3.set_thumbnail_clip(hwnd, None)

                with create_thumbbutton_array(2) as buttons:
                    assert len(buttons) == 2
                    for idx, tip in enumerate(("Play", "Pause")):
                        btn = buttons[idx]
                        btn["dwMask"] = thb_tooltip | thb_flags
                        btn["iId"] = 100 + idx
                        btn["dwFlags"] = thbf_enabled
                        btn.write_utf16_field("szTip", tip)
                        buttons[idx] = btn
                        btn.release()
                    check = buttons[0]
                    assert check["iId"] == 100
                    assert check.read_utf16_field("szTip") == "Play"
                    check.release()
                    t3.thumb_bar_add_buttons(hwnd, buttons)
                    t3.thumb_bar_update_buttons(hwnd, buttons)

    print("taskbarlist ok")


if __name__ == "__main__":
    main()
