# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""E2E: IDataObject with stock shell32!SHCreateDataObject, FORMATETC, STGMEDIUM, and GetCanonicalFormatEtc."""

from __future__ import annotations

import ctypes
import os
from pathlib import Path
import struct
from uuid import UUID

from _helpers import make_capsule, setup_generated_imports, temp_directory

CLSID_STD_OLE_LINK = "00000300-0000-0000-c000-000000000046"
CLSID_WIC_IMAGING_FACTORY = "cacaf262-9370-4615-a13b-9f5539da4c0a"
OLE_E_NOTRUNNING = 0x80040005
GENERIC_READ = 0x80000000
CF_HDROP = 15
DATADIR_GET = 1
DATA_S_SAMEFORMATETC = 0x00040130
_DROPFILES_FMT = "<IiiII"


def _parse_hdrop_files(hdrop_bytes: bytes) -> list[str]:
    """Decode the double-NUL-terminated file list from a CF_HDROP DROPFILES buffer."""
    header_size = struct.calcsize(_DROPFILES_FMT)
    assert len(hdrop_bytes) >= header_size, (
        f"CF_HDROP buffer too small for DROPFILES header: {len(hdrop_bytes)}"
    )
    p_files, _pt_x, _pt_y, _f_nc, f_wide = struct.unpack_from(_DROPFILES_FMT, hdrop_bytes, 0)
    assert header_size <= p_files <= len(hdrop_bytes), (
        f"Invalid DROPFILES.pFiles offset {p_files} for {len(hdrop_bytes)}-byte buffer"
    )
    payload = hdrop_bytes[p_files:]
    files: list[str] = []
    if f_wide != 0:
        offset = 0
        limit = len(payload) - (len(payload) % 2)
        while offset < limit:
            end = offset
            while end < limit and payload[end : end + 2] != b"\x00\x00":
                end += 2
            if end == offset:
                break
            files.append(payload[offset:end].decode("utf-16-le"))
            offset = end + 2
    else:
        offset = 0
        while offset < len(payload):
            end = payload.find(b"\x00", offset)
            if end == -1:
                end = len(payload)
            if end == offset:
                break
            files.append(payload[offset:end].decode("mbcs"))
            offset = end + 1
    return files


def _noncanonical_path_spelling(file_path: Path) -> str:
    """Return an alternate valid spelling (8.3 short path or swapped drive case) to exercise canonicalization."""
    kernel32 = ctypes.WinDLL("kernel32")
    kernel32.GetShortPathNameW.argtypes = [ctypes.c_wchar_p, ctypes.c_wchar_p, ctypes.c_uint]
    kernel32.GetShortPathNameW.restype = ctypes.c_uint
    raw = str(file_path)
    buf = ctypes.create_unicode_buffer(len(raw) + 260)
    written = kernel32.GetShortPathNameW(raw, buf, len(buf))
    if 0 < written < len(buf) and buf.value != raw:
        return buf.value
    if len(raw) >= 2 and raw[1] == ":" and raw[0].isalpha():
        return raw[0].swapcase() + raw[1:]
    return raw


def _create_file_data_object(file_path: str | Path, iid_str: str) -> object:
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
    from dynwinrt.com.abi import co_create_instance
    from com import IDataObject, IStream, IWICImagingFactory, IWICStream

    def check_disconnected(data: IDataObject, fmt: DynComFormatEtc, medium: DynComStgMedium) -> None:
        # No linked source or clipboard: both calls must fail without consuming the medium.
        for call in (lambda: data.set_data(fmt, medium), lambda: data.get_data(fmt)):
            try:
                call()
            except OSError as exc:
                assert exc.winerror is not None and exc.winerror & 0xFFFFFFFF == OLE_E_NOTRUNNING, exc
            else:
                raise AssertionError("Expected OLE_E_NOTRUNNING on an unbound OLE link")

    with ComApartment(COINIT_APARTMENTTHREADED), temp_directory() as td:
        sample_file = td / "dynwinrt_data_object.txt"
        sample_file.write_text("payload", encoding="utf-8")

        # Verify caller-constructed DynComStgMedium HGLOBAL round-trip too.
        with DynComStgMedium.hglobal(b"stgmedium-bytes") as local_med:
            assert local_med.tymed == 1
            assert local_med.to_bytes() == b"stgmedium-bytes"

        # Pass an alternate spelling (8.3 short path or swapped drive case) so we
        # also prove CF_HDROP parsing handles Shell path canonicalization cleanly.
        alt_spelling = _noncanonical_path_spelling(sample_file)
        cap = _create_file_data_object(alt_spelling, IDataObject.IID.to_string())
        with from_capsule(cap, name="shell32.IDataObject", adopt=True) as raw_obj:
            with project_as(raw_obj, IDataObject) as data_obj:
                with DynComFormatEtc.hglobal(CF_HDROP) as fmt:
                    assert data_obj.query_get_data(fmt) == 0

                    with data_obj.get_data(fmt) as out_med:
                        raw_out = out_med.to_bytes()
                        files = _parse_hdrop_files(raw_out)
                        assert len(files) == 1, f"expected 1 CF_HDROP file, got {files!r}"
                        assert os.path.samefile(files[0], sample_file), (
                            f"CF_HDROP entry {files[0]!r} does not match {sample_file!r}"
                        )

                    hr_canon, canon_fmt = data_obj.get_canonical_format_etc(fmt)
                    with canon_fmt:
                        assert hr_canon in (0, DATA_S_SAMEFORMATETC), (
                            f"unexpected GetCanonicalFormatEtc HRESULT: 0x{hr_canon & 0xFFFFFFFF:08X}"
                        )
                        assert canon_fmt.clipboard_format == CF_HDROP

                with data_obj.enum_format_etc(DATADIR_GET) as enum_fmt:
                    assert not enum_fmt.is_null()

        path = td / "medium-東京.bin"
        payload = b"dynwinrt WIC stream"
        path.write_bytes(payload)
        with (
            co_create_instance(CLSID_STD_OLE_LINK, IDataObject.IID) as raw_data,
            project_as(raw_data, IDataObject) as data,
            co_create_instance(CLSID_WIC_IMAGING_FACTORY, IWICImagingFactory.IID) as raw_factory,
            project_as(raw_factory, IWICImagingFactory) as factory,
        ):
            with factory.create_stream() as raw_source, project_as(raw_source, IWICStream) as source:
                source.initialize_from_filename(str(path), GENERIC_READ)
                stream_medium = DynComStgMedium.from_stream(raw_source)
            with stream_medium, DynComFormatEtc.stream(0x204) as fmt_stream:
                assert stream_medium.tymed == 4
                check_disconnected(data, fmt_stream, stream_medium)
                raw_stream = stream_medium.to_stream()
            with raw_stream, project_as(raw_stream, IStream) as stream:
                assert stream.read(len(payload)) == (0, payload)

            with DynComStgMedium.from_owned_file(str(path)) as file_medium, DynComFormatEtc.file(0x202) as fmt_file:
                assert file_medium.tymed == 2
                check_disconnected(data, fmt_file, file_medium)
                assert file_medium.file_path == str(path)
                assert path.read_bytes() == payload
            assert not path.exists()

    print("data-object ok")


if __name__ == "__main__":
    main()
