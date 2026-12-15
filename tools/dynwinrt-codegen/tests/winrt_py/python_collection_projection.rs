// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg(windows)]

use crate::common;
use crate::support;

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use windows_metadata::{
    MethodAttributes, MethodCallAttributes, MethodImplAttributes, ParamAttributes, Signature, Type,
    TypeAttributes, TypeName, Value, writer,
};

const COLLECTIONS: &str = "Windows.Foundation.Collections";

fn closed(namespace: &str, name: &str, generics: Vec<Type>) -> Type {
    Type::Name(TypeName {
        namespace: namespace.into(),
        name: name.into(),
        generics,
    })
}

fn add_interface(file: &mut writer::File, name: &str, guid_prefix: u32) {
    let interface = file.TypeDef(
        "Tests",
        name,
        writer::TypeDefOrRef::default(),
        TypeAttributes::Public
            | TypeAttributes::Interface
            | TypeAttributes::Abstract
            | TypeAttributes::WindowsRuntime,
    );
    let attribute = file.TypeRef("Windows.Foundation.Metadata", "GuidAttribute");
    let constructor = file.MemberRef(
        ".ctor",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::Void,
            types: vec![
                Type::U32,
                Type::U16,
                Type::U16,
                Type::U8,
                Type::U8,
                Type::U8,
                Type::U8,
                Type::U8,
                Type::U8,
                Type::U8,
                Type::U8,
            ],
        },
        writer::MemberRefParent::TypeRef(attribute),
    );
    file.Attribute(
        writer::HasAttribute::TypeDef(interface),
        writer::AttributeType::MemberRef(constructor),
        &[
            Value::U32(guid_prefix),
            Value::U16(0x7a12),
            Value::U16(0x4b93),
            Value::U8(0x8c),
            Value::U8(0x55),
            Value::U8(1),
            Value::U8(2),
            Value::U8(3),
            Value::U8(4),
            Value::U8(5),
            Value::U8(6),
        ]
        .into_iter()
        .map(|value| (String::new(), value))
        .collect::<Vec<_>>(),
    );
}

fn build_collection_projection_fixture() -> Vec<u8> {
    let mut file = writer::File::new("CollectionProjectionFixture");
    add_interface(&mut file, "ICollectionProjectionProbe", 0x9b441f01);

    let ref_i32 = closed("Windows.Foundation", "IReference`1", vec![Type::I32]);
    let ref_u32 = closed("Windows.Foundation", "IReference`1", vec![Type::U32]);
    let ref_guid = closed(
        "Windows.Foundation",
        "IReference`1",
        vec![Type::named("System", "Guid")],
    );
    let json_value = Type::named("Windows.Data.Json", "IJsonValue");

    for (name, typ) in [
        (
            "MapView",
            closed(COLLECTIONS, "IMapView`2", vec![Type::String, Type::String]),
        ),
        (
            "MutableMap",
            closed(COLLECTIONS, "IMap`2", vec![Type::String, Type::String]),
        ),
        (
            "ObjectMap",
            closed(COLLECTIONS, "IMap`2", vec![Type::String, Type::Object]),
        ),
        (
            "ObjectMapView",
            closed(COLLECTIONS, "IMapView`2", vec![Type::String, Type::Object]),
        ),
        (
            "ObjectVector",
            closed(COLLECTIONS, "IVector`1", vec![Type::Object]),
        ),
        (
            "RefIntMap",
            closed(COLLECTIONS, "IMap`2", vec![ref_i32.clone(), Type::I32]),
        ),
        (
            "RefIntMapView",
            closed(COLLECTIONS, "IMapView`2", vec![ref_i32.clone(), Type::I32]),
        ),
        (
            "RefGuidMap",
            closed(COLLECTIONS, "IMap`2", vec![ref_guid.clone(), Type::String]),
        ),
        (
            "RefIntVector",
            closed(COLLECTIONS, "IVector`1", vec![ref_i32.clone()]),
        ),
        (
            "UInt32Vector",
            closed(COLLECTIONS, "IVector`1", vec![Type::U32]),
        ),
        (
            "RefUInt32Vector",
            closed(COLLECTIONS, "IVector`1", vec![ref_u32.clone()]),
        ),
        (
            "RefUInt32VectorView",
            closed(COLLECTIONS, "IVectorView`1", vec![ref_u32.clone()]),
        ),
        (
            "RefUInt32Iterable",
            closed(COLLECTIONS, "IIterable`1", vec![ref_u32.clone()]),
        ),
        (
            "StringVector",
            closed(COLLECTIONS, "IVector`1", vec![Type::String]),
        ),
        (
            "StringVectorView",
            closed(COLLECTIONS, "IVectorView`1", vec![Type::String]),
        ),
        (
            "JsonVectorView",
            closed(COLLECTIONS, "IVectorView`1", vec![json_value]),
        ),
        (
            "ByteVector",
            closed(COLLECTIONS, "IVector`1", vec![Type::U8]),
        ),
        ("Bytes", Type::Array(Box::new(Type::U8))),
        (
            "StringRefMap",
            closed(COLLECTIONS, "IMap`2", vec![Type::String, ref_u32.clone()]),
        ),
        (
            "StringViewMap",
            closed(
                COLLECTIONS,
                "IMap`2",
                vec![
                    Type::String,
                    closed(COLLECTIONS, "IVectorView`1", vec![Type::U32]),
                ],
            ),
        ),
    ] {
        file.MethodDef(
            &format!("Take{name}"),
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: Type::Void,
                types: vec![typ],
            },
            MethodAttributes::Public
                | MethodAttributes::Abstract
                | MethodAttributes::Virtual
                | MethodAttributes::NewSlot,
            MethodImplAttributes::default(),
        );
        file.Param("value", 1, ParamAttributes::In);
    }

    file.into_stream()
}

fn assert_success(output: &Output, label: &str) {
    assert!(
        output.status.success(),
        "{label} failed (exit {:?}):\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

fn has_python_runtime(python: &Path) -> bool {
    Command::new(python)
        .args([
            "-B",
            "-c",
            "from dynwinrt import DynWinRTValue; assert hasattr(DynWinRTValue, 'create_map_view') and hasattr(DynWinRTValue, 'create_vector_view')",
        ])
        .output()
        .is_ok_and(|output| output.status.success())
}

#[test]
fn python_and_js_collection_projection_and_ireference_keys_e2e() {
    let Some(windows_winmd) = common::resolve_windows_winmd() else {
        return;
    };
    let dir = support::TempDir::new("collection-projection-e2e");
    let fixture_winmd = dir.path().join("CollectionProjectionFixture.winmd");
    fs::write(&fixture_winmd, build_collection_projection_fixture()).unwrap();

    let combined_winmd = format!("{};{}", fixture_winmd.display(), windows_winmd.display());
    let class_list = "Tests.ICollectionProjectionProbe,Windows.Foundation.Collections.StringMap,Windows.Foundation.Collections.PropertySet,Windows.Data.Json.JsonArray,Windows.Data.Json.JsonValue,Windows.ApplicationModel.Payments.PaymentAddress,Windows.System.Diagnostics.TraceReporting.PlatformDiagnosticActions,Windows.Foundation.Uri";

    // Generate Python package
    let py_out = dir.path().join("py_pkg");
    let py_gen = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args([
            "generate",
            "--winmd",
            &combined_winmd,
            "--class-name",
            class_list,
            "--lang",
            "py",
            "--output",
        ])
        .arg(&py_out)
        .output()
        .expect("run Python codegen");
    assert_success(&py_gen, "Python codegen");

    // Generate JavaScript package
    let js_out = dir.path().join("js_pkg");
    let js_gen = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args([
            "generate",
            "--winmd",
            &combined_winmd,
            "--class-name",
            class_list,
            "--lang",
            "js",
            "--output",
        ])
        .arg(&js_out)
        .output()
        .expect("run JS codegen");
    assert_success(&js_gen, "JS codegen");

    // Verify generated Python code uses the separated helpers
    let py_pkg_dir = common::python_package_dir(&py_out);
    let probe_py = fs::read_to_string(
        fs::read_dir(&py_pkg_dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with("i_collection_projection_probe.py"))
            })
            .expect("generated probe module"),
    )
    .unwrap();
    assert!(probe_py.contains("_dynwinrt_map_view("), "{probe_py}");
    assert!(probe_py.contains("_dynwinrt_vector_view("), "{probe_py}");
    assert!(probe_py.contains("_dynwinrt_map("), "{probe_py}");
    assert!(probe_py.contains("_dynwinrt_vector("), "{probe_py}");

    // Strict Python static type-checking (mypy --strict + pyright)
    let py_consumer = dir.path().join("py_consumer.py");
    fs::write(
        &py_consumer,
        r#"
from collections.abc import Mapping
from types import MappingProxyType
from typing import assert_type
from uuid import UUID
from py_pkg import (
    ICollectionProjectionProbe,
    IMap_IReference_Int32_Int32,
    IMap_String_Object,
    IMap_String_String,
    IVector_IReference_UInt32,
    IVector_Object,
    IVector_String,
    IVector_UInt32,
    PaymentAddress,
    PlatformDiagnosticActions,
    PlatformDiagnosticEscalationType,
    PropertySet,
    StringMap,
)

def check_types(probe: ICollectionProjectionProbe) -> None:
    probe.take_map_view({})
    probe.take_map_view({"a": "b"})
    probe.take_map_view(MappingProxyType({"a": "b"}))
    m = IMap_String_String.create({"a": "b"})
    probe.take_map_view(m)
    view = m.get_view()
    assert view is not None
    probe.take_map_view(view)
    probe.take_map_view(StringMap())
    om1 = IMap_String_Object.create(m)
    om2 = IMap_String_Object.create(view)
    om3 = IMap_String_Object.create(StringMap())
    om4 = IMap_String_Object.create(PropertySet())
    probe.take_object_map_view(om1)
    probe.take_object_map_view(om2)
    probe.take_object_map_view(om3)
    probe.take_object_map_view(om4)
    probe.take_object_map_view(m)
    probe.take_object_map_view(view)
    v = IVector_String.create(["x", "y"])
    v2 = IVector_String.create(v)
    v_view = v2.get_view()
    assert v_view is not None
    v3 = IVector_String.create(v_view)
    ov = IVector_Object.create(v)
    probe.take_object_vector(ov)
    probe.take_string_vector_view(["x"])
    probe.take_string_vector_view(v3)
    probe.take_string_vector_view(v_view)
    u = IVector_UInt32.create([5, 6])
    u_view = u.get_view()
    assert u_view is not None
    ru = IVector_IReference_UInt32.create(u)
    ru_from_view = IVector_IReference_UInt32.create(u_view)
    probe.take_ref_uint32_vector(ru)
    probe.take_ref_uint32_vector(ru_from_view)
    probe.take_ref_uint32_vector_view(u_view)
    probe.take_ref_uint32_iterable(u)

    # Nullable-key map creation, copying, get_view(), and IMap/IMapView parameter passing
    ref_m = IMap_IReference_Int32_Int32.create({3: 5, None: 10})
    ref_m_int = IMap_IReference_Int32_Int32.create({3: 5})
    ref_m_empty = IMap_IReference_Int32_Int32.create({})
    ref_m_copy = IMap_IReference_Int32_Int32.create(ref_m)
    ref_view = ref_m.get_view()
    assert ref_view is not None
    assert_type(ref_view, Mapping[int | None, int])
    ref_m_from_view = IMap_IReference_Int32_Int32.create(ref_view)
    probe.take_ref_int_map(ref_m)
    probe.take_ref_int_map(ref_m_int)
    probe.take_ref_int_map(ref_m_empty)
    probe.take_ref_int_map(ref_m_copy)
    probe.take_ref_int_map(ref_m_from_view)
    probe.take_ref_int_map({3: 5})
    probe.take_ref_int_map({3: 5, None: 10})
    probe.take_ref_int_map_view(ref_m)
    probe.take_ref_int_map_view(ref_view)
    probe.take_ref_int_map_view({3: 5})
    probe.take_ref_int_map_view({3: 5, None: 10})
    probe.take_ref_int_map_view({})

    addr = PaymentAddress()
    addr.address_lines = ["line1"]
    PlatformDiagnosticActions.try_escalate_scenario(
        UUID("00000000-0000-0000-0000-000000000000"),
        PlatformDiagnosticEscalationType.OnCompletion,
        "",
        False,
        False,
        {"k": "v"},
    )
"#,
    )
    .unwrap();

    let py_negative_consumer = dir.path().join("py_negative_consumer.py");
    fs::write(
        &py_negative_consumer,
        r#"
from py_pkg import ICollectionProjectionProbe, IMap_IReference_Int32_Int32

def check_invalid(probe: ICollectionProjectionProbe) -> None:
    probe.take_map_view(["not", "a", "mapping"])
    probe.take_ref_int_map({"not_an_int": 1})
    probe.take_ref_int_map_view({"not_an_int": 1})
    IMap_IReference_Int32_Int32.create({"bad": 5})
    IMap_IReference_Int32_Int32.create([(3, 5)])
"#,
    )
    .unwrap();

    if let Some(mypy_python) = common::resolve_mypy() {
        let mypy_out = Command::new(&mypy_python)
            .args([
                "-B",
                "-m",
                "mypy",
                "--strict",
                "--no-incremental",
                "--no-pretty",
                "--show-error-codes",
            ])
            .arg(&py_pkg_dir)
            .arg(&py_consumer)
            .current_dir(dir.path())
            .env(
                "MYPYPATH",
                common::python_fixture_mypy_path(dir.path(), true),
            )
            .output()
            .expect("run mypy");
        assert_success(&mypy_out, "mypy --strict");

        let mypy_neg = Command::new(&mypy_python)
            .args([
                "-B",
                "-m",
                "mypy",
                "--strict",
                "--no-incremental",
                "--no-pretty",
                "--show-error-codes",
            ])
            .arg(&py_negative_consumer)
            .current_dir(dir.path())
            .env(
                "MYPYPATH",
                common::python_fixture_mypy_path(dir.path(), true),
            )
            .output()
            .expect("run negative mypy");
        let mypy_neg_text = String::from_utf8_lossy(&mypy_neg.stdout);
        assert_eq!(
            mypy_neg.status.code(),
            Some(1),
            "expected mypy to reject invalid collection inputs:\n{mypy_neg_text}"
        );
        for line in [5, 6, 7, 8, 9] {
            assert!(
                mypy_neg_text.contains(&format!("py_negative_consumer.py:{line}: error:")),
                "expected mypy error on line {line}:\n{mypy_neg_text}"
            );
        }
    }

    if let Some(pyright) = common::resolve_pyright() {
        common::python_fixture_pyright_config_with_runtime(dir.path(), true);
        let pyright_out = Command::new(&pyright)
            .arg(&py_consumer)
            .current_dir(dir.path())
            .output()
            .expect("run pyright");
        assert_success(&pyright_out, "pyright");

        let pyright_neg = Command::new(&pyright)
            .arg(&py_negative_consumer)
            .current_dir(dir.path())
            .output()
            .expect("run negative pyright");
        let pyright_neg_text = String::from_utf8_lossy(&pyright_neg.stdout);
        assert!(
            !pyright_neg.status.success(),
            "expected pyright to reject invalid collection inputs:\n{pyright_neg_text}"
        );
        for line in [5, 6, 7, 8, 9] {
            assert!(
                pyright_neg_text.contains(&format!("py_negative_consumer.py:{line}:")),
                "expected pyright error on line {line}:\n{pyright_neg_text}"
            );
        }
    }

    // Strict TypeScript declaration checking (tsc --noEmit --strict, skipLibCheck: false)
    if let Some(tsc) = support::resolve_tsc() {
        let js_runtime = support::repo_root().join("bindings").join("js");
        let nm_scope = js_out.join("node_modules").join("@microsoft");
        fs::create_dir_all(&nm_scope).unwrap();
        let linked_real_runtime = js_runtime.join("dist").join("winrt.d.ts").is_file();
        if linked_real_runtime {
            let link = Command::new("node")
                .args([
                    "-e",
                    "require('node:fs').symlinkSync(process.argv[1], process.argv[2], 'junction')",
                ])
                .arg(&js_runtime)
                .arg(nm_scope.join("dynwinrt"))
                .output()
                .expect("link JS runtime");
            assert_success(&link, "link JS runtime");
        } else {
            support::write_winrt_runtime_stub(&js_out);
        }

        let ts_consumer = js_out.join("consumer.ts");
        fs::write(
            &ts_consumer,
            r#"
import { ICollectionProjectionProbe } from './index.js';
export function check(probe: ICollectionProjectionProbe): void {
    probe.takeRefIntMap(new Map<number | null, number>([[7, 42], [null, 1]]));
    probe.takeRefGuidMap(new Map<string | null, string>([['11111111-2222-3333-4444-555555555555', 'world'], [null, 'nil']]));
    probe.takeRefIntVector([null, 7, 42]);
    // @ts-expect-error string key is invalid for IMap<IReference<Int32>, Int32>
    probe.takeRefIntMap(new Map([['bad', 42]]));
}
"#,
        )
        .unwrap();

        let mut options = support::StrictTscOptions {
            module: "NodeNext",
            module_resolution: "NodeNext",
            ..support::StrictTscOptions::default()
        };
        if linked_real_runtime {
            support::configure_node_types(&mut options, &js_out, &js_runtime);
        }
        support::run_strict_tsc_with_options(&tsc, &js_out, &options);
    }

    // Live Python runtime verification covering all 4 bugs
    let python = common::resolve_python();
    if has_python_runtime(&python) {
        let py_e2e = Command::new(&python)
            .arg("-B")
            .arg("-c")
            .arg(
                r#"
from collections.abc import Sequence
from types import MappingProxyType
from uuid import UUID
import dynwinrt
from dynwinrt import DynWinRTArray, DynWinRTValue, RoApartment, release_projected, unbox_object
from dynwinrt.dynwinrt import _WinRTMutableMappingMixin
import py_pkg
from py_pkg import (
    ICollectionProjectionProbe,
    IMap_String_Object,
    IMap_String_String,
    IVector_IReference_UInt32,
    IVector_Object,
    IVector_String,
    IVector_UInt32,
    IVector_UInt8,
    JsonArray,
    JsonValue,
    PaymentAddress,
    PlatformDiagnosticActions,
    PlatformDiagnosticEscalationType,
    PropertySet,
    StringMap,
    Uri,
)

IID_IVector_String = IVector_String._dynwinrt_interface_iid

def find_export(prefix):
    matches = [name for name in dir(py_pkg) if name.startswith(prefix) and not name.startswith("IID_")]
    assert len(matches) == 1, f"Expected one export for {prefix}, got {matches}"
    return getattr(py_pkg, matches[0])

IMap_RefI32_I32 = find_export("IMap_IReference_Int32_Int32")
IMap_RefGuid_Str = find_export("IMap_IReference_Guid_String")
IVector_RefI32 = find_export("IVector_IReference_Int32")
IID_IVector_RefU32 = dynwinrt.DynWinRTType.parameterized(
    dynwinrt.WinGUID.parse("913337e9-11a1-4345-a3a2-4e7f956e222d"),
    [
        dynwinrt.DynWinRTType.parameterized(
            dynwinrt.WinGUID.parse("61c17706-2d65-11e0-9ae8-d48564015472"),
            [dynwinrt.DynWinRTType.u32_type()],
        )
    ],
).iid()
IID_IVector_IJsonValue = dynwinrt.DynWinRTType.parameterized(
    dynwinrt.WinGUID.parse("913337e9-11a1-4345-a3a2-4e7f956e222d"),
    [dynwinrt.DynWinRTType.interface(dynwinrt.WinGUID.parse("a3219ecb-f0b3-4dcd-beee-19d48cd3ed1e"))],
).iid()

with RoApartment(1):
    # =========================================================================
    # Bug 1: _dynwinrt_array on PassArray (replace_all) and FillArray (get_many)
    # =========================================================================
    src = IVector_String.create(["a", "b"])
    dst = IVector_String.create([])
    dst.replace_all(src.get_view())
    assert list(dst) == ["a", "b"]
    dst.replace_all(src)
    assert list(dst) == ["a", "b"]
    dst.replace_all(("c", "d"))
    assert list(dst) == ["c", "d"]
    dst.replace_all(DynWinRTArray.from_string_values(["e", "f"]))
    assert list(dst) == ["e", "f"]

    # FillArray (get_many) with IVectorView, IVector, list, and DynWinRTArray
    assert dst.get_many(0, src.get_view()) == ["e", "f"]
    assert dst.get_many(0, src) == ["e", "f"]
    assert dst.get_many(0, ["", ""]) == ["e", "f"]
    assert dst.get_many(0, DynWinRTArray.from_string_values(["", ""])) == ["e", "f"]

    # Non-iterable projected COM object must fail with TypeError (never unwrap ._obj)
    uri = Uri("https://example.com")
    try:
        dst.replace_all(uri)
        raise AssertionError("expected TypeError for non-iterable Uri")
    except TypeError:
        pass
    # Raw non-array DynWinRTValue fails safely with OSError (E_INVALIDARG), no panic
    try:
        dst.replace_all(uri._obj)
        raise AssertionError("expected OSError for non-array DynWinRTValue")
    except OSError as exc:
        assert exc.winerror == -2147024809  # E_INVALIDARG

    # u8[] PassArray and FillArray with bytes, bytearray, memoryview, IVector_UInt8, IVectorView_UInt8
    b_src = IVector_UInt8.create([10, 20, 30])
    b_dst = IVector_UInt8.create([])
    for payload, expected in [
        (b"\x01\x02", [1, 2]),
        (bytearray(b"\x03\x04"), [3, 4]),
        (memoryview(b"\x05\x06"), [5, 6]),
        (b_src, [10, 20, 30]),
        (b_src.get_view(), [10, 20, 30]),
    ]:
        b_dst.replace_all(payload)
        assert list(b_dst) == expected
    assert b_dst.get_many(0, b_src.get_view()) == bytes([10, 20, 30])

    # =========================================================================
    # Bug 6: .create(...) always allocates an independent copy
    # =========================================================================
    v1 = IVector_String.create(["one", "two"])
    v2 = IVector_String.create(v1)
    assert v2._obj.identity_raw() != v1._obj.identity_raw()
    v2.append("three")
    assert list(v1) == ["one", "two"]
    assert list(v2) == ["one", "two", "three"]

    v3 = IVector_String.create(v1.get_view())
    assert v3._obj.identity_raw() != v1._obj.identity_raw()
    v3[0] = "changed"
    assert list(v1) == ["one", "two"]
    assert list(v3) == ["changed", "two"]

    m1 = IMap_String_String.create({"k1": "v1"})
    m2 = IMap_String_String.create(m1)
    assert m2._obj.identity_raw() != m1._obj.identity_raw()
    m2["k2"] = "v2"
    assert dict(m1) == {"k1": "v1"}
    assert dict(m2) == {"k1": "v1", "k2": "v2"}

    m3 = IMap_String_String.create(m1.get_view())
    assert m3._obj.identity_raw() != m1._obj.identity_raw()
    m3["k1"] = "updated"
    assert dict(m1) == {"k1": "v1"}
    assert dict(m3) == {"k1": "updated"}

    sm = StringMap()
    sm["sdk"] = "orig"
    m4 = IMap_String_String.create(sm)
    m4["sdk"] = "copy"
    assert dict(sm) == {"sdk": "orig"}
    assert dict(m4) == {"sdk": "copy"}

    # =========================================================================
    # Bug 5: IMapView<K, V> and IVectorView<T> parameter projection
    # =========================================================================
    received = []

    class ProbeImpl:
        def take_map_view(self, value):
            if value is None:
                received.append(("map_view", None))
            else:
                received.append(("map_view", (value._obj.identity_raw(), dict(value), value.has_key('x\ud800y'), value.lookup('x\ud800y') if value.has_key('x\ud800y') else None, value.lookup('x\ufffdy') if value.has_key('x\ufffdy') else None)))
        def take_mutable_map(self, value):
            received.append(("mutable_map", None if value is None else dict(value)))
        def take_object_map(self, value):
            received.append(("object_map", None if value is None else len(value)))
        def take_object_map_view(self, value):
            if value is None:
                received.append(("object_map_view", None))
            else:
                received.append((
                    "object_map_view",
                    (
                        len(value),
                        value.has_key("a\ud800b"),
                        value.has_key("a\ufffdb"),
                        unbox_object(value.lookup("a\ud800b")) if value.has_key("a\ud800b") else None,
                        unbox_object(value.lookup("a\ufffdb")) if value.has_key("a\ufffdb") else None,
                    ),
                ))
        def take_object_vector(self, value):
            received.append(("object_vec", None if value is None else len(value)))
        def take_ref_int_map(self, value):
            received.append(("ref_int_map", None if value is None else dict(value)))
        def take_ref_int_map_view(self, value):
            received.append(("ref_int_map_view", None if value is None else dict(value)))
        def take_ref_guid_map(self, value):
            received.append(("ref_guid_map", None if value is None else dict(value)))
        def take_ref_int_vector(self, value):
            received.append(("ref_int_vec", None if value is None else list(value)))
        def take_uint32_vector(self, value):
            received.append(("u32_vec", None if value is None else list(value)))
        def take_ref_uint32_vector(self, value):
            received.append(("ref_u32_vec", None if value is None else list(value)))
        def take_ref_uint32_vector_view(self, value):
            if value is None:
                received.append(("ref_u32_vec_view", None))
            else:
                # Must be immutable SingleThreadedVectorView (rejects QI for IVector<IReference<UInt32>>)
                is_mutable = value._obj._try_query_interface(IID_IVector_RefU32)
                received.append(("ref_u32_vec_view", (value._obj.identity_raw(), list(value), is_mutable)))
        def take_ref_uint32_iterable(self, value):
            received.append(("iterable", list(value)))
        def take_string_vector(self, value):
            received.append((value.index_of("a\ud800b"), value.index_of("a\ufffdb")[1]))
            value.append("written")
        def take_string_vector_view(self, value):
            if value is None:
                received.append(("str_vec_view", None))
            else:
                is_mutable = value._obj._try_query_interface(IID_IVector_String)
                has_ak = value.index_of("a\ud800b")[1]
                has_ar = value.index_of("a\ufffdb")[1]
                received.append(("str_vec_view", (value._obj.identity_raw(), list(value), is_mutable, has_ak, has_ar)))
        def take_json_vector_view(self, value):
            if value is None:
                received.append(("json_vec_view", None))
            else:
                is_mutable = value._obj._try_query_interface(IID_IVector_IJsonValue)
                received.append(("json_vec_view", (value._obj.identity_raw(), [item.stringify() for item in value], is_mutable)))
        def take_byte_vector(self, value):
            received.append(("byte_vec", None if value is None else list(value)))
        def take_bytes(self, value):
            received.append(("bytes", list(value)))
        def take_string_ref_map(self, value):
            pass
        def take_string_view_map(self, value):
            pass

    with ICollectionProjectionProbe.implement(ProbeImpl()) as impl:
        probe = impl.value

        class Adapter(Sequence):
            def __init__(self, source):
                self.source = source
                self._obj = source._obj
            def __len__(self):
                return len(self.source)
            def __getitem__(self, key):
                return self.source[key]

        strings = IVector_String.create(["a"])
        probe.take_string_vector(Adapter(strings))
        assert list(strings) == ["a", "written"]
        try:
            probe.take_string_vector(Adapter(strings.get_view()))
            raise AssertionError("read-only adapter accepted as mutable")
        except OSError as exc:
            assert exc.winerror == -2147467262
        cursor = IVector_String.create(["skip", "a\ud800b"]).first()
        assert next(cursor) == "skip"
        probe.take_string_vector(cursor)
        assert received[-1] == ((0, True), False)
        assert list(cursor) == []

        numbers = IVector_UInt32.create([1, 2])
        for source in (numbers, numbers.first()):
            probe.take_ref_uint32_iterable(source)
            assert received[-1] == ("iterable", [1, 2])

        live_view = m1.get_view()
        probe.take_map_view({})
        assert received[-1][1][1] == {}
        probe.take_map_view({"a": "b"})
        assert received[-1][1][1] == {"a": "b"}
        probe.take_map_view(MappingProxyType({"p": "q"}))
        assert received[-1][1][1] == {"p": "q"}
        probe.take_map_view(m1)
        assert received[-1][1][1] == {"k1": "v1"}
        assert received[-1][1][0] != m1._obj.identity_raw()
        probe.take_map_view(sm)
        assert received[-1][1][1] == {"sdk": "orig"}
        probe.take_map_view(live_view)
        # Zero-copy pass-through preserves live IMapView identity!
        assert received[-1][1][0] == live_view._obj.identity_raw()
        assert received[-1][1][1] == {"k1": "v1"}
        probe.take_map_view(DynWinRTValue.null_value())
        assert received[-1] == ("map_view", None)

        # Windows-native JsonArray (IVector<IJsonValue> that does not QI to IVectorView<IJsonValue>)
        json_arr = JsonArray()
        json_arr.append(JsonValue.create_string_value("hello"))
        json_view = json_arr.get_view()
        probe.take_json_vector_view(json_arr)
        assert received[-1][1][1] == ['"hello"']
        assert received[-1][1][2] is False, "fallback IVectorView must not QI to mutable IVector"
        probe.take_json_vector_view(json_view)
        assert received[-1][1][0] == json_view._obj.identity_raw()
        assert received[-1][1][1] == ['"hello"']

        # Mismatched element type IVectorView<UInt32> -> IVectorView<IReference<UInt32>> must
        # materialize an immutable SingleThreadedVectorView (rejects IVector QI).
        u32_vec = IVector_UInt32.create([5, 6])
        probe.take_ref_uint32_vector_view(u32_vec.get_view())
        assert received[-1][1][1] == [5, 6]
        assert received[-1][1][2] is False, "mismatched fallback IVectorView must not QI to IVector"
        assert list(IVector_IReference_UInt32.create(u32_vec)) == [5, 6]
        assert list(IVector_IReference_UInt32.create(u32_vec.get_view())) == [5, 6]
        probe.take_string_vector_view(["plain", "list"])
        assert received[-1][1][1] == ["plain", "list"]
        assert received[-1][1][2] is False, "plain list -> IVectorView must not QI to IVector"

        # =========================================================================
        # Lossless lone-surrogate UTF-16 preservation across native copies & views
        # =========================================================================
        k_surr, k_repl = "x\ud800y", "x\ufffdy"
        surr_map = IMap_String_String.create({k_surr: "original", k_repl: "replacement"})
        assert len(surr_map) == 2
        assert surr_map.has_key(k_surr) and surr_map[k_surr] == "original"
        assert surr_map.has_key(k_repl) and surr_map[k_repl] == "replacement"
        # _WinRTItemsView and _WinRTValuesView iterate pairs directly (no KeyError!)
        assert len(list(surr_map.items())) == 2
        assert set(surr_map.values()) == {"original", "replacement"}

        for copy_target in (
            IMap_String_String.create(surr_map),
            IMap_String_String.create(surr_map.get_view()),
        ):
            assert copy_target._obj.identity_raw() != surr_map._obj.identity_raw()
            assert len(copy_target) == 2
            assert copy_target.has_key(k_surr) and copy_target[k_surr] == "original"
            assert copy_target.has_key(k_repl) and copy_target[k_repl] == "replacement"

        surr_sm = StringMap()
        surr_sm[k_surr] = "original"
        surr_sm[k_repl] = "replacement"
        sm_copy = IMap_String_String.create(surr_sm)
        assert len(sm_copy) == 2
        assert sm_copy.has_key(k_surr) and sm_copy[k_surr] == "original"
        assert sm_copy.has_key(k_repl) and sm_copy[k_repl] == "replacement"

        for map_source in (surr_map, surr_sm):
            probe.take_map_view(map_source)
            assert received[-1][1][2] is True
            assert received[-1][1][3] == "original"
            assert received[-1][1][4] == "replacement"

        # Cross-value-type native map copies (IMap<String, String> / IMapView / StringMap -> IMap<String, Object> / IMapView<String, Object>)
        ak, ar = "a\ud800b", "a\ufffdb"
        cross_src = IMap_String_String.create({ak: "one", ar: "two"})
        cross_sm = StringMap()
        cross_sm[ak] = "one"
        cross_sm[ar] = "two"
        for src_coll in (cross_src, cross_src.get_view(), cross_sm):
            assert dict(src_coll.items()) == dict(src_coll) == {ak: "one", ar: "two"}
            assert src_coll == src_coll
            obj_copy = IMap_String_Object.create(src_coll)
            assert len(obj_copy) == 2
            assert obj_copy.has_key(ak) is True
            assert obj_copy.has_key(ar) is True
            assert unbox_object(obj_copy.lookup(ak)) == "one"
            assert unbox_object(obj_copy.lookup(ar)) == "two"

            probe.take_object_map_view(src_coll)
            assert received[-1] == ("object_map_view", (2, True, True, "one", "two"))

        # Lone surrogate WITHOUT collision must NOT be silently renamed to U+FFFD!
        solo_src = IMap_String_String.create({ak: "only"})
        solo_sm = StringMap()
        solo_sm[ak] = "only"
        for solo_coll in (solo_src, solo_src.get_view(), solo_sm):
            dest = StringMap()
            dest[ar] = "keep"
            dest.update(solo_coll.items())
            assert dict(dest) == {ak: "only", ar: "keep"}
            solo_copy = IMap_String_Object.create(solo_coll)
            assert len(solo_copy) == 1
            assert solo_copy.has_key(ak) is True
            assert solo_copy.has_key(ar) is False
            assert unbox_object(solo_copy.lookup(ak)) == "only"

            probe.take_object_map_view(solo_coll)
            assert received[-1] == ("object_map_view", (1, True, False, "only", None))

        # preview.25 wrappers have pair registrations but no collection descriptors.
        for suffix, wrap, unwrap in (
            ("IReference_UInt32", int, int),
            ("IVectorView_UInt32", lambda n: IVector_UInt32.create([n]).get_view(), lambda v: v[0]),
        ):
            map_type = find_export("IMap_String_" + suffix)
            class LegacyMap(map_type):
                _dynwinrt_collection_types = None
            source = LegacyMap(map_type.create({ak: wrap(11)})._obj)
            dest = map_type.create({ar: wrap(99)})
            dest.update(source.items())
            assert len(dest) == 2 and unwrap(dest[ar]) == 99 and unwrap(dest[ak]) == 11

        for index in (slice(0, 2), slice(1, 1), slice(0, 3, 2)):
            numbers = IVector_UInt32.create([1, 2, 3])
            try:
                numbers[index] = [7, -1]
            except OverflowError:
                assert list(numbers) == [1, 2, 3]
            else:
                raise AssertionError("invalid UInt32 accepted in slice")

        vector = IVector_String.create([ak, "b"])
        assert list(vector.first()) == [ak, "b"]
        iterator = vector.first()
        assert next(iterator) == ak and list(iterator) == ["b"]
        vector[:] = vector.first()
        assert vector.index_of(ak) == (0, True) and not vector.index_of(ar)[1]
        try:
            vector[:2] = ["new", None]
        except TypeError:
            assert vector.index_of(ak) == (0, True) and vector[1] == "b"
        else:
            raise AssertionError("null accepted in string slice")
        vector[1:] = ["c"]
        assert vector.index_of(ak)[1] and not vector.index_of(ar)[1]
        for seq in (vector, vector.get_view()):
            assert ak in seq and ar not in seq
            assert seq.count(ak) == 1 and seq.count(ar) == 0
            assert seq.index(ak) == 0
        vector.remove(ak)
        assert list(vector) == ["c"]

        # PropertySet (IMap<String, Object> with _collection_obj) preserves lone-surrogate keys
        ps = PropertySet()
        ps[ak] = "one"
        ps[ar] = "two"
        ps_copy = IMap_String_Object.create(ps)
        assert len(ps_copy) == 2
        assert ps_copy.has_key(ak) and unbox_object(ps_copy.lookup(ak)) == "one"
        assert ps_copy.has_key(ar) and unbox_object(ps_copy.lookup(ar)) == "two"

        # Iterating native map keys into IVector_String / replace_all / IVectorView_String preserves lone surrogates
        keys_vec = IVector_String.create(cross_src)
        assert keys_vec.index_of(ak)[1] is True
        assert keys_vec.index_of(ar)[1] is True
        keys_arr_dst = IVector_String.create([])
        keys_arr_dst.replace_all(cross_src)
        assert keys_arr_dst.index_of(ak)[1] is True
        assert keys_arr_dst.index_of(ar)[1] is True
        for map_key_src in (cross_src, cross_src.get_view(), cross_sm):
            probe.take_string_vector_view(map_key_src)
            assert received[-1][1][2] is False, "mapping -> IVectorView must materialize immutable SingleThreadedVectorView"
            assert received[-1][1][3] is True, "lone surrogate key must survive mapping -> IVectorView"
            assert received[-1][1][4] is True, "replacement key must survive mapping -> IVectorView"

        # User Python subclass of a non-collection runtime class (e.g. Uri) implementing __iter__
        # must iterate normally instead of being misclassified as an untyped native collection!
        class CustomIterableUri(Uri):
            def __iter__(self):
                yield "custom-a"
                yield "custom-b"

        custom_uri = CustomIterableUri("https://example.com")
        assert list(IVector_String.create(custom_uri)) == ["custom-a", "custom-b"]
        probe.take_string_vector_view(custom_uri)
        assert received[-1][1][1] == ["custom-a", "custom-b"]
        assert received[-1][1][2] is False

        # Cross-type VALUE or ELEMENT containing an unpaired UTF-16 surrogate must fail closed with UnicodeEncodeError!
        bad_val_map = IMap_String_String.create({"ok": ak})
        for bad_source in (bad_val_map, bad_val_map.get_view()):
            try:
                IMap_String_Object.create(bad_source)
                raise AssertionError("expected UnicodeEncodeError for lone surrogate value in String->Object map copy")
            except UnicodeEncodeError:
                pass
            try:
                probe.take_object_map_view(bad_source)
                raise AssertionError("expected UnicodeEncodeError for lone surrogate value in String->Object map view")
            except UnicodeEncodeError:
                pass

        bad_str_vec = IVector_String.create([ak])
        for bad_vec_src in (bad_str_vec, bad_str_vec.get_view()):
            try:
                IVector_Object.create(bad_vec_src)
                raise AssertionError("expected UnicodeEncodeError for lone surrogate in IVector_Object.create(IVector_String)")
            except UnicodeEncodeError:
                pass
            try:
                IVector_Object.create([]).replace_all(bad_vec_src)
                raise AssertionError("expected UnicodeEncodeError for lone surrogate in IVector_Object.replace_all(IVector_String)")
            except UnicodeEncodeError:
                pass

        # Preview.25-style native map wrapper without _dynwinrt_collection_types must fail closed with E_NOINTERFACE
        class LegacyNativeMap(_WinRTMutableMappingMixin):
            def __init__(self, inner):
                self._obj = inner._obj
                self._inner = inner
            @property
            def size(self):
                return self._inner.size
            def has_key(self, key):
                return self._inner.has_key(key)
            def lookup(self, key):
                return self._inner.lookup(key)
            def _iter_pairs(self):
                return self._inner._iter_pairs()
            def insert(self, key, value):
                return self._inner.insert(key, value)
            def remove(self, key):
                return self._inner.remove(key)

        try:
            IMap_String_Object.create(LegacyNativeMap(cross_src))
            raise AssertionError("expected E_NOINTERFACE for legacy native map without _dynwinrt_collection_types")
        except OSError as exc:
            assert exc.winerror == -2147467262

        surr_vec = IVector_String.create([k_surr, k_repl])
        for copied_vec in (
            IVector_String.create(surr_vec),
            IVector_String.create(surr_vec.get_view()),
        ):
            assert copied_vec._obj.identity_raw() != surr_vec._obj.identity_raw()
            assert copied_vec.index_of(k_surr) == (0, True)
            assert copied_vec.index_of(k_repl) == (1, True)

        surr_dst = IVector_String.create([])
        for arr_source in (surr_vec, surr_vec.get_view()):
            surr_dst.replace_all(arr_source)
            assert surr_dst.index_of(k_surr) == (0, True)
            assert surr_dst.index_of(k_repl) == (1, True)

        # Released native collections must still fail closed on .create(...) and replace_all(...)
        rel_vec = IVector_String.create(["z"])
        release_projected(rel_vec)
        try:
            IVector_String.create(rel_vec)
            raise AssertionError("expected RuntimeError for released IVector in create()")
        except RuntimeError as exc:
            assert "has been released" in str(exc)
        try:
            surr_dst.replace_all(rel_vec)
            raise AssertionError("expected RuntimeError for released IVector in replace_all()")
        except RuntimeError as exc:
            assert "has been released" in str(exc)

        rel_map = IMap_String_String.create({"a": "b"})
        release_projected(rel_map)
        try:
            IMap_String_String.create(rel_map)
            raise AssertionError("expected RuntimeError for released IMap in create()")
        except RuntimeError as exc:
            assert "has been released" in str(exc)

        # Fail closed on unrelated COM object, untyped legacy native map passed to IVectorView,
        # released view, and read-only IMapView passed to mutable IMap!
        try:
            probe.take_map_view(uri)
            raise AssertionError("expected E_NOINTERFACE for Uri -> IMapView")
        except OSError as exc:
            assert exc.winerror == -2147467262
        try:
            probe.take_string_vector_view(uri)
            raise AssertionError("expected E_NOINTERFACE for non-iterable Uri -> IVectorView")
        except OSError as exc:
            assert exc.winerror == -2147467262
        try:
            probe.take_string_vector_view(LegacyNativeMap(cross_src))
            raise AssertionError("expected E_NOINTERFACE for untyped legacy map -> IVectorView")
        except OSError as exc:
            assert exc.winerror == -2147467262
        try:
            probe.take_mutable_map(live_view)
            raise AssertionError("expected E_NOINTERFACE for IMapView -> IMap")
        except OSError as exc:
            assert exc.winerror == -2147467262

        temp_view = m1.get_view()
        release_projected(temp_view)
        try:
            probe.take_map_view(temp_view)
            raise AssertionError("expected RuntimeError for released IMapView")
        except RuntimeError as exc:
            assert "has been released" in str(exc)

        # Real Windows SDK APIs taking IMapView<String, String> and IVectorView<String>
        addr = PaymentAddress()
        for seq in (["1 Microsoft Way", "Redmond"], v1, v1.get_view()):
            addr.address_lines = seq
            assert list(addr.address_lines) == list(seq)

        bogus_id = UUID("00000000-0000-0000-0000-000000000000")
        for triggers in ({}, {"a": "b"}, m1, m1.get_view(), sm):
            assert PlatformDiagnosticActions.try_escalate_scenario(
                bogus_id,
                PlatformDiagnosticEscalationType.OnCompletion,
                "",
                False,
                False,
                triggers,
            ) is False

        # =========================================================================
        # Bug 4: IReference<T> map keys & vector elements end-to-end in Python
        # =========================================================================
        ref_map = IMap_RefI32_I32.create({})
        assert ref_map.insert(7, 42) is False
        assert ref_map.has_key(7) is True
        assert ref_map.lookup(7) == 42
        assert ref_map[7] == 42
        assert 7 in ref_map
        assert ref_map.get(7) == 42
        assert ref_map.size == 1

        # Overwrite in place — no duplicate key!
        assert ref_map.insert(7, 99) is True
        assert ref_map.size == 1
        assert ref_map[7] == 99
        assert list(ref_map.items()) == [(7, 99)]
        assert dict(ref_map) == {7: 99}

        # None key distinct from 0
        assert ref_map.insert(None, 1) is False
        assert None in ref_map
        assert ref_map[None] == 1
        assert ref_map.size == 2
        assert ref_map.insert(None, 2) is True
        assert ref_map.size == 2
        assert ref_map[None] == 2
        assert 0 not in ref_map
        ref_map[0] = 3
        assert ref_map.size == 3
        assert ref_map[None] == 2
        assert ref_map[0] == 3
        assert dict(ref_map) == {7: 99, None: 2, 0: 3}

        # Pass through IMapView<IReference<Int32>, Int32>
        probe.take_ref_int_map_view({7: 99, None: 2})
        assert received[-1] == ("ref_int_map_view", {7: 99, None: 2})
        probe.take_ref_int_map_view(ref_map)
        assert received[-1] == ("ref_int_map_view", {7: 99, None: 2, 0: 3})

        del ref_map[7]
        assert 7 not in ref_map
        assert ref_map.size == 2
        assert dict(ref_map) == {None: 2, 0: 3}

        # IMap<IReference<Guid>, String>
        g1 = UUID("11111111-2222-3333-4444-555555555555")
        g_zero = UUID("00000000-0000-0000-0000-000000000000")
        guid_ref_map = IMap_RefGuid_Str.create({g1: "world"})
        assert guid_ref_map.has_key(g1) is True
        assert guid_ref_map[g1] == "world"
        assert guid_ref_map.insert(g1, "updated") is True
        assert guid_ref_map.size == 1
        assert guid_ref_map[g1] == "updated"
        guid_ref_map[None] = "nil"
        assert g_zero not in guid_ref_map
        guid_ref_map[g_zero] = "zero"
        assert dict(guid_ref_map) == {g1: "updated", None: "nil", g_zero: "zero"}
        del guid_ref_map[g1]
        assert dict(guid_ref_map) == {None: "nil", g_zero: "zero"}

        # IVector<IReference<Int32>>
        ref_vec = IVector_RefI32.create([None, 7, 42])
        assert ref_vec.index_of(7) == (1, True)
        assert ref_vec.index_of(None) == (0, True)
        assert ref_vec.index_of(99) == (0, False)
        assert 7 in ref_vec and None in ref_vec and 99 not in ref_vec
        assert ref_vec.index(7) == 1 and ref_vec.index(None) == 0

print("PYTHON_COLLECTION_PROJECTION_E2E_OK")
"#,
            )
            .env("PYTHONPATH", common::python_fixture_search_path(dir.path()))
            .output()
            .expect("run Python E2E script");
        assert_success(&py_e2e, "Python live E2E");
        assert!(
            String::from_utf8_lossy(&py_e2e.stdout).contains("PYTHON_COLLECTION_PROJECTION_E2E_OK")
        );
    } else {
        assert!(
            std::env::var("DYNWINRT_REQUIRE_IMPLEMENTATION_RUNTIME").as_deref() != Ok("1"),
            "DYNWINRT_REQUIRE_IMPLEMENTATION_RUNTIME=1 but matching Python runtime is unavailable"
        );
        eprintln!("Skipping Python live E2E: matching dynwinrt wheel not installed");
    }

    // Live JS runtime verification for IReference<T> map keys & vector elements
    let js_runtime = support::repo_root().join("bindings").join("js");
    if js_runtime.join("dist").join("winrt.js").is_file() {
        let nm_scope = js_out.join("node_modules").join("@microsoft");
        if !nm_scope.join("dynwinrt").exists() {
            fs::create_dir_all(&nm_scope).unwrap();
            let link = Command::new("node")
                .args([
                    "-e",
                    "require('node:fs').symlinkSync(process.argv[1], process.argv[2], 'junction')",
                ])
                .arg(&js_runtime)
                .arg(nm_scope.join("dynwinrt"))
                .output()
                .expect("link JS runtime");
            assert_success(&link, "link JS runtime");
        }
        let js_e2e = Command::new("node")
            .arg("-e")
            .arg(
                r#"
const assert = require('node:assert/strict');
const runtime = require('@microsoft/dynwinrt');
const g = require('./index.js');

runtime.roInitialize(1);

function findExport(prefix) {
    const names = Object.keys(g).filter((n) => n.startsWith(prefix));
    assert.equal(names.length, 1, `Expected one export for ${prefix}, got ${names}`);
    return g[names[0]];
}

const IMapRefI32 = findExport('IMap_WindowsFoundationIReference_Int32_Int32_');
const IMapRefGuid = findExport('IMap_WindowsFoundationIReference_Guid_String_');
const IVectorRefI32 = findExport('IVector_WindowsFoundationIReference_Int32_');

// IMap<IReference<Int32>, Int32>
const intMap = IMapRefI32.create([], []);
try {
    assert.equal(intMap.insert(7, 42), false);
    assert.equal(intMap.hasKey(7), true);
    assert.equal(intMap.lookup(7), 42);
    assert.equal(intMap.get(7), 42);
    assert.equal(intMap.size, 1);

    // Overwrite in place — no duplicate key!
    assert.equal(intMap.insert(7, 99), true);
    assert.equal(intMap.size, 1);
    assert.equal(intMap.lookup(7), 99);

    // null key distinct from 0
    assert.equal(intMap.insert(null, 1), false);
    assert.equal(intMap.hasKey(null), true);
    assert.equal(intMap.lookup(null), 1);
    assert.equal(intMap.insert(null, 2), true);
    assert.equal(intMap.size, 2);
    assert.equal(intMap.lookup(null), 2);
    assert.equal(intMap.hasKey(0), false);
    assert.equal(intMap.insert(0, 3), false);
    assert.equal(intMap.size, 3);
    assert.equal(intMap.lookup(null), 2);
    assert.equal(intMap.lookup(0), 3);

    intMap.remove(7);
    assert.equal(intMap.hasKey(7), false);
    assert.equal(intMap.size, 2);
} finally {
    g.releaseProjected(intMap);
}

// IMap<IReference<Guid>, String>
const g1 = '11111111-2222-3333-4444-555555555555';
const gZero = '00000000-0000-0000-0000-000000000000';
const guidMap = IMapRefGuid.create([g1], ['world']);
try {
    assert.equal(guidMap.hasKey(g1), true);
    assert.equal(guidMap.lookup(g1), 'world');
    assert.equal(guidMap.insert(g1, 'updated'), true);
    assert.equal(guidMap.size, 1);
    assert.equal(guidMap.lookup(g1), 'updated');
    assert.equal(guidMap.insert(null, 'nil'), false);
    assert.equal(guidMap.hasKey(gZero), false);
    assert.equal(guidMap.insert(gZero, 'zero'), false);
    assert.equal(guidMap.lookup(null), 'nil');
    assert.equal(guidMap.lookup(gZero), 'zero');
    guidMap.remove(g1);
    assert.equal(guidMap.size, 2);
} finally {
    g.releaseProjected(guidMap);
}

// IVector<IReference<Int32>>
const vec = IVectorRefI32.create([null, 7, 42]);
try {
    assert.equal(vec.indexOf(7), 1);
    assert.equal(vec.indexOf(null), 0);
    assert.equal(vec.indexOf(99), -1);
} finally {
    g.releaseProjected(vec);
}

console.log('JS_IREFERENCE_COLLECTION_E2E_OK');
"#,
            )
            .current_dir(&js_out)
            .output()
            .expect("run JS E2E script");
        assert_success(&js_e2e, "JS live E2E");
        assert!(
            String::from_utf8_lossy(&js_e2e.stdout).contains("JS_IREFERENCE_COLLECTION_E2E_OK")
        );
    }
}
