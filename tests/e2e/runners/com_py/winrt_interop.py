# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""E2E: WinRT <-> Classic COM interop (IDataTransferManagerInterop, ISystemMediaTransportControlsInterop, IInitializeWithWindow, to_capsule/from_capsule)."""

from __future__ import annotations

from _helpers import setup_generated_imports, test_hwnd


def main() -> None:
    setup_generated_imports(with_winrt=True)

    import dynwinrt
    from dynwinrt.com import (
        COINIT_APARTMENTTHREADED,
        ComApartment,
        from_capsule,
        project_as as com_project_as,
        to_capsule,
    )
    from com import (
        IDataTransferManagerInterop,
        IInitializeWithWindow,
        ISystemMediaTransportControlsInterop,
        ITaskbarList3,
        TaskbarList,
    )
    from com_py_winrt.windows.media import (
        MediaPlaybackStatus,
        SystemMediaTransportControls,
    )
    from com_py_winrt.windows.storage.pickers import FileOpenPicker

    with ComApartment(COINIT_APARTMENTTHREADED), test_hwnd() as hwnd:
        # 1. IDataTransferManagerInterop (IUnknown-rooted +3 WinRT interop)
        with IDataTransferManagerInterop.create() as dtm_interop:
            raw_dtm = dtm_interop.get_for_window(hwnd)
            assert (
                raw_dtm.get_runtime_class_name()
                == "Windows.ApplicationModel.DataTransfer.DataTransferManager"
            )

        # 2. ISystemMediaTransportControlsInterop (IInspectable-rooted +6 WinRT interop)
        #    bridging into a live projected WinRT SystemMediaTransportControls instance.
        with ISystemMediaTransportControlsInterop.create() as smtc_interop:
            raw_smtc = smtc_interop.get_for_window(hwnd)
            assert (
                raw_smtc.get_runtime_class_name()
                == "Windows.Media.SystemMediaTransportControls"
            )
            smtc = dynwinrt.project_as(raw_smtc, SystemMediaTransportControls)
            smtc.is_play_enabled = True
            assert smtc.is_play_enabled is True
            smtc.is_play_enabled = False
            assert smtc.is_play_enabled is False
            smtc.playback_status = MediaPlaybackStatus.Playing
            assert smtc.playback_status == MediaPlaybackStatus.Playing
            updater = smtc.display_updater
            assert updater is not None

        # 3. IInitializeWithWindow via dynwinrt.com.project_as on a live WinRT FileOpenPicker.
        picker = FileOpenPicker()
        with com_project_as(picker, IInitializeWithWindow) as init_win:
            init_win.initialize(hwnd)

        # 4. PyCapsule round-trip (to_capsule / from_capsule) + name mismatch rejection.
        with TaskbarList() as tb:
            cap = to_capsule(tb, name="dynwinrt.e2e.taskbar")
            try:
                from_capsule(cap, name="dynwinrt.e2e.wrong_name", adopt=False)
                raise AssertionError("Expected mismatched capsule name to raise")
            except (TypeError, ValueError):
                pass
            with from_capsule(
                cap,
                iid=ITaskbarList3.IID,
                name="dynwinrt.e2e.taskbar",
                adopt=False,
            ) as borrowed_raw:
                with com_project_as(borrowed_raw, ITaskbarList3) as tb3:
                    tb3.hr_init()

    print("winrt-interop ok")


if __name__ == "__main__":
    main()
