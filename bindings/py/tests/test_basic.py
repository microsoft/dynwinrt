# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

import sys
import sysconfig
from uuid import UUID

import dynwinrt
import pytest
from dynwinrt import (
    DynWinRTType,
    DynWinRTMethodSig,
    DynWinRTValue,
    WinGUID,
    DynWinRTArray,
    DynWinRTStruct,
    DynWinRtDelegate,
    ro_initialize,
)


def test_struct_fields_round_trip():
    t = DynWinRTType
    flags = t.enum_type("Batch.Flags", [], [], t.u32_type())
    inner = t.struct_type("Batch.Inner", [t.char16(), t.hstring(), t.guid_type(), flags])
    outer = t.struct_type("Batch.Outer", [
        t.bool_type(), t.i8_type(), t.u8_type(), t.i16_type(), t.u16_type(),
        t.i32_type(), t.u32_type(), t.i64_type(), t.u64_type(), t.f32_type(),
        t.f64_type(), t.enum_type("Batch.Signed"), inner,
    ])
    guid = UUID("01234567-89ab-cdef-0123-456789abcdef")
    nested = ["\ud800", "left\udfff\0right", guid, 2**32 - 1]
    scalars = (True, -128, 255, -32768, 65535, -2**31, 2**32 - 1,
               -2**63, 2**64 - 1, 1.5, 2.25, -1)
    for item in (nested, tuple(nested), DynWinRTStruct.from_fields(inner, nested)):
        record = DynWinRTStruct.from_fields(outer, (*scalars, item))
        for fields in (record.to_fields(), record.to_value().to_struct_fields()):
            assert fields[:-1] == scalars and fields[0] is True
            char, text, native_guid, bits = fields[-1]
            assert (char, text, bits) == (*nested[:2], nested[-1])
            assert isinstance(native_guid, WinGUID)
            assert UUID(native_guid.to_string()) == guid
            assert DynWinRTStruct.from_fields(inner, fields[-1]).get_hstring(1) == text
    with pytest.raises(OverflowError, match="field 11"):
        DynWinRTStruct.from_fields(outer, (*scalars[:-1], 2**31, nested))
    with pytest.raises(OverflowError, match="field 12.*field 3"):
        DynWinRTStruct.from_fields(outer, (*scalars, (*nested[:3], -1)))


@pytest.mark.parametrize("kind,bad", [
    ("i8", -129), ("u8", 256), ("i16", 32768), ("u16", -1),
    ("i32", 2**31), ("u32", 2**32), ("i64", -2**63 - 1), ("u64", 2**64),
])
def test_struct_fields_range(kind, bad):
    typ = DynWinRTType.struct_type(f"Batch.Range{kind}", [getattr(DynWinRTType, kind + "_type")()])
    with pytest.raises(OverflowError, match="field 0"):
        DynWinRTStruct.from_fields(typ, [bad])


def test_struct_fields_expected_type():
    t = DynWinRTType
    typ = t.struct_type("Batch.Ticks", [t.i64_type()])
    other = t.struct_type("Batch.Duration", [t.i64_type()])
    record = DynWinRTStruct.from_fields(typ, (123,))
    for read in (record.to_fields, record.to_value().to_struct_fields):
        assert read() == read(None) == read(expected_type=typ) == (123,)
        with pytest.raises(TypeError, match="expected .*Duration.*Ticks"):
            read(other)
        with pytest.raises(TypeError, match="struct type"):
            read(t.i64_type())


@pytest.mark.parametrize("fields", ["A", b"A", bytearray(b"A")])
def test_struct_fields_reject_text_and_bytes(fields):
    t = DynWinRTType
    field = t.char16() if isinstance(fields, str) else t.u8_type()
    with pytest.raises(TypeError, match="sequence"):
        DynWinRTStruct.from_fields(t.struct_type("Batch.Sequence", [field]), fields)


def test_struct_fields_nesting_limit():
    t = DynWinRTType
    typ = t.struct_type("Batch.Depth0", [t.i32_type()])
    fields = (42,)
    for depth in range(1, 65):
        typ = t.struct_type(f"Batch.Depth{depth}", [typ])
        fields = (fields,)
    assert DynWinRTStruct.from_fields(typ, fields).to_fields() == fields
    too_deep = t.struct_type("Batch.Depth65", [typ])
    cyclic = []
    cyclic.append(cyclic)
    with pytest.raises(ValueError, match="nesting"):
        DynWinRTStruct.from_fields(too_deep, cyclic)
    with pytest.raises(ValueError, match="nesting"):
        DynWinRTStruct.create(too_deep).to_fields()


def test_struct_fields_validation_and_release():
    t = DynWinRTType
    typ = t.struct_type("Batch.Char", [t.char16()])
    with pytest.raises(TypeError, match="struct"):
        DynWinRTStruct.from_fields(t.i32_type(), [])
    with pytest.raises(ValueError, match="requires 1"):
        DynWinRTStruct.from_fields(typ, [])
    with pytest.raises(ValueError, match="field 0"):
        DynWinRTStruct.from_fields(typ, ["\U0001f600"])
    with pytest.raises(TypeError, match="field 0"):
        DynWinRTStruct.from_fields(typ, [None])
    s = DynWinRTStruct.from_fields(typ, ["A"])
    with pytest.raises(TypeError, match="field 0.*OtherChar.*Batch.Char"):
        DynWinRTStruct.from_fields(t.struct_type("Batch.Parent", [
            t.struct_type("Batch.OtherChar", [t.char16()])]), [s])
    v = s.to_value()
    s.release()
    assert v.to_struct_fields() == ("A",)
    v.release()
    with pytest.raises(RuntimeError, match="released"):
        s.to_fields()
    with pytest.raises(RuntimeError, match="released"):
        v.to_struct_fields()
    with pytest.raises(RuntimeError, match="not a Struct"):
        DynWinRTValue.from_i32(1).to_struct_fields()


def test_ro_initialize():
    """RoInitialize should succeed (or already initialized)."""
    ro_initialize(1)


def test_delegate_creation_failures_are_python_exceptions():
    object_type = DynWinRTType.object()
    empty_struct = DynWinRTType.struct_type(
        "DynWinRT.Tests.EmptyDelegateArgument",
        [],
    )
    with pytest.raises(OSError, match="incomplete ABI layout"):
        DynWinRtDelegate.create(
            WinGUID.parse("f1662550-78fd-4bf1-9022-0a2c85168380"),
            [object_type, empty_struct],
            lambda *_args: None,
        )


def test_primitive_types():
    """All primitive type factories should return DynWinRTType instances."""
    assert DynWinRTType.i32_type() is not None
    assert DynWinRTType.i64_type() is not None
    assert DynWinRTType.hstring() is not None
    assert DynWinRTType.object() is not None
    assert DynWinRTType.f32_type() is not None
    assert DynWinRTType.f64_type() is not None
    assert DynWinRTType.u8_type() is not None
    assert DynWinRTType.u16_type() is not None
    assert DynWinRTType.u32_type() is not None
    assert DynWinRTType.u64_type() is not None
    assert DynWinRTType.i8_type() is not None
    assert DynWinRTType.i16_type() is not None
    assert DynWinRTType.bool_type() is not None
    assert DynWinRTType.guid_type() is not None
    assert DynWinRTType.char16() is not None
    assert DynWinRTType.hresult() is not None


def test_box_ireference_values():
    value_type = DynWinRTType.u32_type()
    reference_type = DynWinRTType.parameterized(
        WinGUID.parse("61c17706-2d65-11e0-9ae8-d48564015472"),
        [value_type],
    )
    reference = DynWinRTType.register_interface(
        "IReference_UInt32_Test", reference_type.iid()
    ).add_method("get_Value", DynWinRTMethodSig().add_out(value_type))
    boxed = DynWinRTValue.box_reference(DynWinRTValue.from_u32(17), value_type)

    assert reference.method(6).invoke(boxed, []).to_number() == 17
    assert DynWinRTValue.box_reference(
        DynWinRTValue.null_value(), value_type
    ).is_null()


def test_create_map_round_trips_values_and_validates_lengths():
    key_type = DynWinRTType.hstring()
    value_type = DynWinRTType.i32_type()
    mapping = DynWinRTValue.create_map(
        [DynWinRTValue.from_hstring("answer")],
        [DynWinRTValue.from_i32(42)],
        key_type,
        value_type,
    )
    map_type = DynWinRTType.parameterized(
        WinGUID.parse("3c2925fe-8519-45c1-aa79-197b6718c1c1"),
        [key_type, value_type],
    )
    map_interface = (
        DynWinRTType.register_interface("IMap_String_Int32_Test", map_type.iid())
        .add_method(
            "Lookup",
            DynWinRTMethodSig().add_in(key_type).add_out(value_type),
        )
        .add_method(
            "get_Size",
            DynWinRTMethodSig().add_out(DynWinRTType.u32_type()),
        )
    )
    mapping = mapping.cast(map_type.iid())

    assert map_interface.method(7).invoke(mapping, []).to_u32() == 1
    assert map_interface.method(6).invoke(
        mapping,
        [DynWinRTValue.from_hstring("answer")],
    ).to_int() == 42

    import pytest

    with pytest.raises(RuntimeError, match="same length"):
        DynWinRTValue.create_map(
            [DynWinRTValue.from_hstring("answer")],
            [],
            key_type,
            value_type,
        )


def test_create_map_duplicate_keys_keep_the_last_value():
    key_type = DynWinRTType.hstring()
    value_type = DynWinRTType.i32_type()
    reader = _collection_map_reader(key_type, value_type)
    keys = [DynWinRTValue.from_hstring(key) for key in ["A", "B", "A"]]
    values = [DynWinRTValue.from_i32(value) for value in [1, 2, 3]]
    mapping = DynWinRTValue.create_map(keys, values, key_type, value_type)
    try:
        assert _invoke_collection_reader(reader, mapping, 7, []).to_u32() == 2
        for key, expected in [("A", 3), ("B", 2)]:
            assert _invoke_collection_reader(
                reader, mapping, 6, [DynWinRTValue.from_hstring(key)]
            ).to_int() == expected
        assert keys[0].to_string() == "A"
        assert values[0].to_int() == 1
        with pytest.raises(OSError):
            DynWinRTValue.create_map(
                [keys[0], keys[0]],
                [values[0], DynWinRTValue.from_hstring("invalid later duplicate")],
                key_type,
                value_type,
            )
    finally:
        mapping.release()


def test_create_map_view_round_trips_duplicate_keys_and_rejects_imap_qi():
    key_type = DynWinRTType.hstring()
    value_type = DynWinRTType.i32_type()
    map_type = DynWinRTType.parameterized(
        WinGUID.parse("3c2925fe-8519-45c1-aa79-197b6718c1c1"),
        [key_type, value_type],
    )
    map_view_type = DynWinRTType.parameterized(
        WinGUID.parse("e480ce40-a338-4ada-adcf-272272e48cb9"),
        [key_type, value_type],
    )
    view_interface = (
        DynWinRTType.register_interface("IMapView_String_Int32_Test", map_view_type.iid())
        .add_method("Lookup", DynWinRTMethodSig().add_in(key_type).add_out(value_type))
        .add_method("get_Size", DynWinRTMethodSig().add_out(DynWinRTType.u32_type()))
        .add_method("HasKey", DynWinRTMethodSig().add_in(key_type).add_out(DynWinRTType.bool_type()))
    )
    keys = [DynWinRTValue.from_hstring(key) for key in ["A", "B", "A"]]
    values = [DynWinRTValue.from_i32(value) for value in [1, 2, 3]]
    view = DynWinRTValue.create_map_view(keys, values, key_type, value_type)
    try:
        typed = view.cast(map_view_type.iid())
        try:
            assert view_interface.method(7).invoke(typed, []).to_u32() == 2
            assert view_interface.method(8).invoke(
                typed, [DynWinRTValue.from_hstring("A")]
            ).to_bool() is True
            assert view_interface.method(8).invoke(
                typed, [DynWinRTValue.from_hstring("missing")]
            ).to_bool() is False
            assert view_interface.method(6).invoke(
                typed, [DynWinRTValue.from_hstring("A")]
            ).to_int() == 3
            assert view_interface.method(6).invoke(
                typed, [DynWinRTValue.from_hstring("B")]
            ).to_int() == 2
        finally:
            typed.release()

        with pytest.raises(OSError) as exc_info:
            view.cast(map_type.iid())
        assert exc_info.value.winerror == -2147467262

        with pytest.raises(RuntimeError, match="create_map_view: keys and values must have the same length"):
            DynWinRTValue.create_map_view(
                [DynWinRTValue.from_hstring("only-key")],
                [],
                key_type,
                value_type,
            )
    finally:
        view.release()


def test_create_vector_view_round_trips_and_rejects_ivector_qi():
    elem_type = DynWinRTType.hstring()
    vec_type = DynWinRTType.parameterized(
        WinGUID.parse("913337e9-11a1-4345-a3a2-4e7f956e222d"),
        [elem_type],
    )
    vec_view_type = DynWinRTType.parameterized(
        WinGUID.parse("bbe1fa4c-b0e3-4583-baef-1f1b2e483e56"),
        [elem_type],
    )
    view_interface = (
        DynWinRTType.register_interface("IVectorView_String_Test", vec_view_type.iid())
        .add_method("GetAt", DynWinRTMethodSig().add_in(DynWinRTType.u32_type()).add_out(elem_type))
        .add_method("get_Size", DynWinRTMethodSig().add_out(DynWinRTType.u32_type()))
    )
    view = DynWinRTValue.create_vector_view(
        [DynWinRTValue.from_hstring("alpha"), DynWinRTValue.from_hstring("beta")],
        elem_type,
    )
    try:
        typed = view.cast(vec_view_type.iid())
        try:
            assert view_interface.method(7).invoke(typed, []).to_u32() == 2
            assert view_interface.method(6).invoke(
                typed, [DynWinRTValue.from_u32(0)]
            ).to_string() == "alpha"
            assert view_interface.method(6).invoke(
                typed, [DynWinRTValue.from_u32(1)]
            ).to_string() == "beta"
        finally:
            typed.release()

        with pytest.raises(OSError) as exc_info:
            view.cast(vec_type.iid())
        assert exc_info.value.winerror == -2147467262
    finally:
        view.release()


def test_collection_factories_reject_invalid_types_without_panicking():
    arr_i32 = DynWinRTType.array_type(DynWinRTType.i32_type())
    nested_arr_vec = DynWinRTType.parameterized(
        WinGUID.parse("913337e9-11a1-4345-a3a2-4e7f956e222d"),
        [arr_i32],
    )
    for invalid in (arr_i32, nested_arr_vec):
        # RuntimeError inherits from Exception; pyo3_runtime.PanicException does not.
        with pytest.raises(RuntimeError):
            DynWinRTValue.create_vector([], invalid)
        with pytest.raises(RuntimeError):
            DynWinRTValue.create_vector_view([], invalid)
        with pytest.raises(RuntimeError):
            DynWinRTValue.create_map([], [], invalid, DynWinRTType.hstring())
        with pytest.raises(RuntimeError):
            DynWinRTValue.create_map([], [], DynWinRTType.hstring(), invalid)
        with pytest.raises(RuntimeError):
            DynWinRTValue.create_map_view([], [], invalid, DynWinRTType.hstring())
        with pytest.raises(RuntimeError):
            DynWinRTValue.create_map_view([], [], DynWinRTType.hstring(), invalid)


def test_guid_parse():
    """WinGUID.parse should parse valid GUIDs."""
    guid = WinGUID.parse("9e365e57-48b2-4160-956f-c7385120bbfc")
    assert guid is not None
    assert "WinGUID" in repr(guid)


def test_guid_to_string():
    guid = WinGUID.parse("9e365e57-48b2-4160-956f-c7385120bbfc")
    s = guid.to_string()
    assert "9E365E57" in s.upper() or "9e365e57" in s.lower()


def test_value_from_hstring():
    v = DynWinRTValue.from_hstring("hello")
    assert str(v) == "hello"
    assert v.to_string() == "hello"


def test_value_from_i32():
    v = DynWinRTValue.from_i32(42)
    assert v.to_int() == 42
    assert v.to_string() == "42"


def test_value_from_i64():
    v = DynWinRTValue.from_i64(123456789)
    assert v.to_int() == 123456789


def test_value_from_f64():
    v = DynWinRTValue.from_f64(3.14)
    assert abs(v.to_float() - 3.14) < 1e-10


def test_value_from_bool():
    v = DynWinRTValue.from_bool(True)
    assert v.to_int() == 1
    assert v.to_bool() is True


def test_value_from_all_scalars():
    """Test all scalar value constructors."""
    assert DynWinRTValue.from_i8(42).to_int() == 42
    assert DynWinRTValue.from_u8(200).to_int() == 200
    assert DynWinRTValue.from_i16(-100).to_int() == -100
    assert DynWinRTValue.from_u16(5000).to_int() == 5000
    assert DynWinRTValue.from_u32(123456).to_int() == 123456
    assert DynWinRTValue.from_u64(99999).to_int() == 99999
    assert abs(DynWinRTValue.from_f32(1.5).to_float() - 1.5) < 0.01


def test_null_value():
    v = DynWinRTValue.null_value()
    assert v.is_null()


def test_guid_value():
    guid = WinGUID.parse("9e365e57-48b2-4160-956f-c7385120bbfc")
    v = DynWinRTValue.from_guid(guid)
    roundtrip = v.to_guid()
    assert roundtrip is not None


def test_enum_type_and_value():
    """Create an enum type, get enum values."""
    etype = DynWinRTType.enum_type("TestEnum", ["A", "B", "C"], [0, 1, 2])
    assert DynWinRTType.get_enum_value("TestEnum", "B") == 1

    ev = DynWinRTValue.enum_value(etype, 1)
    assert ev.get_enum_int() == 1
    assert ev.get_enum_name() == "B"


def test_unsigned_enum_iids_values_arrays_and_struct_fields():
    flags = DynWinRTType.enum_type(
        "Windows.Gaming.Input.GamepadButtons",
        ["High", "All"], [0x80000000, 0xFFFFFFFF], DynWinRTType.u32_type(),
    )
    vector = DynWinRTType.parameterized(
        WinGUID.parse("913337e9-11a1-4345-a3a2-4e7f956e222d"), [flags],
    )
    reference = DynWinRTType.parameterized(
        WinGUID.parse("61c17706-2d65-11e0-9ae8-d48564015472"), [flags],
    )
    assert vector.iid().to_string().lower() == "2da67b4c-03d3-57c7-8257-6c30837177ac"
    assert reference.iid().to_string().lower() == "9b7e3bfb-85a9-5b98-81b3-1af4a060a6f5"
    assert DynWinRTType.get_enum_value("Windows.Gaming.Input.GamepadButtons", "All") == 0xFFFFFFFF
    getter = DynWinRTType.register_interface("EnumContracts.PyReference", reference.iid()).add_method(
        "get_Value", DynWinRTMethodSig().add_out(flags),
    ).method(6)
    expected = [0, 0x80000000, 0xFFFFFFFF]
    values = [DynWinRTValue.enum_value(flags, value) for value in expected]
    for value, number in zip(values, expected):
        assert value.get_enum_int() == number
        assert value.to_number() == number
        assert value.to_int() == number
        boxed = DynWinRTValue.box_reference(value, flags)
        view = boxed.cast(reference.iid())
        try:
            assert getter.invoke(view, []).to_number() == number
        finally:
            view.release()
            boxed.release()
    assert values[-1].get_enum_name() == "All"
    assert DynWinRTValue.enum_value(flags, 0x80000001).to_string() == "2147483649"
    array = DynWinRTArray.from_values(values, flags)
    assert array.to_u32_list() == expected
    with pytest.raises((RuntimeError, TypeError)):
        array.to_i32_list()
    record = DynWinRTStruct.create(DynWinRTType.struct_type("EnumContracts.PyRecord", [flags]))
    record.set_u32(0, 0xFFFFFFFF)
    assert record.get_u32(0) == 0xFFFFFFFF
    with pytest.raises((RuntimeError, TypeError)):
        record.get_i32(0)
    for number in [-1, 2**32]:
        with pytest.raises(OSError):
            DynWinRTValue.enum_value(flags, number)
    with pytest.raises(OSError):
        DynWinRTType.enum_type("Windows.Gaming.Input.GamepadButtons")
    with pytest.raises(TypeError):
        DynWinRTType.enum_type("EnumContracts.BadBacking", [], [], DynWinRTType.u64_type())
    with pytest.raises(OverflowError):
        DynWinRTType.enum_type("EnumContracts.BadMember", ["Bad"], [-1], DynWinRTType.u32_type())
    with pytest.raises(TypeError):
        DynWinRTType.enum_type("EnumContracts.MissingMember", ["Bad"], [])
    signed = DynWinRTType.enum_type("EnumContracts.PySigned", ["Negative"], [-1])
    assert DynWinRTValue.enum_value(signed, -1).to_number() == -1
    with pytest.raises(OSError):
        DynWinRTValue.enum_value(signed, 0x80000000)


def test_iid():
    """iid() should return the IID for an interface type."""
    iid = WinGUID.parse("00000002-0000-0000-0000-000000000002")
    iface = DynWinRTType.register_interface("TestIIDInterface", iid)
    result_iid = iface.iid()
    assert result_iid is not None


def test_delegate_type():
    iid = WinGUID.parse("00000003-0000-0000-0000-000000000003")
    d = DynWinRTType.delegate(iid)
    assert d is not None


def test_method_sig_builder():
    """MethodSig builder chain should work."""
    sig = DynWinRTMethodSig()
    sig2 = sig.add_in(DynWinRTType.hstring())
    sig3 = sig2.add_out(DynWinRTType.object())
    assert sig3 is not None


def test_register_interface_and_add_method():
    """Register an interface and add a method."""
    # Use a unique IID (not IUriRuntimeClass) to avoid polluting global method tables
    iid = WinGUID.parse("00000001-0000-0000-0000-000000000001")
    iface = DynWinRTType.register_interface("TestInterface", iid)
    sig = DynWinRTMethodSig().add_out(DynWinRTType.hstring())
    iface2 = iface.add_method("GetName", sig)
    handle = iface2.method(6)
    assert handle is not None


def test_uri_dynamic_invocation():
    """Full round-trip: create Uri via activation factory, read properties."""
    ro_initialize(1)

    # IUriRuntimeClassFactory IID
    factory_iid = WinGUID.parse("44a9796f-723e-4fdf-a218-033e75b0c084")
    # IUriRuntimeClass IID
    uri_iid = WinGUID.parse("9e365e57-48b2-4160-956f-c7385120bbfc")

    # Register IUriRuntimeClassFactory interface
    factory_type = DynWinRTType.register_interface("IUriRuntimeClassFactory", factory_iid)
    create_uri_sig = DynWinRTMethodSig().add_in(DynWinRTType.hstring()).add_out(DynWinRTType.object())
    factory_type = factory_type.add_method("CreateUri", create_uri_sig)

    # Register IUriRuntimeClass interface
    uri_type = DynWinRTType.register_interface("IUriRuntimeClass", uri_iid)
    uri_type = uri_type.add_method("get_AbsoluteUri", DynWinRTMethodSig().add_out(DynWinRTType.hstring()))
    uri_type = uri_type.add_method("get_DisplayUri", DynWinRTMethodSig().add_out(DynWinRTType.hstring()))
    uri_type = uri_type.add_method("get_Domain", DynWinRTMethodSig().add_out(DynWinRTType.hstring()))
    uri_type = uri_type.add_method("get_Extension", DynWinRTMethodSig().add_out(DynWinRTType.hstring()))
    uri_type = uri_type.add_method("get_Fragment", DynWinRTMethodSig().add_out(DynWinRTType.hstring()))
    uri_type = uri_type.add_method("get_Host", DynWinRTMethodSig().add_out(DynWinRTType.hstring()))
    uri_type = uri_type.add_method("get_Password", DynWinRTMethodSig().add_out(DynWinRTType.hstring()))
    uri_type = uri_type.add_method("get_Path", DynWinRTMethodSig().add_out(DynWinRTType.hstring()))
    uri_type = uri_type.add_method("get_Query", DynWinRTMethodSig().add_out(DynWinRTType.hstring()))
    uri_type = uri_type.add_method("get_QueryParsed", DynWinRTMethodSig().add_out(DynWinRTType.object()))
    uri_type = uri_type.add_method("get_RawUri", DynWinRTMethodSig().add_out(DynWinRTType.hstring()))
    uri_type = uri_type.add_method("get_SchemeName", DynWinRTMethodSig().add_out(DynWinRTType.hstring()))
    uri_type = uri_type.add_method("get_UserName", DynWinRTMethodSig().add_out(DynWinRTType.hstring()))
    uri_type = uri_type.add_method("get_Port", DynWinRTMethodSig().add_out(DynWinRTType.i32_type()))
    uri_type = uri_type.add_method("get_Suspicious", DynWinRTMethodSig().add_out(DynWinRTType.bool_type()))

    # Get activation factory
    factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
    factory_obj = factory.cast(factory_iid)

    # Create a Uri
    create_method = factory_type.method_by_name("CreateUri")
    uri_obj = create_method.invoke(factory_obj, [DynWinRTValue.from_hstring("https://example.com/path?q=1")])

    # Cast to IUriRuntimeClass
    uri_casted = uri_obj.cast(uri_iid)

    # Test fast-path getters
    get_host = uri_type.method_by_name("get_Host")
    assert get_host.get_string(uri_casted) == "example.com"

    get_port = uri_type.method_by_name("get_Port")
    assert get_port.get_i32(uri_casted) == 443

    get_suspicious = uri_type.method_by_name("get_Suspicious")
    assert get_suspicious.get_bool(uri_casted) is False

    get_scheme = uri_type.method_by_name("get_SchemeName")
    assert get_scheme.get_string(uri_casted) == "https"

    # Test invoke path
    get_abs = uri_type.method_by_name("get_AbsoluteUri")
    abs_uri = get_abs.invoke(uri_casted, [])
    assert abs_uri.to_string() == "https://example.com/path?q=1"

    # Test invoke_hstring (CreateUri is hstring -> object)
    uri2 = create_method.invoke_hstring(factory_obj, "https://test.com")
    assert uri2 is not None

    objects = DynWinRTArray.from_object_values(
        [uri_obj, uri2],
        DynWinRTType.object(),
    )
    assert objects.get(0).identity_raw() == uri_obj.identity_raw()
    assert objects.get(1).identity_raw() == uri2.identity_raw()


def test_invoke_detached_uses_the_normal_marshalling_path():
    ro_initialize(1)
    factory_iid = WinGUID.parse("44a9796f-723e-4fdf-a218-033e75b0c084")
    factory_type = DynWinRTType.register_interface(
        "IUriRuntimeClassFactoryDetachedTest", factory_iid
    ).add_method(
        "CreateUri",
        DynWinRTMethodSig()
        .add_in(DynWinRTType.hstring())
        .add_out(DynWinRTType.object()),
    )
    factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri").cast(
        factory_iid
    )

    result = factory_type.method(6).invoke_detached(
        factory, [DynWinRTValue.from_hstring("https://example.com/detached")]
    )

    assert not result.is_null()


def test_uri_get_query_parsed():
    """Test get_obj fast-path via QueryParsed."""
    ro_initialize(1)

    factory_iid = WinGUID.parse("44a9796f-723e-4fdf-a218-033e75b0c084")
    uri_iid = WinGUID.parse("9e365e57-48b2-4160-956f-c7385120bbfc")

    factory_type = DynWinRTType.register_interface("IUriRTFactory2", factory_iid)
    factory_type = factory_type.add_method("CreateUri", DynWinRTMethodSig().add_in(DynWinRTType.hstring()).add_out(DynWinRTType.object()))

    uri_type = DynWinRTType.register_interface("IUriRT2", uri_iid)
    # Skip methods up to QueryParsed (index 6..15)
    for name in ["get_AbsoluteUri", "get_DisplayUri", "get_Domain", "get_Extension",
                  "get_Fragment", "get_Host", "get_Password", "get_Path", "get_Query"]:
        uri_type = uri_type.add_method(name, DynWinRTMethodSig().add_out(DynWinRTType.hstring()))
    uri_type = uri_type.add_method("get_QueryParsed", DynWinRTMethodSig().add_out(DynWinRTType.object()))

    factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
    factory_obj = factory.cast(factory_iid)
    create = factory_type.method_by_name("CreateUri")
    uri_obj = create.invoke(factory_obj, [DynWinRTValue.from_hstring("https://example.com?a=1")])
    uri_casted = uri_obj.cast(uri_iid)

    get_qp = uri_type.method_by_name("get_QueryParsed")
    qp = get_qp.get_obj(uri_casted)
    assert qp is not None
    assert not qp.is_null()


def test_array_from_i32():
    arr = DynWinRTArray.from_i32_values([1, 2, 3, 4, 5])
    assert len(arr) == 5
    assert arr.get(0).to_int() == 1
    assert arr.get(4).to_int() == 5
    assert arr.to_i32_list() == [1, 2, 3, 4, 5]


def test_array_from_f64():
    arr = DynWinRTArray.from_f64_values([1.5, 2.5, 3.5])
    assert len(arr) == 3
    assert arr.to_f64_list() == [1.5, 2.5, 3.5]


def test_array_from_u8():
    arr = DynWinRTArray.from_u8_values([0, 127, 255])
    assert len(arr) == 3
    assert arr.to_u8_list() == bytes([0, 127, 255])


def test_array_all_types():
    """Test all array constructor/conversion pairs."""
    assert DynWinRTArray.from_i8_values([1, -1]).to_i8_list() == [1, -1]
    assert DynWinRTArray.from_i16_values([100, -100]).to_i16_list() == [100, -100]
    assert DynWinRTArray.from_u16_values([1000, 2000]).to_u16_list() == [1000, 2000]
    assert DynWinRTArray.from_u32_values([10, 20]).to_u32_list() == [10, 20]
    assert DynWinRTArray.from_i64_values([99, -99]).to_i64_list() == [99, -99]
    assert DynWinRTArray.from_u64_values([42, 84]).to_u64_list() == [42, 84]
    assert DynWinRTArray.from_f32_values([1.0, 2.0]).to_f32_list() == [1.0, 2.0]
    assert DynWinRTArray.from_string_values(["a", "b"]).to_string_list() == ["a", "b"]


def test_narrow_array_constructors_enforce_boundaries():
    assert DynWinRTArray.from_i8_values([-128, 127]).to_i8_list() == [-128, 127]
    assert DynWinRTArray.from_u8_values([0, 255]).to_u8_list() == bytes([0, 255])
    assert DynWinRTArray.from_i16_values([-32768, 32767]).to_i16_list() == [
        -32768,
        32767,
    ]
    assert DynWinRTArray.from_u16_values([0, 0xFFFF]).to_u16_list() == [0, 0xFFFF]

    with pytest.raises(OverflowError):
        DynWinRTArray.from_i8_values([-129])
    with pytest.raises(OverflowError):
        DynWinRTArray.from_i8_values([128])
    with pytest.raises(OverflowError):
        DynWinRTArray.from_u8_values([-1])
    with pytest.raises(OverflowError):
        DynWinRTArray.from_u8_values([256])
    with pytest.raises(OverflowError):
        DynWinRTArray.from_i16_values([-32769])
    with pytest.raises(OverflowError):
        DynWinRTArray.from_i16_values([32768])
    with pytest.raises(OverflowError):
        DynWinRTArray.from_u16_values([-1])
    with pytest.raises(OverflowError):
        DynWinRTArray.from_u16_values([0x1_0000])


def test_array_get_invalid_index_raises_index_error():
    arr = DynWinRTArray.from_i32_values([1, 2, 3])

    with pytest.raises(IndexError):
        arr.get(-1)
    with pytest.raises(IndexError):
        arr.get(3)


def test_array_to_value():
    """Array can be wrapped as DynWinRTValue."""
    arr = DynWinRTArray.from_i32_values([10, 20])
    val = arr.to_value()
    assert val.is_array()
    roundtrip = val.as_array()
    assert len(roundtrip) == 2


def test_struct_create_and_field_access():
    """Create a struct and get/set fields."""
    typ = DynWinRTType.struct_type("TestStruct1", [DynWinRTType.i32_type(), DynWinRTType.f64_type()])
    s = DynWinRTStruct.create(typ)
    assert s.get_i32(0) == 0
    s.set_i32(0, 42)
    assert s.get_i32(0) == 42
    s.set_f64(1, 3.14)
    assert abs(s.get_f64(1) - 3.14) < 1e-10


def test_struct_to_value():
    typ = DynWinRTType.struct_type("TestStruct2", [DynWinRTType.u32_type()])
    s = DynWinRTStruct.create(typ)
    s.set_u32(0, 99)
    val = s.to_value()
    assert val.is_struct()


def test_struct_enum_field_uses_underlying_integer_accessor():
    enum_type = DynWinRTType.enum_type("TestStructEnum", ["A", "B"], [0, 1])
    typ = DynWinRTType.struct_type("TestStructWithEnum", [enum_type])
    value = DynWinRTStruct.create(typ)

    value.set_i32(0, 1)
    assert value.get_i32(0) == 1


def test_struct_bool_and_hresult_use_abi_integer_accessors():
    typ = DynWinRTType.struct_type(
        "TestStructAbiIntegerAliases",
        [DynWinRTType.bool_type(), DynWinRTType.hresult()],
    )
    value = DynWinRTStruct.create(typ)

    value.set_u8(0, 1)
    value.set_i32(1, -1)
    assert value.get_u8(0) == 1
    assert value.get_i32(1) == -1


def test_struct_array_round_trip():
    typ = DynWinRTType.struct_type(
        "TestStructArray",
        [DynWinRTType.i32_type(), DynWinRTType.f64_type()],
    )
    first = DynWinRTStruct.create(typ)
    first.set_i32(0, 17)
    first.set_f64(1, 1.5)
    second = DynWinRTStruct.create(typ)
    second.set_i32(0, 23)
    second.set_f64(1, 2.5)

    array = DynWinRTArray.from_values(
        [first.to_value(), second.to_value()],
        typ,
    )

    assert len(array) == 2
    assert array.get(0).as_struct().get_i32(0) == 17
    assert array.get(0).as_struct().get_f64(1) == 1.5
    assert array.get(1).as_struct().get_i32(0) == 23
    assert array.get(1).as_struct().get_f64(1) == 2.5


def test_struct_hstring_field_round_trip():
    typ = DynWinRTType.struct_type(
        "TestStructHString",
        [DynWinRTType.i32_type(), DynWinRTType.hstring()],
    )
    value = DynWinRTStruct.create(typ)
    value.set_i32(0, 17)
    value.set_hstring(1, "dynwinrt")

    assert value.get_i32(0) == 17
    assert value.get_hstring(1) == "dynwinrt"
    assert value.to_value().as_struct().get_hstring(1) == "dynwinrt"


def test_struct_all_field_types():
    """Test all blittable struct field types."""
    typ = DynWinRTType.struct_type("TestStruct3", [
        DynWinRTType.i8_type(), DynWinRTType.u8_type(),
        DynWinRTType.i16_type(), DynWinRTType.u16_type(),
        DynWinRTType.i64_type(), DynWinRTType.u64_type(),
    ])
    s = DynWinRTStruct.create(typ)
    s.set_i8(0, -5)
    assert s.get_i8(0) == -5
    s.set_u8(1, 200)
    assert s.get_u8(1) == 200
    s.set_i16(2, -1000)
    assert s.get_i16(2) == -1000
    s.set_u16(3, 50000)
    assert s.get_u16(3) == 50000
    s.set_i64(4, -999999)
    assert s.get_i64(4) == -999999
    s.set_u64(5, 12345678)
    assert s.get_u64(5) == 12345678


def test_struct_narrow_setters_enforce_boundaries_and_char16_range():
    typ = DynWinRTType.struct_type(
        "TestStructNarrowBounds",
        [
            DynWinRTType.i8_type(),
            DynWinRTType.u8_type(),
            DynWinRTType.i16_type(),
            DynWinRTType.u16_type(),
            DynWinRTType.char16(),
        ],
    )
    value = DynWinRTStruct.create(typ)

    value.set_i8(0, -128)
    assert value.get_i8(0) == -128
    value.set_i8(0, 127)
    assert value.get_i8(0) == 127
    value.set_u8(1, 255)
    assert value.get_u8(1) == 255
    value.set_i16(2, -32768)
    assert value.get_i16(2) == -32768
    value.set_i16(2, 32767)
    assert value.get_i16(2) == 32767
    value.set_u16(3, 0xFFFF)
    assert value.get_u16(3) == 0xFFFF
    value.set_u16(4, 0xFFFF)
    assert value.get_u16(4) == 0xFFFF

    with pytest.raises(OverflowError):
        value.set_i8(0, -129)
    with pytest.raises(OverflowError):
        value.set_i8(0, 128)
    with pytest.raises(OverflowError):
        value.set_u8(1, -1)
    with pytest.raises(OverflowError):
        value.set_u8(1, 256)
    with pytest.raises(OverflowError):
        value.set_i16(2, -32769)
    with pytest.raises(OverflowError):
        value.set_i16(2, 32768)
    with pytest.raises(OverflowError):
        value.set_u16(3, -1)
    with pytest.raises(OverflowError):
        value.set_u16(3, 0x1_0000)
    with pytest.raises(OverflowError):
        value.set_u16(4, 0x1_0000)


def test_struct_indexed_accessors_raise_index_error_for_invalid_indices():
    typ = DynWinRTType.struct_type("TestStructIndexErrors", [DynWinRTType.i32_type()])
    value = DynWinRTStruct.create(typ)
    inner = DynWinRTStruct.create(
        DynWinRTType.struct_type("TestStructIndexErrorsInner", [DynWinRTType.i32_type()])
    )

    with pytest.raises(IndexError):
        value.get_i32(-1)
    with pytest.raises(IndexError):
        value.get_guid(1)
    with pytest.raises(IndexError):
        value.set_hstring(1, "bad")
    with pytest.raises(IndexError):
        value.get_struct(1)
    with pytest.raises(IndexError):
        value.set_struct(1, inner)
    with pytest.raises(IndexError):
        value.get_object(1)
    with pytest.raises(IndexError):
        value.set_object(1, DynWinRTValue.null_value())


def test_struct_indexed_accessors_raise_runtime_error_for_wrong_field_shape():
    typ = DynWinRTType.struct_type("TestStructWrongFieldShape", [DynWinRTType.i32_type()])
    value = DynWinRTStruct.create(typ)
    inner = DynWinRTStruct.create(
        DynWinRTType.struct_type("TestStructWrongFieldShapeInner", [DynWinRTType.i32_type()])
    )
    guid = WinGUID.parse("9e365e57-48b2-4160-956f-c7385120bbfc")

    with pytest.raises(RuntimeError):
        value.get_i8(0)
    with pytest.raises(RuntimeError):
        value.set_i8(0, 1)
    with pytest.raises(RuntimeError):
        value.get_hstring(0)
    with pytest.raises(RuntimeError):
        value.set_hstring(0, "bad")
    with pytest.raises(RuntimeError):
        value.get_guid(0)
    with pytest.raises(RuntimeError):
        value.set_guid(0, guid)
    with pytest.raises(RuntimeError):
        value.get_struct(0)
    with pytest.raises(RuntimeError):
        value.set_struct(0, inner)
    with pytest.raises(RuntimeError):
        value.get_object(0)
    with pytest.raises(RuntimeError):
        value.set_object(0, DynWinRTValue.null_value())
    with pytest.raises(RuntimeError):
        DynWinRTStruct.create(DynWinRTType.i32_type()).get_i32(0)


def _collection_producer_cases(element_type, items):
    indexes = [DynWinRTValue.from_i32(index) for index in range(len(items))]
    return [
        lambda: DynWinRTValue.create_vector(items, element_type),
        lambda: DynWinRTValue.create_map(
            items, indexes, element_type, DynWinRTType.i32_type()
        ),
        lambda: DynWinRTValue.create_map(
            indexes, items, DynWinRTType.i32_type(), element_type
        ),
    ]


def _collection_vector_reader(element_type):
    iid = DynWinRTType.parameterized(
        WinGUID.parse("913337e9-11a1-4345-a3a2-4e7f956e222d"), [element_type]
    ).iid()
    return (
        DynWinRTType.register_interface(
            f"CollectionBoundary.Vector.{iid.to_string()}", iid
        )
        .add_method(
            "GetAt",
            DynWinRTMethodSig().add_in(DynWinRTType.u32_type()).add_out(element_type),
        )
        .add_method("get_Size", DynWinRTMethodSig().add_out(DynWinRTType.u32_type()))
    )


def _collection_map_reader(key_type, value_type):
    iid = DynWinRTType.parameterized(
        WinGUID.parse("3c2925fe-8519-45c1-aa79-197b6718c1c1"),
        [key_type, value_type],
    ).iid()
    return (
        DynWinRTType.register_interface(
            f"CollectionBoundary.Map.{iid.to_string()}", iid
        )
        .add_method("Lookup", DynWinRTMethodSig().add_in(key_type).add_out(value_type))
        .add_method("get_Size", DynWinRTMethodSig().add_out(DynWinRTType.u32_type()))
    )


def _invoke_collection_reader(reader, collection, slot, args):
    typed = collection.cast(reader.iid())
    try:
        return reader.method(slot).invoke(typed, args)
    finally:
        typed.release()


def _collection_producer_round_trips(element_type, item, lookup_key=None):
    if lookup_key is None:
        lookup_key = item
    vector, key_map, value_map = [
        create() for create in _collection_producer_cases(element_type, [item])
    ]
    try:
        return [
            _invoke_collection_reader(
                _collection_vector_reader(element_type), vector, 6,
                [DynWinRTValue.from_u32(0)],
            ),
            _invoke_collection_reader(
                _collection_map_reader(DynWinRTType.i32_type(), element_type),
                value_map, 6, [DynWinRTValue.from_i32(0)],
            ),
            _invoke_collection_reader(
                _collection_map_reader(element_type, DynWinRTType.i32_type()),
                key_map, 6, [lookup_key],
            ),
        ]
    finally:
        vector.release()
        key_map.release()
        value_map.release()


def test_collection_producers_support_recursively_owned_non_pod_structs():
    ro_initialize(1)
    reference_type = DynWinRTType.parameterized(
        WinGUID.parse("61c17706-2d65-11e0-9ae8-d48564015472"),
        [DynWinRTType.u32_type()],
    )
    reference_iface = DynWinRTType.register_interface(
        "CollectionBoundary.NonPodReference", reference_type.iid()
    ).add_method("get_Value", DynWinRTMethodSig().add_out(DynWinRTType.u32_type()))

    # Direct and nested HSTRING structs + content equality in map lookup
    str_inner = DynWinRTType.struct_type(
        "CollectionBoundary.OwnedString",
        [DynWinRTType.hstring(), DynWinRTType.bool_type()],
    )
    str_outer = DynWinRTType.struct_type(
        "CollectionBoundary.NestedOwnedString",
        [DynWinRTType.u8_type(), str_inner],
    )
    inner_val = DynWinRTStruct.create(str_inner)
    inner_val.set_hstring(0, "owned \u03bb")
    inner_val.set_u8(1, 1)
    outer_val = DynWinRTStruct.create(str_outer)
    outer_val.set_u8(0, 7)
    outer_val.set_struct(1, inner_val)
    from_str_vec, from_str_map, str_key_lookup = _collection_producer_round_trips(
        str_outer, outer_val.to_value()
    )
    assert from_str_vec.as_struct().get_struct(1).get_hstring(0) == "owned \u03bb"
    assert from_str_map.as_struct().get_struct(1).get_hstring(0) == "owned \u03bb"
    assert str_key_lookup.to_number() == 0

    # Nested COM-reference struct (non-null and null fields), surviving source release
    ref_inner = DynWinRTType.struct_type(
        "CollectionBoundary.OwnedReference",
        [DynWinRTType.hstring(), reference_type],
    )
    ref_outer = DynWinRTType.struct_type(
        "CollectionBoundary.NestedOwnedReference", [ref_inner]
    )
    boxed = DynWinRTValue.box_reference(
        DynWinRTValue.from_u32(42), DynWinRTType.u32_type()
    )
    populated_inner = DynWinRTStruct.create(ref_inner)
    populated_inner.set_hstring(0, "ref-item")
    populated_inner.set_object(1, boxed)
    populated_outer = DynWinRTStruct.create(ref_outer)
    populated_outer.set_struct(0, populated_inner)
    null_outer = DynWinRTStruct.create(ref_outer)

    vector = DynWinRTValue.create_vector(
        [populated_outer.to_value(), null_outer.to_value()], ref_outer
    )
    mapping = DynWinRTValue.create_map(
        [DynWinRTValue.from_i32(0), DynWinRTValue.from_i32(1)],
        [populated_outer.to_value(), null_outer.to_value()],
        DynWinRTType.i32_type(),
        ref_outer,
    )
    boxed.release()
    try:
        vector_reader = _collection_vector_reader(ref_outer)
        map_reader = _collection_map_reader(DynWinRTType.i32_type(), ref_outer)
        for output in [
            _invoke_collection_reader(
                vector_reader, vector, 6, [DynWinRTValue.from_u32(0)]
            ),
            _invoke_collection_reader(
                map_reader, mapping, 6, [DynWinRTValue.from_i32(0)]
            ),
        ]:
            read_inner = output.as_struct().get_struct(0)
            assert read_inner.get_hstring(0) == "ref-item"
            obj = read_inner.get_object(1)
            typed = obj.cast(reference_type.iid())
            assert reference_iface.method(6).invoke(typed, []).to_number() == 42
            typed.release()
            obj.release()
            output.release()
        null_out = _invoke_collection_reader(
            vector_reader, vector, 6, [DynWinRTValue.from_u32(1)]
        )
        assert null_out.as_struct().get_struct(0).get_object(1).is_null()
        null_out.release()
    finally:
        vector.release()
        mapping.release()

    # Zero-IID interface field inside a struct is still rejected even when empty
    zero_iid_struct = DynWinRTType.struct_type(
        "CollectionBoundary.ZeroIidField",
        [DynWinRTType.interface(WinGUID.parse("00000000-0000-0000-0000-000000000000"))],
    )
    for create in _collection_producer_cases(zero_iid_struct, []):
        with pytest.raises(RuntimeError):
            create()


def test_collection_producers_require_exact_struct_and_enum_identities():
    expected = DynWinRTType.struct_type(
        "CollectionBoundary.Expected", [DynWinRTType.i32_type()]
    )
    wrong_structs = [
        DynWinRTType.struct_type(
            "CollectionBoundary.SameShape", [DynWinRTType.i32_type()]
        ),
        DynWinRTType.struct_type(
            "CollectionBoundary.Smaller", [DynWinRTType.u8_type()]
        ),
        DynWinRTType.struct_type(
            "CollectionBoundary.CrossType", [DynWinRTType.u32_type()]
        ),
    ]
    enum_type = DynWinRTType.enum_type("CollectionBoundary.Enum", ["One"], [1])
    other_enum = DynWinRTType.enum_type("CollectionBoundary.OtherEnum", ["One"], [1])
    cases = [
        *[(expected, DynWinRTStruct.create(typ).to_value()) for typ in wrong_structs],
        (expected, DynWinRTValue.from_i32(1)),
        (DynWinRTType.i32_type(), DynWinRTStruct.create(expected).to_value()),
        (enum_type, DynWinRTValue.enum_value(other_enum, 1)),
        (DynWinRTType.i32_type(), DynWinRTValue.from_u32(1)),
        (DynWinRTType.bool_type(), DynWinRTValue.from_u8(1)),
    ]
    for typ, value in cases:
        for create in _collection_producer_cases(typ, [value]):
            with pytest.raises(OSError):
                create()


def test_collection_producers_preserve_exact_scalars_and_checked_projection_aliases():
    enum_type = DynWinRTType.enum_type("CollectionBoundary.ScalarEnum", ["One"], [1])
    cases = [
        (DynWinRTType.bool_type(), DynWinRTValue.from_bool(True), 1),
        (DynWinRTType.i8_type(), DynWinRTValue.from_i8(-128), -128),
        (DynWinRTType.u8_type(), DynWinRTValue.from_u8(255), 255),
        (DynWinRTType.i16_type(), DynWinRTValue.from_i16(-32768), -32768),
        (DynWinRTType.u16_type(), DynWinRTValue.from_u16(65535), 65535),
        (DynWinRTType.i32_type(), DynWinRTValue.from_i32(-123), -123),
        (DynWinRTType.u32_type(), DynWinRTValue.from_u32(0xFFFFFFFF), 0xFFFFFFFF),
        (DynWinRTType.char16(), DynWinRTValue.from_u16(0x03BB), 0x03BB),
        (enum_type, DynWinRTValue.enum_value(enum_type, 1), 1),
        (enum_type, DynWinRTValue.from_i32(1), 1),
        # HRESULT and I32 share collection IIDs; Lookup uses the common I32 projection.
        (DynWinRTType.hresult(), DynWinRTValue.from_hresult(-1), -1,
         DynWinRTValue.from_i32(-1)),
        (DynWinRTType.hresult(), DynWinRTValue.from_i32(-1), -1),
        (DynWinRTType.i8_type(), DynWinRTValue.from_i32(-128), -128),
        (DynWinRTType.i8_type(), DynWinRTValue.from_i32(127), 127),
        (DynWinRTType.u8_type(), DynWinRTValue.from_i32(0), 0),
        (DynWinRTType.u8_type(), DynWinRTValue.from_i32(255), 255),
        (DynWinRTType.char16(), DynWinRTValue.from_i32(65535), 65535),
    ]
    for typ, value, expected, *lookup_keys in cases:
        from_vector, from_map, key_lookup = _collection_producer_round_trips(
            typ, value, lookup_keys[0] if lookup_keys else value
        )
        assert from_vector.to_number() == expected
        assert from_map.to_number() == expected
        assert key_lookup.to_number() == 0

    for typ, values in [
        (DynWinRTType.i8_type(), [-129, 128]),
        (DynWinRTType.u8_type(), [-1, 256, 257]),
        (DynWinRTType.char16(), [-1, 65536]),
    ]:
        for value in values:
            for create in _collection_producer_cases(typ, [DynWinRTValue.from_i32(value)]):
                with pytest.raises(OSError):
                    create()


def test_collection_producers_retain_direct_strings_and_nullable_references_with_expected_iid():
    ro_initialize(1)
    from_vector, from_map, key_lookup = _collection_producer_round_trips(
        DynWinRTType.hstring(), DynWinRTValue.from_hstring("owned \u03bb")
    )
    assert from_vector.to_string() == "owned \u03bb"
    assert from_map.to_string() == "owned \u03bb"
    assert key_lookup.to_number() == 0

    reference_type = DynWinRTType.parameterized(
        WinGUID.parse("61c17706-2d65-11e0-9ae8-d48564015472"),
        [DynWinRTType.u32_type()],
    )
    reference = DynWinRTType.register_interface(
        "CollectionBoundary.Reference", reference_type.iid()
    ).add_method("get_Value", DynWinRTMethodSig().add_out(DynWinRTType.u32_type()))
    for typ in [
        reference_type,
        DynWinRTType.interface(reference_type.iid()),
        DynWinRTType.object(),
    ]:
        source = DynWinRTValue.box_reference(
            DynWinRTValue.from_u32(17), DynWinRTType.u32_type()
        )
        items = [source, DynWinRTValue.null_value()]
        vector = DynWinRTValue.create_vector(items, typ)
        mapping = DynWinRTValue.create_map(
            [DynWinRTValue.from_i32(0), DynWinRTValue.from_i32(1)],
            items, DynWinRTType.i32_type(), typ,
        )
        source.release()
        try:
            vector_reader = _collection_vector_reader(typ)
            map_reader = _collection_map_reader(DynWinRTType.i32_type(), typ)
            for value in [
                _invoke_collection_reader(
                    vector_reader, vector, 6, [DynWinRTValue.from_u32(0)]
                ),
                _invoke_collection_reader(
                    map_reader, mapping, 6, [DynWinRTValue.from_i32(0)]
                ),
            ]:
                typed = value.cast(reference_type.iid())
                assert reference.method(6).invoke(typed, []).to_number() == 17
                typed.release()
                value.release()
            assert _invoke_collection_reader(
                vector_reader, vector, 6, [DynWinRTValue.from_u32(1)]
            ).is_null()
            assert _invoke_collection_reader(
                map_reader, mapping, 6, [DynWinRTValue.from_i32(1)]
            ).is_null()
        finally:
            vector.release()
            mapping.release()

    incompatible = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
    try:
        for value in [incompatible, DynWinRTValue.from_i32(17)]:
            for create in _collection_producer_cases(reference_type, [value]):
                with pytest.raises(OSError):
                    create()
    finally:
        incompatible.release()


def test_collection_producers_support_small_pod_structs_across_vectors_and_maps():
    cases = [
        ("CollectionBoundary.Byte", [DynWinRTType.u8_type()],
         "set_u8", "get_u8", 0, 201),
        ("CollectionBoundary.Short", [DynWinRTType.i16_type()],
         "set_i16", "get_i16", 0, -1234),
        ("CollectionBoundary.Int", [DynWinRTType.i32_type()],
         "set_i32", "get_i32", 0, 123456),
        ("Windows.Graphics.PointInt32", [DynWinRTType.i32_type()] * 2,
         "set_i32", "get_i32", 1, -42),
        *[(f"Windows.Foundation.{name}", [DynWinRTType.f32_type()] * 2,
           "set_f32", "get_f32", 1, 2.5) for name in ["Point", "Size"]],
    ]
    for name, fields, setter, getter, index, expected in cases:
        typ = DynWinRTType.struct_type(name, fields)
        value = DynWinRTStruct.create(typ)
        getattr(value, setter)(index, expected)
        for create in _collection_producer_cases(typ, []):
            col = create()
            assert not col.is_null()
            col.release()
        from_vector, from_map, key_lookup = _collection_producer_round_trips(
            typ, value.to_value()
        )
        assert getattr(from_vector.as_struct(), getter)(index) == expected
        assert getattr(from_map.as_struct(), getter)(index) == expected
        assert key_lookup.to_number() == 0


def test_collection_producers_support_large_pod_structs_across_vectors_and_maps():
    cases = [
        ("Windows.Graphics.RectInt32", [DynWinRTType.i32_type()] * 4,
         "set_i32", "get_i32", 3, 40),
        ("Windows.Foundation.Rect", [DynWinRTType.f32_type()] * 4,
         "set_f32", "get_f32", 3, 9.25),
        ("Windows.Devices.Geolocation.BasicGeoposition",
         [DynWinRTType.f64_type()] * 3, "set_f64", "get_f64", 2, 123.5),
        ("Windows.UI.Input.ManipulationDelta", [
            DynWinRTType.struct_type(
                "Windows.Foundation.Point", [DynWinRTType.f32_type()] * 2
            ),
            DynWinRTType.f32_type(), DynWinRTType.f32_type(), DynWinRTType.f32_type(),
        ], "set_f32", "get_f32", 3, -3.5),
    ]
    for name, fields, setter, getter, index, expected in cases:
        typ = DynWinRTType.struct_type(name, fields)
        for create in _collection_producer_cases(typ, []):
            col = create()
            assert not col.is_null()
            col.release()
        item = DynWinRTStruct.create(typ)
        getattr(item, setter)(index, expected)
        from_vector, from_map, key_lookup = _collection_producer_round_trips(
            typ, item.to_value()
        )
        assert getattr(from_vector.as_struct(), getter)(index) == expected
        assert getattr(from_map.as_struct(), getter)(index) == expected
        assert key_lookup.to_number() == 0


def test_collection_producers_support_floating_scalars_and_guids():
    guid_str = "9e365e57-48b2-4160-956f-c7385120bbfc"
    cases = [
        (DynWinRTType.f32_type(), DynWinRTValue.from_f32(1.5), lambda v: v.to_f64(), 1.5),
        (DynWinRTType.f64_type(), DynWinRTValue.from_f64(-2.25), lambda v: v.to_f64(), -2.25),
        (
            DynWinRTType.guid_type(),
            DynWinRTValue.from_guid(WinGUID.parse(guid_str)),
            lambda v: str(v.to_guid()),
            str(WinGUID.parse(guid_str)),
        ),
    ]
    for typ, value, reader, expected in cases:
        for create in _collection_producer_cases(typ, []):
            col = create()
            assert not col.is_null()
            col.release()
        from_vector, from_map, key_lookup = _collection_producer_round_trips(typ, value)
        assert reader(from_vector) == expected
        assert reader(from_map) == expected
        assert key_lookup.to_number() == 0


def test_collection_producers_support_64_bit_scalars_on_all_architectures():
    for typ, value in [
        (DynWinRTType.i64_type(), DynWinRTValue.from_i64(-123)),
        (DynWinRTType.u64_type(), DynWinRTValue.from_u64(123)),
    ]:
        from_vector, from_map, key_lookup = _collection_producer_round_trips(typ, value)
        assert from_vector.to_int() == value.to_int()
        assert from_map.to_int() == value.to_int()
        assert key_lookup.to_number() == 0
