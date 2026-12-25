# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""
End-to-end tests for the Python bindings using real WinRT APIs.

These tests exercise the full dynamic invocation pipeline:
  Python → PyO3 → dynwinrt core → libffi → COM vtable → WinRT API

Each test registers interface signatures, calls real WinRT methods, and
verifies the results against known expected values.

Requires: Windows 10/11 with standard SDK (no extra installs needed).
"""

import asyncio
from collections.abc import Coroutine, ItemsView, Mapping
from contextvars import ContextVar
import gc
import http.server
import sys
import threading
import time
from types import MappingProxyType
import weakref

import pytest

from dynwinrt import (
    DynWinRTType,
    DynWinRTMethodSig,
    DynWinRTValue,
    DynWinRTArray,
    DynWinRTStruct,
    projected_lifetime_scope,
    WinGUID,
    ro_initialize,
    unbox_object,
)
from dynwinrt.dynwinrt import (
    _DynWinRTAsyncWithProgress,
    _dynwinrt_track_projected,
    _dynwinrt_vector,
)

# Initialize WinRT once for the entire module
ro_initialize(1)


def test_file_io_write_lines_accepts_winrt_iterator(storage_sdk, tmp_path):
    class CustomIterableUri(storage_sdk.Uri):
        def __iter__(self):
            return iter(["custom", "lines"])

    async def run():
        path = tmp_path / "lines.txt"
        path.touch()
        file = await storage_sdk.StorageFile.get_file_from_path_async(str(path))
        vec = storage_sdk.IVector_String.create(["one", "two"])
        wrap = DynWinRTValue.from_hstring
        element = DynWinRTType.hstring()
        view = vec.get_view()
        assert _dynwinrt_vector(vec, wrap, element) is vec._obj
        assert _dynwinrt_vector(vec._obj, wrap, element) is vec._obj
        assert _dynwinrt_vector(view, wrap, element) is view._obj
        with pytest.raises(OSError) as mismatch:
            view._obj.cast(storage_sdk.IVector_String._dynwinrt_interface_iid)
        assert mismatch.value.winerror == -2147467262  # E_NOINTERFACE

        write = storage_sdk.FileIO.write_lines_async
        await write(file, vec.first())
        assert path.read_text(encoding="utf-8-sig").splitlines() == ["one", "two"]
        remaining = vec.first()
        assert next(remaining) == "one"
        await write(file, remaining)
        assert path.read_text(encoding="utf-8-sig").splitlines() == ["two"]
        assert list(remaining) == []
        await write(file, CustomIterableUri("https://example.org"))
        assert path.read_text(encoding="utf-8-sig").splitlines() == ["custom", "lines"]
        with pytest.raises(OSError) as error:
            await write(file, storage_sdk.Uri("https://example.org"))
        assert error.value.winerror == -2147467262  # E_NOINTERFACE

        native_map = storage_sdk.StringMap()
        native_map["key"] = "value"
        mapping = storage_sdk.IMap_String_String.create({"key": "value"})
        for source in (native_map, mapping, mapping.get_view()):
            await write(file, source)
            assert path.read_text(encoding="utf-8-sig").splitlines() == ["key"]

        path.write_bytes(b"keep")
        invalid = storage_sdk.IVector_String.create(["a\ud800b"])
        for source in (invalid, invalid.first()):
            with pytest.raises(OSError) as error:
                await write(file, source)
            assert error.value.winerror & 0xFFFFFFFF == 0x80070459
            assert path.read_bytes() == b"keep"

    with projected_lifetime_scope():
        asyncio.run(run())


def test_projected_string_map_reads_and_updates_preserve_utf16(storage_sdk):
    original, replacement = "a\ud800b", "a\ufffdb"
    expected = {"a": original, "b": replacement}
    with projected_lifetime_scope():
        source = storage_sdk.StringMap()
        source.update(expected)
        alias = storage_sdk.IMap_String_String.from_value(source._obj)
        copied = storage_sdk.IMap_String_String.create(expected)
        for mapping in (source, alias, alias.get_view(), copied):
            assert mapping.lookup("a") == mapping["a"] == mapping.get("a") == original
            assert dict(mapping.items()) == expected
            assert {pair.key: pair.value for pair in mapping.first()} == expected
            assert set(mapping.values()) == set(expected.values())
            assert mapping == expected
            assert mapping != dict.fromkeys(expected, replacement)

        observable = storage_sdk.IObservableMap_String_String.from_value(source._obj)
        for other in (
            source, source.items(), alias, alias.items(), observable, MappingProxyType(source)
        ):
            source.update(other)
            assert alias.lookup("a").encode("utf-16-le", "surrogatepass") == b"a\0\0\xd8b\0"
            assert source == expected
        source.update(alias.get_view())
        source.update(alias.get_view().items())
        assert source == expected
        dest = storage_sdk.StringMap()
        dest.update(source.items())
        assert dest == expected


def test_string_map_update_snapshots_keys_and_values_as_pairs(storage_sdk):
    with projected_lifetime_scope():
        mapping = storage_sdk.StringMap()
        mapping.update(ab="ef", cd="gh")
        mapping.update(mapping.values())
        assert mapping == {"ab": "ef", "cd": "gh", "e": "f", "g": "h"}
        mapping.clear()
        mapping.update(ab="ef", cd="gh")
        mapping.update(mapping.keys())
        assert mapping == {"ab": "ef", "cd": "gh", "a": "b", "c": "d"}


def test_projected_string_vector_bulk_reads_preserve_utf16(storage_sdk):
    strings = ["a\ud800b", "a\ufffdb", "\ufeff\U0001f600\0\udfff"]
    with projected_lifetime_scope():
        vector = storage_sdk.IVector_String.create(strings)
        for sequence in (vector, vector.get_view()):
            assert sequence.get_at(0) == sequence.first().current == strings[0]
            assert sequence.get_many(0, [""] * len(strings)) == strings
            assert sequence.first().get_many([""] * len(strings)) == strings
            assert list(sequence.first()) == strings
        vector.replace_all(vector.get_many(0, [""] * len(strings)))
        for index, value in enumerate(strings):
            assert vector.index_of(value) == (index, True)
        assert DynWinRTArray.from_string_values(strings).to_string_list() == strings
        assert DynWinRTValue.from_hstring(strings[0]).to_string() == strings[1]


@pytest.mark.parametrize("name", ["PropertySet", "ValueSet"])
def test_object_maps_snapshot_live_update_sources(storage_sdk, name):
    from dynwinrt.values import object_value_view

    with projected_lifetime_scope():
        mapping = getattr(storage_sdk, name)()
        view = object_value_view(mapping)
        expected = {"a\ud800b": "one", "a\ufffdb": "two"}
        view.update(expected)
        alias = storage_sdk.IMap_String_Object.from_value(mapping._obj)
        for source in (mapping, mapping.items(), alias, alias.items()):
            mapping.update(source)
            assert view == expected
        for source in (mapping, view, view.items(), object_value_view(alias), alias.items()):
            view.update(source)
            assert view == expected


@pytest.mark.parametrize("name", ["PropertySet", "ValueSet"])
def test_object_view_updates_copy_original_boxes(storage_sdk, name):
    from dynwinrt.values import object_value_view

    with projected_lifetime_scope():
        mapping = getattr(storage_sdk, name)()
        strings = ["a\ud800b", "a\ufffdb"]
        factory = storage_sdk.PropertyValue
        read = storage_sdk.IPropertyValue.from_value
        array = factory.create_string_array(strings)
        boxes = {
            "a": factory.create_string(strings[0]),
            "b": factory.create_string(strings[1]),
            "array": array,
            "nested": factory.create_inspectable_array([array]),
        }
        mapping.update(boxes)
        view = object_value_view(mapping, preserve_type=True)
        alias = storage_sdk.IMap_String_Object.from_value(mapping._obj)
        for source in (
            view, view.items(), MappingProxyType(view), object_value_view(alias),
            mapping, mapping.items(), MappingProxyType(mapping),
        ):
            view.update(source)
            for key, box in boxes.items():
                assert mapping[key].identity_raw() == box.identity_raw()
        view.update(object_value_view(alias.get_view()))
        dest = object_value_view(getattr(storage_sdk, name)())
        dest.update(view.items(), extra="converted")
        assert dest["extra"] == "converted"
        for raw in (mapping, dest.raw):
            assert [read(raw[key]).get_string() for key in ("a", "b")] == strings
            assert read(raw["array"]).get_string_array() == strings
            nested = read(raw["nested"]).get_inspectable_array()
            assert read(nested[0]).get_string_array() == strings


def test_object_view_update_respects_custom_items_and_transformed_mappings(storage_sdk):
    from dynwinrt.values import object_value_view

    class OnlyA(ItemsView):
        def __iter__(self):
            for key, value in super().__iter__():
                if key == "a":
                    yield key, value

    class Transformed(Mapping):
        def __getitem__(self, key):
            return source[key].upper()

        def __iter__(self):
            return iter(source)

        def __len__(self):
            return len(source)

        def keys(self):
            return source.keys()

    with projected_lifetime_scope():
        source = object_value_view(storage_sdk.PropertySet())
        source.update(a="copy", b="omit")
        dest = object_value_view(storage_sdk.ValueSet())
        dest["b"] = "keep"
        dest.update(OnlyA(source))
        assert dest == {"a": "copy", "b": "keep"}
        source.update(MappingProxyType(Transformed()))
        assert source == {"a": "COPY", "b": "OMIT"}


def test_object_view_keys_and_values_still_supply_iterable_pairs(storage_sdk):
    from dynwinrt.values import object_value_view

    with projected_lifetime_scope():
        source = object_value_view(storage_sdk.PropertySet())
        source.update(ab="cd")
        dest = object_value_view(storage_sdk.ValueSet())
        dest.update(source.keys())
        dest.update(source.values())
        assert dest == {"a": "b", "c": "d"}


def test_map_update_streams_unrelated_iterables(storage_sdk):
    with projected_lifetime_scope():
        mapping = storage_sdk.StringMap()

        def pairs():
            yield "a", "first"
            assert mapping["a"] == "first"
            yield "b", None
            pytest.fail("update read past a failed write")

        with pytest.raises(TypeError):
            mapping.update(pairs())
        assert mapping == {"a": "first"}


def test_native_iterator_copies_preserve_remaining_utf16(storage_sdk):
    vector = storage_sdk.IVector_String
    with projected_lifetime_scope():
        source = vector.create(["skip", "a\ud800b"])
        cursor = source.first()
        assert next(cursor) == "skip"
        copied = vector.create(cursor)
        assert copied.index_of("a\ud800b") == (0, True)
        assert not copied.index_of("a\ufffdb")[1]
        copied.replace_all(cursor)
        assert len(copied) == 0
        copied.replace_all(source.first())
        assert copied.index_of("a\ud800b") == (1, True)
        assert not copied.index_of("a\ufffdb")[1]

        # The legacy IIterable helper cannot infer a different source type.
        cursor = source.first()
        with pytest.raises(OSError) as mismatch:
            _dynwinrt_vector(cursor, DynWinRTValue.from_u32, DynWinRTType.u32_type())
        assert mismatch.value.winerror == -2147467262
        assert next(cursor) == "skip"
        cursor._obj.release()
        with pytest.raises(RuntimeError, match="released"):
            vector.create(cursor)


# ======================================================================
# Helper: register an interface and add named methods in one go
# ======================================================================

def _register(name, iid_str, methods):
    """
    Register an interface and add methods.
    
    methods: list of (name, [in_types], [out_types])
    Returns (interface_type, {name: method_handle})
    """
    iid = WinGUID.parse(iid_str)
    itype = DynWinRTType.register_interface(name, iid)
    for mname, ins, outs in methods:
        sig = DynWinRTMethodSig()
        for t in ins:
            sig = sig.add_in(t)
        for t in outs:
            sig = sig.add_out(t)
        itype = itype.add_method(mname, sig)
    handles = {}
    for mname, _, _ in methods:
        handles[mname] = itype.method_by_name(mname)
    return itype, iid, handles


def _start_progress_server():
    payload = ("dynwinrt-struct-progress-" * 16_384).encode()

    class Handler(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def do_GET(self):
            self.send_response(200)
            self.send_header("Content-Length", str(len(payload)))
            self.send_header("Content-Type", "text/plain; charset=utf-8")
            self.send_header("Connection", "close")
            self.end_headers()
            try:
                for offset in range(0, len(payload), 8_192):
                    self.wfile.write(payload[offset : offset + 8_192])
                    self.wfile.flush()
                    time.sleep(0.005)
            except (BrokenPipeError, ConnectionResetError):
                pass
            self.close_connection = True

        def log_message(self, _format, *_args):
            pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    host, port = server.server_address
    return server, thread, payload.decode(), f"http://{host}:{port}/progress"


# ======================================================================
# 1. XmlDocument — void methods, object returns, string properties
# ======================================================================

class TestXmlDocument:
    """
    Tests: XmlDocument.new() → LoadXml(hstring) → DocumentElement() → IXmlNode
    Exercises: activation (parameterless ctor), void method, object return,
    string getters via different interfaces on the same object (QI/cast).
    """

    # IIDs
    IXMLDOCUMENT_IID = "f7f3a506-1e87-42d6-bcfb-b8c809fa5494"
    IXMLDOCUMENTIO_IID = "6cd0e74e-ee65-4489-9ebf-ca43e87ba637"
    IXMLNODE_IID = "1c741d59-2122-47d5-a856-83f3d4214875"
    IXMLNODESERIALIZER_IID = "5cc5b382-e6dd-4991-abef-06d8d2e7bd0c"
    IXMLELEMENT_IID = "2dfb8a1f-6b10-4ef8-9f83-efcce8faec37"

    def _setup_interfaces(self):
        hstring = DynWinRTType.hstring()
        obj = DynWinRTType.object()

        # IXmlDocument: [6] Doctype, [7] Implementation, [8] DocumentElement, ...
        _, doc_iid, doc_h = _register("E2E_IXmlDocument", self.IXMLDOCUMENT_IID, [
            ("Doctype", [], [obj]),           # [6]
            ("Implementation", [], [obj]),    # [7]
            ("DocumentElement", [], [obj]),   # [8]
        ])

        # IXmlDocumentIO: [6] LoadXml(hstring) → void
        _, docio_iid, docio_h = _register("E2E_IXmlDocumentIO", self.IXMLDOCUMENTIO_IID, [
            ("LoadXml", [hstring], []),       # [6]
        ])

        # IXmlNode: [6..9] NodeValue, SetNodeValue, NodeType, NodeName
        _, node_iid, node_h = _register("E2E_IXmlNode", self.IXMLNODE_IID, [
            ("NodeValue", [], [obj]),         # [6]
            ("SetNodeValue", [obj], []),      # [7]
            ("NodeType", [], [DynWinRTType.i32_type()]),  # [8] enum as i32
            ("NodeName", [], [hstring]),      # [9]
        ])

        # IXmlNodeSerializer: [6] GetXml, [7] InnerText
        _, serializer_iid, serializer_h = _register("E2E_IXmlNodeSerializer", self.IXMLNODESERIALIZER_IID, [
            ("GetXml", [], [hstring]),        # [6]
            ("InnerText", [], [hstring]),     # [7]
        ])

        # IXmlElement: [6] TagName, [7] GetAttribute(hstring) → hstring
        _, elem_iid, elem_h = _register("E2E_IXmlElement", self.IXMLELEMENT_IID, [
            ("TagName", [], [hstring]),                     # [6]
            ("GetAttribute", [hstring], [hstring]),         # [7]
        ])

        return {
            "doc_iid": doc_iid, "doc_h": doc_h,
            "docio_iid": docio_iid, "docio_h": docio_h,
            "node_iid": node_iid, "node_h": node_h,
            "serializer_iid": serializer_iid, "serializer_h": serializer_h,
            "elem_iid": elem_iid, "elem_h": elem_h,
        }

    def test_load_xml_and_read_properties(self):
        """Create XmlDocument, LoadXml, read DocumentElement properties."""
        ctx = self._setup_interfaces()

        # Activate XmlDocument (parameterless constructor → IActivationFactory.ActivateInstance)
        factory = DynWinRTValue.activation_factory("Windows.Data.Xml.Dom.XmlDocument")
        doc = factory.activate()

        # Cast to IXmlDocumentIO and call LoadXml (void method)
        doc_io = doc.cast(ctx["docio_iid"])
        ctx["docio_h"]["LoadXml"].invoke(doc_io, [DynWinRTValue.from_hstring('<root attr="val">hello world</root>')])

        # Cast to IXmlDocument and call DocumentElement → object
        doc_cast = doc.cast(ctx["doc_iid"])
        elem_obj = ctx["doc_h"]["DocumentElement"].invoke(doc_cast, [])

        # Cast element to IXmlNode and read NodeName
        elem_node = elem_obj.cast(ctx["node_iid"])
        assert ctx["node_h"]["NodeName"].get_string(elem_node) == "root"

        # Cast element to IXmlNodeSerializer and read InnerText and GetXml
        elem_ser = elem_obj.cast(ctx["serializer_iid"])
        assert ctx["serializer_h"]["InnerText"].get_string(elem_ser) == "hello world"
        xml = ctx["serializer_h"]["GetXml"].get_string(elem_ser)
        assert "hello world" in xml
        assert "root" in xml

    def test_element_tag_name_and_attribute(self):
        """Read TagName and GetAttribute via IXmlElement."""
        ctx = self._setup_interfaces()

        factory = DynWinRTValue.activation_factory("Windows.Data.Xml.Dom.XmlDocument")
        doc = factory.activate()

        doc_io = doc.cast(ctx["docio_iid"])
        ctx["docio_h"]["LoadXml"].invoke(doc_io, [DynWinRTValue.from_hstring('<item id="42">content</item>')])

        doc_cast = doc.cast(ctx["doc_iid"])
        elem_obj = ctx["doc_h"]["DocumentElement"].invoke(doc_cast, [])

        # IXmlElement.TagName
        elem_cast = elem_obj.cast(ctx["elem_iid"])
        assert ctx["elem_h"]["TagName"].get_string(elem_cast) == "item"

        # IXmlElement.GetAttribute("id")
        attr_result = ctx["elem_h"]["GetAttribute"].invoke(elem_cast, [DynWinRTValue.from_hstring("id")])
        assert attr_result.to_string() == "42"


# ======================================================================
# 2. Geopoint — struct input/output (3×f64 BasicGeoposition)
# ======================================================================

class TestGeopoint:
    """
    Tests: Create Geopoint from struct → read Position struct back.
    Exercises: struct as in-parameter, struct as out-parameter, f64 fields.
    """

    IGEOPOINTFACTORY_IID = "db6b8d33-76bd-4e30-8af7-a844dc37b7a0"
    IGEOPOINT_IID = "6bfa00eb-e56e-49bb-9caf-cbaa78a8bcef"

    def _geo_struct_type(self):
        """BasicGeoposition: { Latitude: f64, Longitude: f64, Altitude: f64 }"""
        f64 = DynWinRTType.f64_type()
        return DynWinRTType.struct_type("E2E_BasicGeoposition", [f64, f64, f64])

    def test_direct_struct_arguments(self):
        geo = self._geo_struct_type()
        _, iid, factory_methods = _register("E2E_IGeopointFactory", self.IGEOPOINTFACTORY_IID, [
            ("Create", [geo], [DynWinRTType.object()]),
        ])
        _, gp_iid, methods = _register("E2E_IGeopoint", self.IGEOPOINT_IID, [
            ("get_Position", [], [geo]),
        ])
        name = "Windows.Devices.Geolocation.Geopoint"
        create = factory_methods["Create"]
        bound = create.bind_factory(name, iid)
        coords = (47.643, -122.131, 100.0)
        with projected_lifetime_scope():
            factory = DynWinRTValue.activation_factory(name).cast(iid)
            for arg in (coords, DynWinRTStruct.from_fields(geo, coords)):
                for point in (create.invoke(factory, [arg]), create.invoke_all(factory, [arg])[0],
                              bound.invoke([arg]), bound.invoke_all([arg])[0]):
                    position = methods["get_Position"].invoke(point.cast(gp_iid), [])
                    assert position.to_struct_fields() == pytest.approx(coords)
            other = DynWinRTType.struct_type("Batch.Other", [DynWinRTType.f64_type()] * 3)
            with pytest.raises(TypeError, match="argument 0"):
                bound.invoke([DynWinRTStruct.from_fields(other, coords)])
            with pytest.raises(ValueError, match="requires 3"):
                create.invoke(factory, [coords[:2]])
            with pytest.raises(TypeError, match="field 1"):
                bound.invoke_all([(0, None, 0)])
            with pytest.raises(TypeError):
                bound.invoke([list(coords)])
            released = DynWinRTStruct.from_fields(geo, coords)
            released.release()
            with pytest.raises(RuntimeError, match="released"):
                create.invoke(factory, [released])

            async def check_scope_owner():
                # Scope ownership must be checked even before packing invalid input.
                with pytest.raises(RuntimeError, match="different thread"):
                    await asyncio.to_thread(bound.invoke, [coords[:2]])
                with pytest.raises(RuntimeError, match="different thread"):
                    await asyncio.to_thread(create.invoke_all, factory, [coords[:2]])

            asyncio.run(check_scope_owner())

    def test_create_geopoint_and_read_position(self):
        """Round-trip: create Geopoint from struct, read struct back."""
        geo_type = self._geo_struct_type()
        obj_type = DynWinRTType.object()

        # Register IGeopointFactory: [6] Create(BasicGeoposition) → Geopoint
        _, factory_iid, factory_h = _register("E2E_IGeopointFactory", self.IGEOPOINTFACTORY_IID, [
            ("Create", [geo_type], [obj_type]),
        ])

        # Register IGeopoint: [6] Position → BasicGeoposition
        _, gp_iid, gp_h = _register("E2E_IGeopoint", self.IGEOPOINT_IID, [
            ("get_Position", [], [geo_type]),
        ])

        # Create struct with known values
        geo_struct = DynWinRTStruct.create(geo_type)
        geo_struct.set_f64(0, 47.643)     # Latitude
        geo_struct.set_f64(1, -122.131)   # Longitude
        geo_struct.set_f64(2, 100.0)      # Altitude

        # Get factory and create Geopoint
        factory = DynWinRTValue.activation_factory("Windows.Devices.Geolocation.Geopoint")
        factory_cast = factory.cast(factory_iid)
        geopoint = factory_h["Create"].invoke(factory_cast, [geo_struct.to_value()])

        # Cast to IGeopoint and read Position
        gp_cast = geopoint.cast(gp_iid)
        position_val = gp_h["get_Position"].invoke(gp_cast, [])

        # The result is a struct value — extract it
        assert position_val.is_struct()
        pos = position_val.as_struct()
        assert abs(pos.get_f64(0) - 47.643) < 1e-6     # Latitude
        assert abs(pos.get_f64(1) - (-122.131)) < 1e-6  # Longitude
        assert abs(pos.get_f64(2) - 100.0) < 1e-6       # Altitude

    def test_geopoint_different_coordinates(self):
        """Verify with different coordinates (0,0,0 — null island)."""
        geo_type = self._geo_struct_type()

        _, factory_iid, factory_h = _register("E2E_IGeopointFactory2", self.IGEOPOINTFACTORY_IID, [
            ("Create", [geo_type], [DynWinRTType.object()]),
        ])
        _, gp_iid, gp_h = _register("E2E_IGeopoint2", self.IGEOPOINT_IID, [
            ("get_Position", [], [geo_type]),
        ])

        geo_struct = DynWinRTStruct.create(geo_type)
        geo_struct.set_f64(0, 0.0)
        geo_struct.set_f64(1, 0.0)
        geo_struct.set_f64(2, 0.0)

        factory = DynWinRTValue.activation_factory("Windows.Devices.Geolocation.Geopoint")
        geopoint = factory_h["Create"].invoke(factory.cast(factory_iid), [geo_struct.to_value()])

        pos = gp_h["get_Position"].invoke(geopoint.cast(gp_iid), [])
        s = pos.as_struct()
        assert abs(s.get_f64(0)) < 1e-6
        assert abs(s.get_f64(1)) < 1e-6
        assert abs(s.get_f64(2)) < 1e-6


# ======================================================================
# 3. PropertyValue — scalar boxing/unboxing + array pass/receive
# ======================================================================

class TestPropertyValue:
    """
    Tests: Create PropertyValue from scalars and arrays, read back values.
    Exercises: i32, f64, bool, hstring boxing, array pass-in, array receive.
    """

    IPVSTATICS_IID = "629bdbc8-d932-4ff4-96b9-8d96c5c1e858"
    IPV_IID = "4bd682dd-7554-40e9-9a9b-82654ede7e62"

    def _setup(self):
        obj = DynWinRTType.object()
        i32 = DynWinRTType.i32_type()
        f64 = DynWinRTType.f64_type()
        bool_t = DynWinRTType.bool_type()
        hstr = DynWinRTType.hstring()

        # Bind only the slots under test without publishing partial tables
        # under the same IIDs as the generated PropertyValue projection.
        statics_iid = WinGUID.parse(self.IPVSTATICS_IID)
        pv_iid = WinGUID.parse(self.IPV_IID)
        statics_h = {
            name: DynWinRTMethodSig().add_in(arg).add_out(obj)._bind_slot(slot)
            for name, slot, arg in (
                ("CreateInt32", 10, i32),
                ("CreateInt64", 12, DynWinRTType.i64_type()),
                ("CreateDouble", 15, f64),
                ("CreateChar16", 16, DynWinRTType.char16()),
                ("CreateBoolean", 17, bool_t),
                ("CreateString", 18, hstr),
                ("CreateDateTime", 21, DynWinRTType.struct_type(
                    "Windows.Foundation.DateTime", [DynWinRTType.i64_type()]
                )),
                ("CreateUInt8Array", 26, DynWinRTType.array_type(DynWinRTType.u8_type())),
                ("CreateInt32Array", 29, DynWinRTType.array_type(i32)),
                ("CreateChar16Array", 35, DynWinRTType.array_type(DynWinRTType.char16())),
            )
        }
        pv_h = {
            name: DynWinRTMethodSig().add_out(result)._bind_slot(slot)
            for name, slot, result in (
                ("get_IsNumericScalar", 7, bool_t),
                ("GetInt32", 11, i32),
                ("GetDouble", 16, f64),
                ("GetBoolean", 18, bool_t),
                ("GetString", 19, hstr),
            )
        }

        factory = DynWinRTValue.activation_factory("Windows.Foundation.PropertyValue")
        factory_cast = factory.cast(statics_iid)
        return statics_h, pv_iid, pv_h, factory_cast

    def test_create_and_get_int32(self):
        """Box an i32 and unbox it back."""
        statics_h, pv_iid, pv_h, factory = self._setup()
        pv = statics_h["CreateInt32"].invoke(factory, [DynWinRTValue.from_i32(42)])
        pv_cast = pv.cast(pv_iid)
        assert pv_h["GetInt32"].get_i32(pv_cast) == 42

    def test_create_and_get_double(self):
        """Box an f64 and unbox it back."""
        statics_h, pv_iid, pv_h, factory = self._setup()
        pv = statics_h["CreateDouble"].invoke(factory, [DynWinRTValue.from_f64(3.14159)])
        pv_cast = pv.cast(pv_iid)
        result = pv_h["GetDouble"].invoke(pv_cast, [])
        assert abs(result.to_float() - 3.14159) < 1e-10

    def test_create_and_get_boolean(self):
        """Box a bool and unbox it back."""
        statics_h, pv_iid, pv_h, factory = self._setup()
        pv = statics_h["CreateBoolean"].invoke(factory, [DynWinRTValue.from_bool(True)])
        pv_cast = pv.cast(pv_iid)
        assert pv_h["GetBoolean"].get_bool(pv_cast) is True

    def test_create_and_get_string(self):
        """Box a string and unbox it back."""
        statics_h, pv_iid, pv_h, factory = self._setup()
        pv = statics_h["CreateString"].invoke(factory, [DynWinRTValue.from_hstring("hello dynwinrt")])
        pv_cast = pv.cast(pv_iid)
        assert pv_h["GetString"].get_string(pv_cast) == "hello dynwinrt"

    def test_explicit_unbox_object_for_device_property_values(self):
        statics_h, _, _, factory = self._setup()
        boxed_string = statics_h["CreateString"].invoke(
            factory, [DynWinRTValue.from_hstring("BLE Device")]
        )
        boxed_int64 = statics_h["CreateInt64"].invoke(
            factory, [DynWinRTValue.from_i64(-(2**63))]
        )
        boxed_char = statics_h["CreateChar16"].invoke(
            factory, [DynWinRTValue.from_u16(0xD800)]
        )
        boxed_bytes = statics_h["CreateUInt8Array"].invoke(
            factory,
            [DynWinRTArray.from_u8_values([0, 1, 127, 255]).to_value()],
        )
        boxed_ints = statics_h["CreateInt32Array"].invoke(
            factory,
            [DynWinRTArray.from_i32_values([-1, 0, 42]).to_value()],
        )
        boxed_chars = statics_h["CreateChar16Array"].invoke(
            factory,
            [DynWinRTArray.from_u16_values([0xD800, 0x61]).to_value()],
        )

        assert unbox_object(boxed_string) == "BLE Device"
        assert unbox_object(boxed_int64) == -(2**63)
        assert ord(unbox_object(boxed_char)) == 0xD800
        assert unbox_object(boxed_bytes) == bytes([0, 1, 127, 255])
        assert unbox_object(boxed_ints) == [-1, 0, 42]
        assert [ord(value) for value in unbox_object(boxed_chars)] == [
            0xD800,
            0x61,
        ]
        assert unbox_object(None) is None
        assert unbox_object(DynWinRTValue.null_value()) is None

        uri_factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
        identity = uri_factory.identity_raw()
        assert unbox_object(uri_factory) is uri_factory
        assert uri_factory.identity_raw() == identity

        date_time = DynWinRTStruct.create(
            DynWinRTType.struct_type(
                "Windows.Foundation.DateTime", [DynWinRTType.i64_type()]
            )
        )
        date_time.set_i64(0, 0)
        boxed_date_time = statics_h["CreateDateTime"].invoke(
            factory, [date_time.to_value()]
        )
        from datetime import datetime, timezone

        # DateTime is supported now: tick 0 is 1601-01-01 UTC.
        assert unbox_object(boxed_date_time) == datetime(1601, 1, 1, tzinfo=timezone.utc)

        key_type = DynWinRTType.hstring()
        object_type = DynWinRTType.object()
        properties = DynWinRTValue.create_map(
            [DynWinRTValue.from_hstring("System.Devices.DeviceInstanceId")],
            [boxed_string],
            key_type,
            object_type,
        )
        map_type = DynWinRTType.parameterized(
            WinGUID.parse("3c2925fe-8519-45c1-aa79-197b6718c1c1"),
            [key_type, object_type],
        )
        map_interface = DynWinRTType.register_interface(
            "IMap_String_Object_UnboxTest", map_type.iid()
        ).add_method(
            "Lookup",
            DynWinRTMethodSig().add_in(key_type).add_out(object_type),
        )
        device_property = map_interface.method_by_name("Lookup").invoke(
            properties.cast(map_type.iid()),
            [DynWinRTValue.from_hstring("System.Devices.DeviceInstanceId")],
        )
        assert unbox_object(device_property) == "BLE Device"
        assert unbox_object(boxed_string) == "BLE Device"

    def test_is_numeric_scalar(self):
        """IsNumericScalar returns False for both int and string PropertyValues
        (this matches the actual Windows API behavior)."""
        statics_h, pv_iid, pv_h, factory = self._setup()
        
        pv_int = statics_h["CreateInt32"].invoke(factory, [DynWinRTValue.from_i32(1)])
        assert pv_h["get_IsNumericScalar"].get_bool(pv_int.cast(pv_iid)) is False
        
        pv_str = statics_h["CreateString"].invoke(factory, [DynWinRTValue.from_hstring("x")])
        assert pv_h["get_IsNumericScalar"].get_bool(pv_str.cast(pv_iid)) is False


# ======================================================================
# 4. Buffer — u32 getters/setters, simple object lifecycle
# ======================================================================

class TestBuffer:
    """
    Tests: Create Buffer(capacity) → read Capacity, Length → set Length.
    Exercises: u32 return, void setter, property round-trip.
    """

    IBUFFERFACTORY_IID = "71af914d-c10f-484b-bc50-14bc623b3a27"
    IBUFFER_IID = "905a0fe0-bc53-11df-8c49-001e4fc686da"

    def _setup(self):
        u32 = DynWinRTType.u32_type()
        obj = DynWinRTType.object()

        _, factory_iid, factory_h = _register("E2E_IBufferFactory", self.IBUFFERFACTORY_IID, [
            ("Create", [u32], [obj]),             # [6]
        ])

        _, buf_iid, buf_h = _register("E2E_IBuffer", self.IBUFFER_IID, [
            ("get_Capacity", [], [u32]),           # [6]
            ("get_Length", [], [u32]),              # [7]
            ("put_Length", [u32], []),              # [8]
        ])

        factory = DynWinRTValue.activation_factory("Windows.Storage.Streams.Buffer")
        factory_cast = factory.cast(factory_iid)
        return factory_h, buf_iid, buf_h, factory_cast

    def test_create_buffer_and_read_capacity(self):
        """Create buffer with capacity 1024, verify Capacity=1024."""
        factory_h, buf_iid, buf_h, factory = self._setup()
        buf = factory_h["Create"].invoke(factory, [DynWinRTValue.from_u32(1024)])
        buf_cast = buf.cast(buf_iid)
        
        cap = buf_h["get_Capacity"].invoke(buf_cast, [])
        assert cap.to_int() == 1024

    def test_buffer_length_default_zero(self):
        """New buffer should have Length=0."""
        factory_h, buf_iid, buf_h, factory = self._setup()
        buf = factory_h["Create"].invoke(factory, [DynWinRTValue.from_u32(512)])
        buf_cast = buf.cast(buf_iid)
        
        length = buf_h["get_Length"].invoke(buf_cast, [])
        assert length.to_int() == 0

    def test_buffer_set_length(self):
        """Set length and read back."""
        factory_h, buf_iid, buf_h, factory = self._setup()
        buf = factory_h["Create"].invoke(factory, [DynWinRTValue.from_u32(1024)])
        buf_cast = buf.cast(buf_iid)

        # Set length to 512
        buf_h["put_Length"].invoke(buf_cast, [DynWinRTValue.from_u32(512)])

        # Read back
        length = buf_h["get_Length"].invoke(buf_cast, [])
        assert length.to_int() == 512

    def test_buffer_multiple_sizes(self):
        """Create buffers with different sizes."""
        factory_h, buf_iid, buf_h, factory = self._setup()
        
        for size in [0, 1, 100, 4096, 65536]:
            buf = factory_h["Create"].invoke(factory, [DynWinRTValue.from_u32(size)])
            buf_cast = buf.cast(buf_iid)
            cap = buf_h["get_Capacity"].invoke(buf_cast, [])
            assert cap.to_int() == size, f"Expected capacity {size}, got {cap.to_int()}"


# ======================================================================
# 5. HttpClient — struct-valued async progress with nested IReference
# ======================================================================

class TestHttpProgress:
    def test_struct_progress_survives_asyncio_dispatch(self):
        u64 = DynWinRTType.u64_type()
        progress_stage = DynWinRTType.enum_type("Windows.Web.Http.HttpProgressStage")
        reference_u64 = DynWinRTType.parameterized(
            WinGUID.parse("61c17706-2d65-11e0-9ae8-d48564015472"),
            [u64],
        )
        http_progress = DynWinRTType.struct_type(
            "Windows.Web.Http.HttpProgress",
            [
                progress_stage,
                u64,
                reference_u64,
                u64,
                reference_u64,
                DynWinRTType.u32_type(),
            ],
        )
        reference = DynWinRTType.register_interface(
            "IReference_UInt64_StructProgressTest",
            reference_u64.iid(),
        ).add_method("get_Value", DynWinRTMethodSig().add_out(u64))

        activation_iid = WinGUID.parse("00000035-0000-0000-c000-000000000046")
        activation = DynWinRTType.register_interface(
            "IActivationFactoryStructProgressTest",
            activation_iid,
        ).add_method(
            "ActivateInstance",
            DynWinRTMethodSig().add_out(DynWinRTType.object()),
        )
        client = activation.method(6).invoke(
            DynWinRTValue.activation_factory("Windows.Web.Http.HttpClient").cast(
                activation_iid
            ),
            [],
        )

        client_iid = WinGUID.parse("7fda1151-3574-4880-a8ba-e6b1e0061f3d")
        client_type = DynWinRTType.register_interface(
            "IHttpClientStructProgressTest",
            client_iid,
        )
        for name in (
            "DeleteAsync",
            "GetAsync",
            "GetWithOptionAsync",
            "GetBufferAsync",
            "GetInputStreamAsync",
        ):
            client_type = client_type.add_method(name, DynWinRTMethodSig())
        client_type = client_type.add_method(
            "GetStringAsync",
            DynWinRTMethodSig()
            .add_in(DynWinRTType.object())
            .add_out(
                DynWinRTType.i_async_operation_with_progress(
                    DynWinRTType.hstring(),
                    http_progress,
                )
            ),
        )

        uri_factory_iid = WinGUID.parse("44a9796f-723e-4fdf-a218-033e75b0c084")
        uri_factory = DynWinRTType.register_interface(
            "IUriRuntimeClassFactoryStructProgressTest",
            uri_factory_iid,
        ).add_method(
            "CreateUri",
            DynWinRTMethodSig()
            .add_in(DynWinRTType.hstring())
            .add_out(DynWinRTType.object()),
        )

        server, thread, payload, url = _start_progress_server()
        try:
            uri = uri_factory.method(6).invoke(
                DynWinRTValue.activation_factory("Windows.Foundation.Uri").cast(
                    uri_factory_iid
                ),
                [DynWinRTValue.from_hstring(url)],
            )
            def create_operation(target=uri):
                return client_type.method(11).invoke(client.cast(client_iid), [target])

            class GeneratedStyleProjection:
                def __init__(self, value):
                    self._obj = value
                    _dynwinrt_track_projected(self, "GeneratedStyleProgress")

            raw_progress_threads = []
            progress_marker = ContextVar(
                "dynwinrt_test_raw_progress_marker",
                default=None,
            )
            raw_progress_markers = []
            unraisable = []
            previous_unraisablehook = sys.unraisablehook
            owner_thread = threading.get_ident()
            marker_token = progress_marker.set("captured")
            try:
                sys.unraisablehook = unraisable.append
                with projected_lifetime_scope():
                    raw_uri = uri_factory.method(6).invoke(
                        DynWinRTValue.activation_factory(
                            "Windows.Foundation.Uri"
                        ).cast(uri_factory_iid),
                        [DynWinRTValue.from_hstring(f"{url}?raw-progress=1")],
                    )
                    raw_operation = create_operation(raw_uri)

                    def raw_progress(value):
                        progress = value.as_struct()
                        projection = GeneratedStyleProjection(
                            DynWinRTValue.from_i32(progress.get_i32(0))
                        )
                        assert not projection._obj.is_null()
                        raw_progress_threads.append(threading.get_ident())
                        raw_progress_markers.append(progress_marker.get())

                    raw_operation.on_progress(raw_progress)
                    raw_result = raw_operation.wait()
                    raw_body = raw_result.to_string()
                    raw_result.release()
                    raw_operation.release()
                    raw_uri.release()
            finally:
                progress_marker.reset(marker_token)
                sys.unraisablehook = previous_unraisablehook

            assert raw_body == payload
            assert raw_progress_threads
            assert all(thread != owner_thread for thread in raw_progress_threads)
            assert all(marker == "captured" for marker in raw_progress_markers)
            assert not unraisable

            operation = create_operation()

            async def run_operation():
                snapshots = []

                def convert_progress(value):
                    progress = value.as_struct()
                    total_value = progress.get_object(4)
                    total = (
                        None
                        if total_value.is_null()
                        else reference.method(6).invoke(total_value, []).to_u64()
                    )
                    return {
                        "stage": progress.get_i32(0),
                        "bytes_received": progress.get_u64(3),
                        "total_bytes_to_receive": total,
                        "retries": progress.get_u32(5),
                    }

                projected = _DynWinRTAsyncWithProgress(
                    operation,
                    lambda value: value.to_string(),
                    convert_progress,
                )
                projected.progress(snapshots.append)
                assert isinstance(projected, Coroutine)
                body = await asyncio.create_task(projected)
                await asyncio.sleep(0.05)

                cancel_raw = create_operation()
                cancel_projected = _DynWinRTAsyncWithProgress(
                    cancel_raw,
                    lambda value: value.to_string(),
                    convert_progress,
                )
                progress_seen = asyncio.Event()

                class ProgressObserver:
                    def __call__(self, _value):
                        progress_seen.set()

                observer = ProgressObserver()
                observer_ref = weakref.ref(observer)
                cancel_projected.progress(observer)
                cancel_task = asyncio.create_task(cancel_projected)
                await asyncio.wait_for(progress_seen.wait(), timeout=5)
                assert cancel_task.cancel()
                with pytest.raises(asyncio.CancelledError):
                    await cancel_task
                with pytest.raises(asyncio.CancelledError):
                    await cancel_projected
                cancel_projected.release()
                del observer, cancel_projected, cancel_task
                await asyncio.sleep(0)
                gc.collect()
                assert observer_ref() is None
                return body, snapshots, cancel_raw, observer_ref

            body, snapshots, cancel_raw, observer_ref = asyncio.run(run_operation())
            with pytest.raises(asyncio.CancelledError):
                cancel_raw.wait()
            cancel_raw.release()
            gc.collect()
            assert observer_ref() is None
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=5)

        assert body == payload
        assert any(
            progress["bytes_received"] > 0
            and progress["total_bytes_to_receive"] == len(payload)
            for progress in snapshots
        )
        assert all(
            isinstance(progress["stage"], int)
            and isinstance(progress["retries"], int)
            for progress in snapshots
        )


# ======================================================================
# 6. Uri (extended) — more thorough string/int/bool coverage
# ======================================================================

class TestUriExtended:
    """
    Extended Uri tests beyond what test_basic.py covers.
    Exercises: multiple string getters, port (i32), suspicious (bool),
    equals method (2 inputs), and factory method with result.
    """

    FACTORY_IID = "44a9796f-723e-4fdf-a218-033e75b0c084"
    URI_IID = "9e365e57-48b2-4160-956f-c7385120bbfc"

    def _make_uri(self, url):
        hstr = DynWinRTType.hstring()
        obj = DynWinRTType.object()

        _, factory_iid, factory_h = _register("E2E_IUriFactory", self.FACTORY_IID, [
            ("CreateUri", [hstr], [obj]),
        ])

        _, uri_iid, uri_h = _register("E2E_IUriClass", self.URI_IID, [
            ("get_AbsoluteUri", [], [hstr]),       # [6]
            ("get_DisplayUri", [], [hstr]),         # [7]
            ("get_Domain", [], [hstr]),             # [8]
            ("get_Extension", [], [hstr]),          # [9]
            ("get_Fragment", [], [hstr]),            # [10]
            ("get_Host", [], [hstr]),               # [11]
            ("get_Password", [], [hstr]),            # [12]
            ("get_Path", [], [hstr]),                # [13]
            ("get_Query", [], [hstr]),               # [14]
            ("get_QueryParsed", [], [obj]),          # [15]
            ("get_RawUri", [], [hstr]),              # [16]
            ("get_SchemeName", [], [hstr]),          # [17]
            ("get_UserName", [], [hstr]),            # [18]
            ("get_Port", [], [DynWinRTType.i32_type()]),  # [19]
            ("get_Suspicious", [], [DynWinRTType.bool_type()]),  # [20]
            ("Equals", [obj], [DynWinRTType.bool_type()]),  # [21]
        ])

        factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
        uri = factory_h["CreateUri"].invoke(factory.cast(factory_iid), [DynWinRTValue.from_hstring(url)])
        return uri_iid, uri_h, uri, factory_iid, factory_h, factory

    def test_complex_url_parsing(self):
        """Parse a complex URL with all components."""
        uri_iid, h, uri, *_ = self._make_uri("https://user:pass@example.com:8080/path/to/resource?key=value&a=b#section")
        u = uri.cast(uri_iid)

        assert h["get_SchemeName"].get_string(u) == "https"
        assert h["get_Host"].get_string(u) == "example.com"
        assert h["get_Port"].get_i32(u) == 8080
        assert h["get_Path"].get_string(u) == "/path/to/resource"
        assert h["get_Query"].get_string(u) == "?key=value&a=b"
        assert h["get_Fragment"].get_string(u) == "#section"
        assert h["get_UserName"].get_string(u) == "user"
        assert h["get_Password"].get_string(u) == "pass"
        assert h["get_Domain"].get_string(u) == "example.com"

    def test_simple_https(self):
        """Default HTTPS port should be 443."""
        uri_iid, h, uri, *_ = self._make_uri("https://microsoft.com")
        u = uri.cast(uri_iid)
        assert h["get_Port"].get_i32(u) == 443
        assert h["get_Suspicious"].get_bool(u) is False
        assert h["get_SchemeName"].get_string(u) == "https"

    def test_http_vs_https_port(self):
        """HTTP default port is 80, HTTPS is 443."""
        _, h1, uri1, *_ = self._make_uri("http://example.com")
        _, h2, uri2, *_ = self._make_uri("https://example.com")
        # Both use the same IID so cast works
        iid = WinGUID.parse(self.URI_IID)
        assert h1["get_Port"].get_i32(uri1.cast(iid)) == 80
        assert h2["get_Port"].get_i32(uri2.cast(iid)) == 443

    def test_absolute_uri_roundtrip(self):
        """AbsoluteUri should normalize the URL."""
        uri_iid, h, uri, *_ = self._make_uri("HTTPS://Example.COM/Path")
        u = uri.cast(uri_iid)
        abs_uri = h["get_AbsoluteUri"].get_string(u)
        assert "example.com" in abs_uri.lower()
        assert "/Path" in abs_uri  # path is case-sensitive

    def test_uri_equals(self):
        """Two URIs with same URL should be equal."""
        uri_iid, h, uri1, factory_iid, factory_h, factory = self._make_uri("https://example.com/path")
        uri2 = factory_h["CreateUri"].invoke(factory.cast(factory_iid), [DynWinRTValue.from_hstring("https://example.com/path")])
        
        u1 = uri1.cast(uri_iid)
        equals = h["Equals"].invoke(u1, [uri2])
        assert equals.to_bool() is True

    def test_uri_not_equals(self):
        """Two different URIs should not be equal."""
        uri_iid, h, uri1, factory_iid, factory_h, factory = self._make_uri("https://a.com")
        uri2 = factory_h["CreateUri"].invoke(factory.cast(factory_iid), [DynWinRTValue.from_hstring("https://b.com")])
        
        u1 = uri1.cast(uri_iid)
        equals = h["Equals"].invoke(u1, [uri2])
        assert equals.to_bool() is False
