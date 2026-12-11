# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""E2E: IDataObject with stock shell32!SHCreateDataObject, FORMATETC, STGMEDIUM, and GetCanonicalFormatEtc."""

from __future__ import annotations

import ctypes
from pathlib import Path
import tempfile
from uuid import UUID

from _helpers import make_capsule, setup_generated_imports

CF_HDROP = 15
DATADIR_GET = 1
DATA_S_SAMEFORMATETC = 0x00040130


def _create_file_data_object(file_path: Path, iid_str: str) -> object:
    shell32 = ctypes.WinDLL("shell32")
    ole32 = ctypes.WinDLL("ole32")

    shell32.SHParseDisplayName.argtypes = [
        ctypes.c_wchar_p,
        ctypes.c_void_p,
        ctypes.POINTER(ctypes.c_void_p),
        ctypes.c_ulong,
        ctypes.POINTER(ctypes.c_ulong),
    ]
    shell32.SHParseDisplayName.restype = ctypes.c_long
    shell32.ILFindLastID.argtypes = [ctypes.c_void_p]
    shell32.ILFindLastID.restype = ctypes.c_void_p
    shell32.ILClone.argtypes = [ctypes.c_void_p]
    shell32.ILClone.restype = ctypes.c_void_p
    shell32.ILRemoveLastID.argtypes = [ctypes.c_void_p]
    shell32.ILRemoveLastID.restype = ctypes.c_int
    shell32.SHCreateDataObject.argtypes = [
        ctypes.c_void_p,
        ctypes.c_uint,
        ctypes.POINTER(ctypes.c_void_p),
        ctypes.c_void_p,
        ctypes.c_char_p,
        ctypes.POINTER(ctypes.c_void_p),
    ]
    shell32.SHCreateDataObject.restype = ctypes.c_long
    ole32.CoTaskMemFree.argtypes = [ctypes.c_void_p]

    pidl_full = ctypes.c_void_p()
    hr = shell32.SHParseDisplayName(str(file_path), None, ctypes.byref(pidl_full), 0, None)
    assert hr == 0, f"SHParseDisplayName failed: 0x{hr & 0xFFFFFFFF:08X}"

    child = None
    parent = None
    try:
        child = shell32.ILClone(shell32.ILFindLastID(pidl_full))
        parent = shell32.ILClone(pidl_full)
        assert child and parent
        assert shell32.ILRemoveLastID(parent) != 0
        apidl = (ctypes.c_void_p * 1)(child)
        raw_ptr = ctypes.c_void_p()
        hr2 = shell32.SHCreateDataObject(
            parent,
            1,
            apidl,
            None,
            UUID(iid_str).bytes_le,
            ctypes.byref(raw_ptr),
        )
        assert hr2 == 0, f"SHCreateDataObject failed: 0x{hr2 & 0xFFFFFFFF:08X}"
        return make_capsule(int(raw_ptr.value or 0), b"shell32.IDataObject")
    finally:
        if child:
            ole32.CoTaskMemFree(child)
        if parent:
            ole32.CoTaskMemFree(parent)
        if pidl_full.value:
            ole32.CoTaskMemFree(pidl_full)


def main() -> None:
    setup_generated_imports()

    from dynwinrt.com import (
        COINIT_APARTMENTTHREADED,
        ComApartment,
        DynComFormatEtc,
        DynComStgMedium,
        from_capsule,
        project_as,
    )
    from com import IDataObject

    with ComApartment(COINIT_APARTMENTTHREADED), tempfile.TemporaryDirectory() as td:
        sample_file = Path(td) / "dynwinrt_data_object.txt"
        sample_file.write_text("payload", encoding="utf-8")

        # Verify caller-constructed DynComStgMedium HGLOBAL round-trip too.
        with DynComStgMedium.hglobal(b"stgmedium-bytes") as local_med:
            assert local_med.tymed == 1
            assert local_med.to_bytes() == b"stgmedium-bytes"

        cap = _create_file_data_object(sample_file, IDataObject.IID.to_string())
        with from_capsule(cap, name="shell32.IDataObject", adopt=True) as raw_obj:
            with project_as(raw_obj, IDataObject) as data_obj:
                with DynComFormatEtc.hglobal(CF_HDROP) as fmt:
                    assert data_obj.query_get_data(fmt) == 0

                    with data_obj.get_data(fmt) as out_med:
                        raw_out = out_med.to_bytes()
                        assert str(sample_file).encode("utf-16-le") in raw_out

                    hr_canon, canon_fmt = data_obj.get_canonical_format_etc(fmt)
                    with canon_fmt:
                        assert hr_canon in (0, DATA_S_SAMEFORMATETC), (
                            f"unexpected GetCanonicalFormatEtc HRESULT: 0x{hr_canon & 0xFFFFFFFF:08X}"
                        )
                        assert canon_fmt.clipboard_format == CF_HDROP

                with data_obj.enum_format_etc(DATADIR_GET) as enum_fmt:
                    assert not enum_fmt.is_null()

    print("data-object ok")


if __name__ == "__main__":
    main()
