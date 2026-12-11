# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""E2E: IMalloc, IClassFactory, ICreateErrorInfo / IErrorInfo, and IEnumString (semantic S_FALSE)."""

from __future__ import annotations

from _helpers import setup_generated_imports

CLSID_TASKBAR_LIST = "56fdf344-fd6d-11d0-958a-006097c9a090"
CLSID_ACLIST_ISF = "03c036f1-a186-11d0-824a-00aa005b4383"
ERROR_GUID = "12345678-1234-5678-90ab-1234567890ab"


def main() -> None:
    setup_generated_imports()

    from dynwinrt.com import COINIT_APARTMENTTHREADED, ComApartment
    from dynwinrt.com.unsafe import (
        co_create_instance,
        co_get_class_object,
        co_get_malloc,
        create_error_info,
        get_error_info,
        set_error_info,
    )
    from com import (
        IClassFactory,
        ICreateErrorInfo,
        IEnumString,
        IErrorInfo,
        IMalloc,
        ITaskbarList3,
    )

    with ComApartment(COINIT_APARTMENTTHREADED):
        # 1. IMalloc
        raw_malloc = co_get_malloc()
        with IMalloc.from_value(raw_malloc) as malloc:
            raw_malloc.release()
            alloc = malloc.alloc(32)
            assert alloc is not None
            assert malloc.get_size(alloc) >= 32
            assert malloc.did_alloc(alloc) != 0
            alloc.write_bytes(b"dynwinrt-com", offset=0)
            grown = malloc.realloc(alloc, 64)
            assert grown is not None
            assert alloc.is_released
            assert malloc.get_size(grown) >= 64
            assert grown.read_bytes(12) == b"dynwinrt-com"
            malloc.free(grown)
            assert grown.is_released
            malloc.free(None)
            malloc.heap_minimize()

        # 2. IClassFactory
        raw_factory = co_get_class_object(CLSID_TASKBAR_LIST, IClassFactory.IID)
        with IClassFactory.from_value(raw_factory) as factory:
            raw_factory.release()
            factory.lock_server(True)
            try:
                raw_tb = factory.create_instance(None, ITaskbarList3.IID)
                with ITaskbarList3.from_value(raw_tb) as tb:
                    raw_tb.release()
                    tb.hr_init()
            finally:
                factory.lock_server(False)

        # 3. ICreateErrorInfo / IErrorInfo round-trip
        raw_cei = create_error_info()
        with ICreateErrorInfo.from_value(raw_cei) as cei:
            raw_cei.release()
            cei.set_guid(ERROR_GUID)
            cei.set_source("dynwinrt-py")
            cei.set_description("generated Python COM error info")
            cei.set_help_file("dynwinrt-help.chm")
            cei.set_help_context(42)
            set_error_info(cei._obj)

        raw_ei = get_error_info()
        assert raw_ei is not None
        with IErrorInfo.from_value(raw_ei) as ei:
            raw_ei.release()
            assert ei.get_guid().to_string().lower() == ERROR_GUID
            assert ei.get_source() == "dynwinrt-py"
            assert ei.get_description() == "generated Python COM error info"
            assert ei.get_help_file() == "dynwinrt-help.chm"
            assert ei.get_help_context() == 42
        assert get_error_info() is None

        # 4. IEnumString semantic S_FALSE enumeration + Clone
        raw_enum = co_create_instance(CLSID_ACLIST_ISF, IEnumString.IID)
        with IEnumString.from_value(raw_enum) as enum_str:
            raw_enum.release()
            enum_str.reset()
            collected: list[str] = []
            saw_exhaustion = False
            for _ in range(256):
                items = enum_str.next(4)
                assert isinstance(items, list)
                assert all(isinstance(s, str) for s in items)
                if not items:
                    saw_exhaustion = True
                    break
                collected.extend(items)
            assert saw_exhaustion, "Expected IEnumString to exhaust cleanly via semantic S_FALSE"
            assert enum_str.next(4) == []
            enum_str.reset()
            first = enum_str.next(2)
            assert isinstance(first, list)
            assert all(isinstance(s, str) for s in first)
            if collected:
                assert first and first[0] == collected[0]
            try:
                with enum_str.clone() as cloned_raw:
                    assert not cloned_raw.is_null()
            except OSError as exc:
                # Stock Windows ACListISF returns E_NOTIMPL for IEnumString::Clone.
                assert exc.winerror == -2147467263, exc

    print("com-infrastructure ok")


if __name__ == "__main__":
    main()
