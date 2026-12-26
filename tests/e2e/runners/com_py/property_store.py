# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""E2E: IPropertyStore (PSCreateMemoryPropertyStore + Shell IPropertyStore) + DynComPropVariant + PROPERTYKEY."""

from __future__ import annotations

import ctypes
from pathlib import Path
import sys
from uuid import UUID

from _helpers import make_capsule, setup_generated_imports

CLSID_SHELL_LINK = "00021401-0000-0000-C000-000000000046"
VT_LPWSTR = 31
VT_UI4 = 19
VT_BOOL = 11
# PKEY_AppUserModel_ID: {9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3}, pid=5
PKEY_APP_USER_MODEL_ID_BYTES = bytes.fromhex("55284c9f799f394ba8d0e1d42de1d5f305000000")
PKEY_CUSTOM_U32_BYTES = bytes.fromhex("55284c9f799f394ba8d0e1d42de1d5f306000000")
PKEY_CUSTOM_BOOL_BYTES = bytes.fromhex("55284c9f799f394ba8d0e1d42de1d5f307000000")


def _create_memory_property_store(iid_str: str) -> object:
    propsys = ctypes.WinDLL("propsys")
    propsys.PSCreateMemoryPropertyStore.argtypes = [
        ctypes.c_char_p,
        ctypes.POINTER(ctypes.c_void_p),
    ]
    propsys.PSCreateMemoryPropertyStore.restype = ctypes.c_long
    iid_bytes = UUID(iid_str).bytes_le
    raw_ptr = ctypes.c_void_p()
    hr = propsys.PSCreateMemoryPropertyStore(iid_bytes, ctypes.byref(raw_ptr))
    assert hr == 0, f"PSCreateMemoryPropertyStore failed: 0x{hr & 0xFFFFFFFF:08X}"
    return make_capsule(int(raw_ptr.value or 0), b"propsys.IPropertyStore")


def main() -> None:
    args = setup_generated_imports()
    sys.path.insert(0, str(Path(args.generated).resolve().parent / "win32_py"))

    from dynwinrt import get_runtime_diagnostics
    from dynwinrt.com import (
        COINIT_APARTMENTTHREADED,
        ComApartment,
        DynComPropVariant,
        from_capsule,
        project_as,
    )
    from dynwinrt.com.abi import co_create_instance
    from com import IPropertyStore, IShellItem2, PROPERTYKEY, PROPERTYKEYArray, SFGAO_FLAGS, create_propertykey
    from win32.windows.win32.ui.shell import sh_create_item_from_parsing_name

    with ComApartment(COINIT_APARTMENTTHREADED):
        before = get_runtime_diagnostics().com
        path = Path(__file__).resolve()
        call = sh_create_item_from_parsing_name(str(path), None)
        assert call.shell_item is not None, call.status
        with (
            call.shell_item as raw,
            project_as(raw, IShellItem2) as item,
            PROPERTYKEY(fmtid="41cf5ae0-f75a-4806-bd87-59c7d9248eb9", pid=100) as file_name_key,
            PROPERTYKEY(fmtid="b725f130-47ef-101a-a5f1-02608c9eebac", pid=12) as size_key,
        ):
            assert call.status == 0
            assert item.get_string(file_name_key) == path.name
            assert item.get_u_int64(size_key) == path.stat().st_size
            assert item.compare(raw, 0) == (0, 0)
            mask = SFGAO_FLAGS.SFGAO_FILESYSTEM | SFGAO_FLAGS.SFGAO_FOLDER
            hr, attributes = item.get_attributes(mask)
            assert hr == 1  # S_FALSE: this file is not a folder.
            assert attributes & mask == SFGAO_FLAGS.SFGAO_FILESYSTEM
            with PROPERTYKEYArray(2) as keys:
                keys[0], keys[1] = file_name_key, size_key
                with (
                    item.get_property_store_for_keys(keys, 0, IPropertyStore.IID) as store_value,
                    project_as(store_value, IPropertyStore) as selected,
                    selected.get_value(file_name_key) as selected_name,
                ):
                    assert selected_name.to_str() == path.name
            with item.get_property(file_name_key) as file_name:
                assert file_name.vartype == VT_LPWSTR
                assert file_name.to_str() == path.name
        assert get_runtime_diagnostics().com == before

        # 1. InMemoryPropertyStore via stock propsys!PSCreateMemoryPropertyStore
        cap = _create_memory_property_store(IPropertyStore.IID.to_string())
        with from_capsule(cap, name="propsys.IPropertyStore", adopt=True) as mem_raw:
            with project_as(mem_raw, IPropertyStore) as mem_store:
                with (
                    create_propertykey(PKEY_APP_USER_MODEL_ID_BYTES) as key_str,
                    create_propertykey(PKEY_CUSTOM_U32_BYTES) as key_u32,
                    create_propertykey(PKEY_CUSTOM_BOOL_BYTES) as key_bool,
                ):
                    with DynComPropVariant.from_str("Microsoft.DynWinRT.ComPy.MemoryStore") as pv_s:
                        mem_store.set_value(key_str, pv_s)
                    with DynComPropVariant.from_u32(4242) as pv_u:
                        mem_store.set_value(key_u32, pv_u)
                    with DynComPropVariant.from_bool(True) as pv_b:
                        mem_store.set_value(key_bool, pv_b)
                    mem_store.commit()

                    assert mem_store.get_count() == 3
                    with mem_store.get_at(0) as first_key:
                        assert first_key.byte_size == 20

                    with mem_store.get_value(key_str) as out_s:
                        assert out_s.vartype == VT_LPWSTR
                        assert out_s.to_str() == "Microsoft.DynWinRT.ComPy.MemoryStore"
                    with mem_store.get_value(key_u32) as out_u:
                        assert out_u.vartype == VT_UI4
                        assert out_u.to_int() == 4242
                    with mem_store.get_value(key_bool) as out_b:
                        assert out_b.vartype == VT_BOOL
                        assert out_b.to_bool() is True

        # 2. Shell IShellLinkW IPropertyStore
        expected = "Microsoft.DynWinRT.E2E.PythonPropertyStore"
        raw_link_store = co_create_instance(CLSID_SHELL_LINK, IPropertyStore.IID)
        with IPropertyStore.from_value(raw_link_store) as shell_store:
            raw_link_store.release()
            with create_propertykey(PKEY_APP_USER_MODEL_ID_BYTES) as key:
                with DynComPropVariant.from_str(expected) as pv_in:
                    shell_store.set_value(key, pv_in)
                with shell_store.get_value(key) as pv_out:
                    assert pv_out.vartype == VT_LPWSTR
                    assert pv_out.kind == "string"
                    assert pv_out.to_str() == expected
            keywords = ["dynwinrt", "東京"]
            with PROPERTYKEY(fmtid="f29f85e0-4ff9-1068-ab91-08002b27b3d9", pid=5) as keywords_key:
                with DynComPropVariant.from_str_vector(keywords) as values:
                    shell_store.set_value(keywords_key, values)
                shell_store.commit()
                with shell_store.get_value(keywords_key) as saved:
                    assert saved.vartype == 0x1000 | VT_LPWSTR
                    assert saved.to_strings() == keywords

    print("property-store ok")


if __name__ == "__main__":
    main()
