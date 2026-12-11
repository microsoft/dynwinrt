# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""E2E: IShellLinkW + IPersistFile + WIN32_FIND_DATAW round-trip temp .lnk creation and load."""

from __future__ import annotations

from pathlib import Path

from _helpers import setup_generated_imports, temp_directory

CLSID_SHELL_LINK = "00021401-0000-0000-C000-000000000046"


def main() -> None:
    setup_generated_imports()

    from dynwinrt.com import COINIT_APARTMENTTHREADED, ComApartment, project_as
    from dynwinrt.com.unsafe import co_create_instance
    from com import (
        IPersistFile,
        IShellLinkW,
        SHOW_WINDOW_CMD,
        create_win32_find_dataw,
    )

    with ComApartment(COINIT_APARTMENTTHREADED), temp_directory() as td_path:
        td = str(td_path)
        target = td_path / "target_doc.txt"
        payload = b"dynwinrt python classic com shell link payload"
        target.write_bytes(payload)
        lnk_path = td_path / "roundtrip.lnk"

        raw = co_create_instance(CLSID_SHELL_LINK, IShellLinkW.IID)
        with IShellLinkW.from_value(raw) as link:
            raw.release()

            link.set_path(str(target))
            link.set_description("DynWinRT Python COM Shortcut")
            link.set_arguments("--mode=verify")
            link.set_working_directory(td)
            link.set_hotkey(0x0241)
            link.set_show_cmd(SHOW_WINDOW_CMD.SW_SHOWMAXIMIZED)

            assert link.get_description() == "DynWinRT Python COM Shortcut"
            assert link.get_arguments() == "--mode=verify"
            assert Path(link.get_working_directory()).resolve() == Path(td).resolve()
            assert link.get_hotkey() == 0x0241
            assert link.get_show_cmd() == SHOW_WINDOW_CMD.SW_SHOWMAXIMIZED

            with create_win32_find_dataw() as find_data:
                assert find_data.byte_size == 592
                got_path, out_fd = link.get_path(260, find_data, 0)
                assert Path(got_path).resolve() == target.resolve()
                assert out_fd is not None
                assert out_fd.byte_size == 592
                assert out_fd["nFileSizeLow"] == len(payload)
                assert out_fd.read_utf16_field("cFileName").lower() == target.name.lower()
                out_fd.release()

            # Nullable WIN32_FIND_DATAW* must pass real native NULL and return None.
            got_path_null, out_fd_null = link.get_path(260, None, 0)
            assert Path(got_path_null).resolve() == target.resolve()
            assert out_fd_null is None

            with project_as(link, IPersistFile) as persist:
                assert persist.get_class_id().to_string().upper() == CLSID_SHELL_LINK
                persist.save(str(lnk_path), True)
                assert lnk_path.is_file()
                assert persist.is_dirty() == 1  # S_FALSE: clean after save
                hr_cur, cur_file = persist.get_cur_file()
                assert hr_cur == 0
                assert Path(cur_file).resolve() == lnk_path.resolve()

        # Reload into a brand-new IShellLinkW instance via IPersistFile.load().
        raw2 = co_create_instance(CLSID_SHELL_LINK, IShellLinkW.IID)
        with IShellLinkW.from_value(raw2) as reloaded:
            raw2.release()
            with project_as(reloaded, IPersistFile) as persist2:
                persist2.load(str(lnk_path), 0)
            assert reloaded.get_description() == "DynWinRT Python COM Shortcut"
            assert reloaded.get_arguments() == "--mode=verify"
            assert reloaded.get_hotkey() == 0x0241
            assert reloaded.get_show_cmd() == SHOW_WINDOW_CMD.SW_SHOWMAXIMIZED
            loaded_path, _ = reloaded.get_path(260, None, 0)
            assert Path(loaded_path).resolve() == target.resolve()

    print("shell-link-persist ok")


if __name__ == "__main__":
    main()
