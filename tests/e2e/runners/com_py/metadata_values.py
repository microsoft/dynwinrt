# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Stock in-memory WIC metadata, property bags and WMI qualifier sets."""

from collections.abc import Iterator
from contextlib import contextmanager
from unittest import TestCase

from _helpers import setup_generated_imports

setup_generated_imports()

from com import IPropertyBag, IWbemClassObject, IWbemQualifierSet, IWICMetadataReader, IWICMetadataWriter
from dynwinrt import get_runtime_diagnostics
from dynwinrt.com import COINIT_APARTMENTTHREADED, ComApartment, DynComPropVariant, DynComVariant, project_as
from dynwinrt.com.abi import co_create_instance

CLSID_WIC_IFD_METADATA_WRITER = "b1ebfc28-c9bd-47a2-8d33-b948769777a7"
CLSID_WIC_XMP_METADATA_WRITER = "1765e14e-1bd4-462e-b6b1-590bf1262ac6"
CLSID_IN_MEMORY_PROPERTY_STORE = "9a02e012-6303-4e1e-b9a1-630f802592c5"
CLSID_WBEM_CLASS_OBJECT = "9a653086-174f-11d2-b5f9-00104b703efd"

assert_raises = TestCase().assertRaises


@contextmanager
def hresult(code: int) -> Iterator[None]:
    with assert_raises(OSError) as error:
        yield
    assert error.exception.winerror & 0xFFFFFFFF == code, error.exception


with ComApartment(COINIT_APARTMENTTHREADED):
    before = get_runtime_diagnostics().com
    with (
        co_create_instance(CLSID_WIC_IFD_METADATA_WRITER, IWICMetadataWriter.IID) as raw,
        project_as(raw, IWICMetadataWriter) as writer,
        project_as(writer, IWICMetadataReader) as reader,
        DynComPropVariant.from_u16(256) as tag,  # TIFF ImageWidth
        DynComPropVariant.from_u32(123) as width,
    ):
        with assert_raises((TypeError, ValueError)):
            writer.set_value(None, tag, None)
        with assert_raises((TypeError, ValueError)):
            reader.get_value(None, None)
        writer.set_value(None, tag, width)
        assert reader.get_count() == 1
        empty_schema, saved_tag, saved_width = reader.get_value_by_index(0)
        with empty_schema, saved_tag, saved_width:
            assert (empty_schema.kind, saved_tag.to_int(), saved_width.to_int()) == ("empty", 256, 123)
        with reader.get_value(None, tag) as output:
            assert output.to_int() == 123
        writer.remove_value(None, tag)
        with hresult(0x88982F40):  # WINCODEC_ERR_PROPERTYNOTFOUND
            reader.get_value(None, tag)

    with (
        co_create_instance(CLSID_WIC_XMP_METADATA_WRITER, IWICMetadataWriter.IID) as raw,
        project_as(raw, IWICMetadataWriter) as writer,
        DynComPropVariant.from_str("http://ns.adobe.com/xap/1.0/") as schema,
        DynComPropVariant.from_str("CreatorTool") as key,
        DynComPropVariant.from_str("sample") as original,
        DynComPropVariant.from_str("updated") as updated,
    ):
        writer.set_value(schema, key, original)
        saved_schema, saved_key, saved_value = writer.get_value_by_index(0)
        with saved_schema, saved_key, saved_value:
            writer.set_value_by_index(0, schema, key, updated)
            with writer.get_value(schema, key) as current:
                # The ABI accepts None here, but XMP requires a namespace.
                with hresult(0x80070057):  # E_INVALIDARG
                    writer.set_value_by_index(0, None, key, updated)
                writer.remove_value_by_index(0)
                with hresult(0x88982F40):
                    writer.get_value_by_index(0)
                # The three strings must survive both replacement and removal.
                assert saved_schema.to_str() == schema.to_str()
                assert saved_key.to_str() == "CreatorTool"
                assert saved_value.to_str() == "sample"
                assert current.to_str() == "updated"

    with (
        co_create_instance(CLSID_IN_MEMORY_PROPERTY_STORE, IPropertyBag.IID) as raw,
        project_as(raw, IPropertyBag) as bag,
    ):
        with assert_raises((TypeError, ValueError)):
            bag.write("Test", None)
        with hresult(0x80004005):  # E_FAIL: absent
            bag.read("Test", None)
        with DynComVariant.from_bstr("sample") as text:
            bag.write("Test", text)
        with bag.read("Test", None) as first, DynComVariant.from_i32(-123) as number:
            bag.write("Test", number)
            with bag.read("Test", None) as second:
                assert first.to_str() == "sample"
                assert second.to_int() == -123

    # A fresh class has no qualifiers and needs no WMI service or provider.
    with (
        co_create_instance(CLSID_WBEM_CLASS_OBJECT, IWbemClassObject.IID) as raw,
        project_as(raw, IWbemClassObject) as obj,
        obj.get_qualifier_set() as native,
        project_as(native, IWbemQualifierSet) as qualifiers,
    ):
        with assert_raises(ValueError):
            obj.get("Demo", 1)
        with assert_raises(ValueError):
            obj.get_names(None, 1, None)
        with assert_raises(ValueError):
            obj.get_names("Test", 3, None)
        obj.put("Demo", 0, None, 3)  # CIM_SINT32
        with obj.get_names(None, 0, None) as names:
            assert "Demo" in names.to_list()
        with obj.clone() as snapshot, DynComVariant.from_i32(42) as number:
            assert obj.compare_to(0, snapshot) == 0
            obj.put("Demo", 0, number, 0)
            assert obj.compare_to(0, snapshot) == 0x40003  # WBEM_S_DIFFERENT
        assert obj.inherits_from("NotBase") == 1
        obj.put_method("Sample", 0, None, None)
        obj.begin_method_enumeration(0)
        try:
            hr, name, in_sig, out_sig = obj.next_method(0)
            with in_sig, out_sig:
                assert (hr, name, in_sig.is_null(), out_sig.is_null()) == (0, "Sample", True, True)
            assert obj.next_method(0) == (0x40005,)
        finally:
            obj.end_method_enumeration()
        with hresult(0x80041002):  # WBEM_E_NOT_FOUND
            qualifiers.get("Test", 0)
        with DynComVariant.from_bstr("sample") as value:
            qualifiers.put("Test", value, 1)  # WBEM_FLAVOR_FLAG_PROPAGATE_TO_INSTANCE
        saved, flavor = qualifiers.get("Test", 0)
        with saved, qualifiers.get_names(0) as qualifier_names:
            assert qualifier_names.to_list() == ["Test"]
            assert (saved.to_str(), flavor) == ("sample", 1)
        qualifiers.begin_enumeration(0)
        try:
            hr, name, item, flags = qualifiers.next(0)
            with item:
                assert (hr, name, item.to_str(), flags) == (0, "Test", "sample", 1)
            assert qualifiers.next(0) == (0x40005,)  # WBEM_S_NO_MORE_DATA
        finally:
            qualifiers.end_enumeration()

    assert get_runtime_diagnostics().com == before

print("metadata_values ok")
