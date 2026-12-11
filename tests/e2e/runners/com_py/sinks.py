# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""E2E: Generated COM sinks (`IFileDialogEvents.implement` + `FileOpenDialog.advise/unadvise`,
and multi-interface canonical-`IUnknown` `IDropTarget.implement` + `IFileDialogEvents.implementation`)."""

from __future__ import annotations

from _helpers import setup_generated_imports


def main() -> None:
    setup_generated_imports()

    from dynwinrt.com import (
        COINIT_APARTMENTTHREADED,
        ComApartment,
        DynComNativeStruct,
        DynComSinkHandle,
    )
    from dynwinrt.com.abi import DynComValue
    from com import (
        FDE_OVERWRITE_RESPONSE,
        FDE_SHAREVIOLATION_RESPONSE,
        FileOpenDialog,
        IDropTarget,
        IFileDialogEvents,
        create_pointl,
    )

    with ComApartment(COINIT_APARTMENTTHREADED):
        # 1. Fail closed eagerly on missing handlers and async handlers.
        try:
            IFileDialogEvents.implement({})  # type: ignore[arg-type]
        except TypeError as exc:
            assert "on_file_ok" in str(exc), str(exc)
        else:
            raise AssertionError("Empty handler mapping must fail eagerly")

        async def _async_ok(_pfd: DynComValue) -> int:
            return 0

        try:
            IFileDialogEvents.implement(
                {
                    "on_file_ok": _async_ok,  # type: ignore[typeddict-item]
                    "on_folder_changing": lambda _pfd, _folder: None,
                    "on_folder_change": lambda _pfd: None,
                    "on_selection_change": lambda _pfd: None,
                    "on_share_violation": lambda _pfd, _psi: 0,
                    "on_type_change": lambda _pfd: None,
                    "on_overwrite": lambda _pfd, _psi: 0,
                }
            )
        except TypeError as exc:
            assert "async" in str(exc).lower(), str(exc)
        else:
            raise AssertionError("Async sink handler must fail eagerly")

        # 2. Protocol-object handler + live FileOpenDialog.advise / unadvise.
        calls: list[str] = []

        class DialogEventsHandler:
            def on_file_ok(self, pfd: DynComValue) -> int:
                assert not pfd.is_null()
                calls.append("file_ok")
                return 0

            def on_folder_changing(self, _pfd: DynComValue, _folder: DynComValue) -> None:
                return None

            def on_folder_change(self, _pfd: DynComValue) -> None:
                return None

            def on_selection_change(self, pfd: DynComValue) -> None:
                assert not pfd.is_null()
                calls.append("selection_change")

            def on_share_violation(
                self, _pfd: DynComValue, _psi: DynComValue
            ) -> FDE_SHAREVIOLATION_RESPONSE:
                return FDE_SHAREVIOLATION_RESPONSE.FDESVR_DEFAULT

            def on_type_change(self, _pfd: DynComValue) -> None:
                return None

            def on_overwrite(
                self, _pfd: DynComValue, _psi: DynComValue
            ) -> FDE_OVERWRITE_RESPONSE:
                return FDE_OVERWRITE_RESPONSE.FDEOR_DEFAULT

        with FileOpenDialog() as dialog:
            with IFileDialogEvents.implement(DialogEventsHandler()) as events:
                sink_handle = events.sink_handle
                assert isinstance(sink_handle, DynComSinkHandle)
                assert not sink_handle.is_disconnected

                events.on_file_ok(dialog)
                events.on_selection_change(dialog)
                assert calls == ["file_ok", "selection_change"]

                cookie = dialog.advise(events)
                dialog.unadvise(cookie)

            assert sink_handle.is_disconnected

            # 3. Multi-interface canonical-IUnknown composition:
            #    IDropTarget.implement(dict_handlers, IFileDialogEvents.implementation(...)).
            drop_calls: list[str] = []

            def _drag_enter(
                data_obj: DynComValue,
                key_state: int,
                point: DynComNativeStruct,
                effect: int,
            ) -> int:
                assert not data_obj.is_null() or data_obj.is_null()
                assert isinstance(key_state, int)
                assert point.byte_size == 8
                return effect

            def _drag_over(
                key_state: int,
                point: DynComNativeStruct,
                effect: int,
            ) -> int:
                assert key_state == 8
                assert point.get_field("x") == 10
                assert point.get_field("y") == 20
                assert effect == 2
                drop_calls.append("over")
                return 3

            def _drag_leave() -> None:
                drop_calls.append("leave")

            def _drop(
                data_obj: DynComValue,
                key_state: int,
                point: DynComNativeStruct,
                effect: int,
            ) -> int:
                _ = (data_obj, key_state, point)
                return effect

            secondary = IFileDialogEvents.implementation(
                {
                    "on_file_ok": lambda _pfd: (drop_calls.append("secondary_file_ok"), 0)[1],
                    "on_folder_changing": lambda _pfd, _folder: None,
                    "on_folder_change": lambda _pfd: None,
                    "on_selection_change": lambda _pfd: None,
                    "on_share_violation": lambda _pfd, _psi: 0,
                    "on_type_change": lambda _pfd: None,
                    "on_overwrite": lambda _pfd, _psi: 0,
                }
            )
            with IDropTarget.implement(
                {
                    "drag_enter": _drag_enter,
                    "drag_over": _drag_over,
                    "drag_leave": _drag_leave,
                    "drop": _drop,
                },
                secondary,
            ) as target:
                with target.as_interface(IFileDialogEvents) as ev_view:
                    with create_pointl() as pt:
                        pt.set_field("x", 10)
                        pt.set_field("y", 20)
                        assert int(target.drag_over(8, pt, 2)) == 3
                    target.drag_leave()
                    ev_view.on_file_ok(dialog)
                    cookie2 = dialog.advise(ev_view)
                    dialog.unadvise(cookie2)

            assert drop_calls == ["over", "leave", "secondary_file_ok"]

    print("sinks ok")


if __name__ == "__main__":
    main()
