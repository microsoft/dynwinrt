# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""E2E: ISequentialStream / IStream write, seek, read, set_size, clone, and Stat -> DynComStatStg."""

from __future__ import annotations

import ctypes

from _helpers import make_capsule, setup_generated_imports


def _create_stream_on_hglobal() -> object:
    ole32 = ctypes.WinDLL("ole32")
    ole32.CreateStreamOnHGlobal.argtypes = [
        ctypes.c_void_p,
        ctypes.c_int,
        ctypes.POINTER(ctypes.c_void_p),
    ]
    ole32.CreateStreamOnHGlobal.restype = ctypes.c_long
    raw_stm = ctypes.c_void_p()
    hr = ole32.CreateStreamOnHGlobal(None, 1, ctypes.byref(raw_stm))
    assert hr == 0, f"CreateStreamOnHGlobal failed: 0x{hr & 0xFFFFFFFF:08X}"
    return make_capsule(int(raw_stm.value or 0), b"ole32.IStream")


def main() -> None:
    setup_generated_imports()

    from dynwinrt.com import (
        COINIT_APARTMENTTHREADED,
        ComApartment,
        DynComStatStg,
        from_capsule,
        project_as,
    )
    from com import ISequentialStream, IStream, STREAM_SEEK

    statflag_noname = 1
    payload = b"dynwinrt python IStream + DynComStatStg roundtrip!"

    with ComApartment(COINIT_APARTMENTTHREADED):
        cap = _create_stream_on_hglobal()
        with from_capsule(cap, name="ole32.IStream", adopt=True) as raw_stm:
            with project_as(raw_stm, IStream) as stream:
                hr_w, written = stream.write(payload)
                assert hr_w == 0
                assert written == len(payload)

                # Stat -> DynComStatStg
                with stream.stat(statflag_noname) as stat:
                    assert isinstance(stat, DynComStatStg)
                    assert stat.name is None
                    assert stat.storage_type == 2  # STGTY_STREAM
                    assert stat.size == len(payload)

                # Seek back to start and read via IStream
                pos = stream.seek(0, STREAM_SEEK.STREAM_SEEK_SET)
                assert pos == 0
                hr_r, data = stream.read(len(payload))
                assert hr_r == 0
                assert data == payload

                # Read past EOF returns semantic S_FALSE (1) with empty bytes.
                hr_eof, eof_data = stream.read(16)
                assert hr_eof in (0, 1)
                assert eof_data == b""

                # Project as base ISequentialStream and verify seek+read via cloned IStream.
                with stream.clone() as cloned_raw:
                    with project_as(cloned_raw, IStream) as cloned:
                        assert cloned.seek(9, STREAM_SEEK.STREAM_SEEK_SET) == 9
                        with project_as(cloned, ISequentialStream) as seq:
                            hr_sub, sub = seq.read(6)
                            assert hr_sub == 0
                            assert sub == b"python"

                # Truncate via SetSize and confirm Stat reflects new size.
                stream.set_size(8)
                with stream.stat(statflag_noname) as stat2:
                    assert stat2.size == 8

    print("stream ok")


if __name__ == "__main__":
    main()
