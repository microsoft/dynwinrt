# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""E2E: FileOperation & FileOpenDialog coclass activation and interface methods without modal UI."""

from __future__ import annotations

from _helpers import setup_generated_imports


def main() -> None:
    setup_generated_imports()

    from dynwinrt.com import COINIT_APARTMENTTHREADED, ComApartment
    from com import (
        FILEOPENDIALOGOPTIONS,
        FILEOPERATION_FLAGS,
        FileOpenDialog,
        FileOperation,
        IFileOpenDialog,
        IFileOperation,
        IFileOperation2,
    )

    with ComApartment(COINIT_APARTMENTTHREADED):
        with FileOperation() as op:
            assert op.supports(IFileOperation) is True
            assert op.supports(IFileOperation2) is True
            flags = (
                FILEOPERATION_FLAGS.FOF_NO_UI
                | FILEOPERATION_FLAGS.FOFX_DONTDISPLAYLOCATIONS
            )
            assert int(flags) == 2147485204
            op.set_operation_flags(flags)
            assert op.get_any_operations_aborted() is False

        with FileOpenDialog() as dialog:
            assert dialog.supports(IFileOpenDialog) is True
            original_opts = dialog.get_options()
            updated_opts = original_opts | FILEOPENDIALOGOPTIONS.FOS_NOCHANGEDIR
            dialog.set_options(updated_opts)
            assert dialog.get_options() == updated_opts
            dialog.set_title("dynwinrt Python COM E2E")
            dialog.set_file_name("sample.txt")
            assert dialog.get_file_name() == "sample.txt"
            dialog.set_default_extension("txt")

    print("shell-dialogs ok")


if __name__ == "__main__":
    main()
