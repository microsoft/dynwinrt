// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::common;
use crate::support;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use dynwinrt_codegen::codegen::{python, python_stub};
use dynwinrt_codegen::meta::{
    ClassMeta, ImplementationDelegateMeta, InterfaceImplementationMetadata, InterfaceMeta,
    MethodMeta, ParamDirection, ParamMeta,
};
use dynwinrt_codegen::types::{FieldMeta, TypeIdentity, TypeIdentityKind, TypeMeta};
use windows_metadata::{
    MethodAttributes, MethodCallAttributes, MethodImplAttributes, ParamAttributes, Signature, Type,
    TypeAttributes, Value, writer,
};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!(
                "implementation-names-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn root() -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .unwrap();
    let text = path.to_string_lossy();
    PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(&text))
}

fn names(path: &Path, definitions: &[(&str, &str, &str, u32)]) {
    names_with_callback(path, definitions, false);
}

fn names_with_callback(path: &Path, definitions: &[(&str, &str, &str, u32)], callback_owner: bool) {
    let mut file = writer::File::new("ImplementationNames");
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
    for &(namespace, name, method, id) in definitions {
        let interface = file.TypeDef(
            namespace,
            name,
            writer::TypeDefOrRef::default(),
            TypeAttributes::Public
                | TypeAttributes::Interface
                | TypeAttributes::Abstract
                | TypeAttributes::WindowsRuntime,
        );
        let values = vec![
            Value::U32(id),
            Value::U16(0x6281),
            Value::U16(0x4900),
            Value::U8(0xb7),
            Value::U8(0x82),
            Value::U8(4),
            Value::U8(3),
            Value::U8(2),
            Value::U8(1),
            Value::U8(9),
            Value::U8(0x10),
        ];
        file.Attribute(
            writer::HasAttribute::TypeDef(interface),
            writer::AttributeType::MemberRef(constructor),
            &values
                .into_iter()
                .map(|value| (String::new(), value))
                .collect::<Vec<_>>(),
        );
        file.MethodDef(
            method,
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: Type::I32,
                types: vec![],
            },
            MethodAttributes::Public
                | MethodAttributes::Abstract
                | MethodAttributes::Virtual
                | MethodAttributes::NewSlot,
            MethodImplAttributes::default(),
        );
        if callback_owner && name == "IComplex" {
            file.MethodDef(
                "UseCallback",
                &Signature {
                    flags: MethodCallAttributes::HASTHIS,
                    return_type: Type::Void,
                    types: vec![Type::named("Contoso", "Callback")],
                },
                MethodAttributes::Public
                    | MethodAttributes::Abstract
                    | MethodAttributes::Virtual
                    | MethodAttributes::NewSlot,
                MethodImplAttributes::default(),
            );
            file.Param("callback", 1, ParamAttributes::In);
            for method in ["Split", "Delegate0"] {
                file.MethodDef(
                    method,
                    &Signature {
                        flags: MethodCallAttributes::HASTHIS,
                        return_type: Type::I32,
                        types: vec![Type::I32],
                    },
                    MethodAttributes::Public
                        | MethodAttributes::Abstract
                        | MethodAttributes::Virtual
                        | MethodAttributes::NewSlot,
                    MethodImplAttributes::default(),
                );
                file.Param("first", 1, ParamAttributes::Out);
            }
        }
    }
    if callback_owner {
        let base = file.TypeRef("System", "MulticastDelegate");
        let delegate = file.TypeDef(
            "Contoso",
            "Callback",
            writer::TypeDefOrRef::TypeRef(base),
            TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
        );
        let values = vec![
            Value::U32(0x31d44799),
            Value::U16(0x6281),
            Value::U16(0x4900),
            Value::U8(0xb7),
            Value::U8(0x82),
            Value::U8(4),
            Value::U8(3),
            Value::U8(2),
            Value::U8(1),
            Value::U8(9),
            Value::U8(0x10),
        ];
        file.Attribute(
            writer::HasAttribute::TypeDef(delegate),
            writer::AttributeType::MemberRef(constructor),
            &values
                .into_iter()
                .map(|value| (String::new(), value))
                .collect::<Vec<_>>(),
        );
        file.MethodDef(
            ".ctor",
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: Type::Void,
                types: vec![],
            },
            MethodAttributes::Public | MethodAttributes::SpecialName,
            MethodImplAttributes::default(),
        );
        file.MethodDef(
            "Invoke",
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: Type::I32,
                types: vec![Type::I32],
            },
            MethodAttributes::Public | MethodAttributes::Virtual | MethodAttributes::NewSlot,
            MethodImplAttributes::default(),
        );
        file.Param("first", 1, ParamAttributes::Out);
    }
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, file.into_stream()).unwrap();
}

#[test]
fn delegate_and_named_result_helpers_share_the_symbol_allocator() {
    let fixture = Fixture::new();
    let metadata = fixture.0.join("metadata").join("Complex.winmd");
    names_with_callback(
        &metadata,
        &[
            ("Contoso", "IComplex", "ReadValue", 0x31d44751),
            (
                "Contoso",
                "IComplexImplementationDelegate0",
                "RealDelegateName",
                0x31d44752,
            ),
            (
                "Contoso",
                "IComplexImplementationDelegate0Result",
                "RealResultName",
                0x31d44753,
            ),
            (
                "Contoso",
                "IComplexImplementationSplitResult",
                "RealSplitName",
                0x31d44754,
            ),
        ],
        true,
    );
    let names = "Contoso.IComplex,Contoso.IComplexImplementationDelegate0,Contoso.IComplexImplementationDelegate0Result,Contoso.IComplexImplementationSplitResult";
    for lang in ["js", "py"] {
        let output = fixture.0.join(if lang == "py" { "pyviews" } else { "js" });
        success(generate(&metadata, &output, lang, names, &[]));
        if lang == "js" {
            typecheck_js(&output);
            continue;
        }
        let inventory = python_inventory(&output);
        let record = inventory
            .iter()
            .find(|record| record["identity"]["name"] == "IComplex")
            .unwrap();
        let helpers = record["implementation"]["helpers"]
            .as_array()
            .expect("complete delegate contract must remain implementable");
        let helper = |key: &str| {
            helpers.iter().find(|item| item["key"] == key).unwrap()["name"]
                .as_str()
                .unwrap()
        };
        let delegate = helper("delegate:0");
        let delegate_result = helper("delegate-result:0");
        let split = helper("method-result:8");
        let method_result = helper("method-result:9");
        assert_ne!(delegate_result, method_result);
        assert_ne!(delegate, "IComplexImplementationDelegate0");
        assert_ne!(split, "IComplexImplementationSplitResult");
        typecheck_py(
            &fixture.0,
            &format!(
                r#"
from pyviews import (
    IComplex, IComplexImplementationDelegate0, IComplexImplementationDelegate0Result,
    IComplexImplementationSplitResult, {delegate}, {delegate_result}, {split}, {method_result},
)
class Handler:
    def read_value(self) -> int: return 1
    def use_callback(self, callback: {delegate} | None) -> None:
        if callback is not None:
            result: {delegate_result} = callback()
    def split(self) -> {split}: return {{"first": 1, "result": 2}}
    def delegate0(self) -> {method_result}: return {{"first": 3, "result": 4}}
IComplex.implementation(Handler())
IComplexImplementationDelegate0.from_value
IComplexImplementationDelegate0Result.from_value
IComplexImplementationSplitResult.from_value
"#
            ),
        );
        if runtime_available() {
            success(Command::new(python()).args(["-c", r#"
import pyviews as g
for name in ('IComplexImplementationDelegate0', 'IComplexImplementationDelegate0Result', 'IComplexImplementationSplitResult'):
    assert hasattr(getattr(g, name), 'from_value'), name
"#]).current_dir(&fixture.0)
        .env("PYTHONPATH", common::python_fixture_search_path(&fixture.0)).output().unwrap());
        }
    }
}

fn generate(metadata: &Path, output: &Path, lang: &str, selected: &str, extra: &[&str]) -> Output {
    let runtime = root()
        .join("bindings")
        .join("js")
        .join("dist")
        .join("winrt.js");
    let runtime = runtime.to_string_lossy().replace('\\', "/");
    Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(metadata)
        .args(["--output"])
        .arg(output)
        .args([
            "--lang",
            lang,
            "--class-name",
            selected,
            "--import-name",
            &runtime,
        ])
        .args(extra)
        .output()
        .unwrap()
}

fn success(output: Output) {
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn typecheck_js(output: &Path) {
    let require_runtime =
        std::env::var("DYNWINRT_REQUIRE_IMPLEMENTATION_RUNTIME").as_deref() == Ok("1");
    if !root()
        .join("bindings")
        .join("js")
        .join("dist")
        .join("winrt.d.ts")
        .is_file()
    {
        assert!(
            !require_runtime,
            "the native naming E2E requires built runtime declarations"
        );
        eprintln!("Native naming typechecks run after building bindings in the E2E job.");
        return;
    }
    let Some(tsc) = support::resolve_tsc_with_requirement(
        require_runtime || support::require_tsc(),
        "DYNWINRT_REQUIRE_IMPLEMENTATION_RUNTIME=1 / DYNWINRT_REQUIRE_TSC=1",
    ) else {
        return;
    };
    let mut options = support::StrictTscOptions::default();
    support::configure_node_types(&mut options, output, &root().join("bindings").join("js"));
    support::run_strict_tsc_with_options(&tsc, output, &options);
}

fn python() -> PathBuf {
    common::resolve_python()
}

fn typecheck_py(directory: &Path, source: &str) {
    let require_runtime =
        std::env::var("DYNWINRT_REQUIRE_IMPLEMENTATION_RUNTIME").as_deref() == Ok("1");
    let Some(mypy_python) = common::resolve_mypy_with_requirement(
        common::require_mypy() || require_runtime,
        "DYNWINRT_REQUIRE_MYPY=1 / DYNWINRT_REQUIRE_IMPLEMENTATION_RUNTIME=1",
    ) else {
        return;
    };
    fs::write(directory.join("consumer.py"), source).unwrap();
    success(
        Command::new(mypy_python)
            .args([
                "-m",
                "mypy",
                "--strict",
                "--no-incremental",
                "--follow-imports=silent",
                "consumer.py",
            ])
            .current_dir(directory)
            .env_remove("PYTHONPATH")
            .env(
                "MYPYPATH",
                common::python_fixture_mypy_path(directory, true),
            )
            .output()
            .unwrap(),
    );
}

fn runtime_available() -> bool {
    let available = Command::new(python())
        .args([
            "-c",
            "import dynwinrt; assert hasattr(dynwinrt, 'DynWinRTImplementationHandle')",
        ])
        .output()
        .is_ok_and(|result| result.status.success());
    assert!(
        available || std::env::var("DYNWINRT_REQUIRE_IMPLEMENTATION_RUNTIME").as_deref() != Ok("1"),
        "runtime naming regressions require the current Python binding"
    );
    available
}

fn typecheck_py_package(directory: &Path) {
    let require_runtime =
        std::env::var("DYNWINRT_REQUIRE_IMPLEMENTATION_RUNTIME").as_deref() == Ok("1");
    if let Some(mypy_python) = common::resolve_mypy_with_requirement(
        common::require_mypy() || require_runtime,
        "DYNWINRT_REQUIRE_MYPY=1 / DYNWINRT_REQUIRE_IMPLEMENTATION_RUNTIME=1",
    ) {
        success(
            Command::new(mypy_python)
                .args(["-m", "mypy", "--no-incremental", "--follow-imports=silent"])
                .arg(common::python_fixture_package(&directory.join("pyviews")))
                .current_dir(directory)
                .env_remove("PYTHONPATH")
                .env(
                    "MYPYPATH",
                    common::python_fixture_mypy_path(directory, true),
                )
                .output()
                .unwrap(),
        );
    }
}

fn write_python_module(package: &Path, module: &str, source: String, stub: String) {
    common::write_python_module_file(&package, &module, "py", &source);
    common::write_python_module_file(&package, &module, "pyi", &stub);
}

fn write_python_support(package: &Path, implementation_modules: &[String]) {
    for (name, source) in [
        ("__init__.py", String::new()),
        ("_runtime.py", python::generate_runtime_support_module()),
        ("_runtime.pyi", python_stub::generate_runtime_support_stub()),
        ("_typing.pyi", python_stub::generate_typing_support_module()),
        (
            "_implementation_types.pyi",
            python_stub::generate_implementation_pair_types(implementation_modules),
        ),
    ] {
        fs::write(package.join(name), source).unwrap();
    }
}

fn python_inventory(directory: &Path) -> Vec<serde_json::Value> {
    fs::read_to_string(directory.join(".dynwinrt-generated-types"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn python_handler_annotations_resolve_colliding_struct_and_interface_names() {
    let fixture = Fixture::new();
    let package = fixture.0.join("pyviews");
    fs::create_dir_all(&package).unwrap();
    let interface_type = |namespace: &str| TypeMeta::Interface {
        namespace: namespace.into(),
        name: "IValue".into(),
        iid: format!(
            "31d44731-6281-4900-b782-04030201091{}",
            if namespace == "Alpha" { 0 } else { 1 }
        ),
    };
    let payload = |namespace: &str| TypeMeta::Struct {
        namespace: namespace.into(),
        name: "Payload".into(),
        fields: vec![FieldMeta {
            name: "Value".into(),
            typ: TypeMeta::I32,
        }],
    };
    let array = |typ| TypeMeta::Array(Box::new(typ));
    let mut structs = Vec::new();
    let mut interfaces = Vec::new();
    for (namespace, peer_namespace) in [("Alpha", "Beta"), ("Beta", "Alpha")] {
        let this = interface_type(namespace);
        let peer = interface_type(peer_namespace);
        let structure = payload(namespace);
        let envelope = TypeMeta::Struct {
            namespace: namespace.into(),
            name: "Envelope".into(),
            fields: vec![FieldMeta {
                name: "Item".into(),
                typ: structure.clone(),
            }],
        };
        let callback = TypeMeta::Delegate {
            namespace: namespace.into(),
            name: "Callback".into(),
            iid: format!("31d44731-6281-4900-b782-04030201092{}", interfaces.len()),
        };
        let mut methods = Vec::new();
        for (name, typ) in [
            ("EchoStruct", structure.clone()),
            ("EchoSelf", this.clone()),
            ("EchoPeer", peer),
            ("EchoArray", array(structure.clone())),
            ("EchoEnvelope", envelope.clone()),
        ] {
            methods.push(MethodMeta {
                name: name.into(),
                vtable_index: 6 + methods.len(),
                params: vec![ParamMeta {
                    name: "value".into(),
                    typ: typ.clone(),
                    direction: ParamDirection::In,
                }],
                return_type: Some(typ),
                ..Default::default()
            });
        }
        methods.push(MethodMeta {
            name: "UseCallback".into(),
            vtable_index: 6 + methods.len(),
            params: vec![ParamMeta {
                name: "callback".into(),
                typ: callback.clone(),
                direction: ParamDirection::In,
            }],
            ..Default::default()
        });
        let TypeMeta::Interface { iid, .. } = this.clone() else {
            unreachable!()
        };
        interfaces.push(InterfaceMeta {
            namespace: namespace.into(),
            name: "IValue".into(),
            iid,
            methods,
            implementation_metadata: InterfaceImplementationMetadata {
                delegates: vec![ImplementationDelegateMeta {
                    typ: callback,
                    invoke: MethodMeta {
                        name: "Invoke".into(),
                        vtable_index: 3,
                        params: vec![
                            ParamMeta {
                                name: "value".into(),
                                typ: this.clone(),
                                direction: ParamDirection::In,
                            },
                            ParamMeta {
                                name: "owner".into(),
                                typ: this,
                                direction: ParamDirection::Out,
                            },
                        ],
                        return_type: Some(array(structure.clone())),
                        ..Default::default()
                    },
                }],
                ..Default::default()
            },
            ..Default::default()
        });
        structs.extend([structure, envelope]);
    }
    let identities = interfaces
        .iter()
        .map(InterfaceMeta::type_identity)
        .chain(structs.iter().map(TypeMeta::type_identity))
        .chain(interfaces.iter().flat_map(|interface| {
            interface
                .implementation_metadata
                .delegates
                .iter()
                .map(|delegate| delegate.typ.type_identity())
        }))
        .collect::<Vec<_>>();
    let context = python::PythonProjectionContext::packaged(identities.clone()).unwrap();
    let mut modules = Vec::new();
    let mut consumer = "from typing import assert_type\n".to_string();
    for interface in &interfaces {
        let namespace = &interface.namespace;
        let module = context.implementation_module_for_interface(interface);
        for delegate in &interface.implementation_metadata.delegates {
            let TypeMeta::Delegate {
                namespace,
                name,
                iid,
            } = &delegate.typ
            else {
                unreachable!()
            };
            let metadata = InterfaceMeta {
                namespace: namespace.clone(),
                name: name.clone(),
                iid: iid.clone(),
                methods: vec![
                    MethodMeta {
                        name: ".ctor".into(),
                        ..Default::default()
                    },
                    delegate.invoke.clone(),
                ],
                ..Default::default()
            };
            let module = context.implementation_module_for_interface(&metadata);
            common::write_python_module_file(
                &package,
                &module,
                "py",
                &python::generate_interface(&context, &metadata),
            );
            common::write_python_module_file(
                &package,
                &module,
                "pyi",
                &python_stub::generate_interface_stub(&context, &metadata),
            );
        }
        let helpers = python::implementation_helper_records(&context, interface);
        let helper = |key| {
            helpers
                .iter()
                .find(|helper| helper.key == key)
                .unwrap()
                .name
                .as_str()
        };
        for (extension, source) in [
            ("py", python::generate_interface(&context, interface)),
            (
                "pyi",
                python_stub::generate_interface_stub(&context, interface),
            ),
        ] {
            assert!(source.contains(&format!("Payload as {namespace}_Payload_struct")));
            assert!(source.contains(&format!(
                "def echo_struct(self, value: {namespace}_Payload_struct) -> {namespace}_Payload_struct: ..."
            )));
            assert!(
                source.contains("def echo_self(self, value: IValue | None) -> IValue | None: ...")
            );
            assert!(source.contains(&format!(
                "def echo_array(self, value: list[{namespace}_Payload_struct]) -> list[{namespace}_Payload_struct]: ..."
            )));
            assert!(source.contains("def __call__(self, value: IValue | DynWinRTValue | None, /)"));
            assert!(source.contains("    owner: IValue | None\n"));
            assert!(source.contains(&format!("    result: list[{namespace}_Payload_struct]\n")));
            assert!(!source.contains(&format!("{namespace}_IValue_interface")));
            common::write_python_module_file(&package, &module, extension, &source);
        }
        let peer = if namespace == "Alpha" {
            "Beta"
        } else {
            "Alpha"
        };
        consumer.push_str(&format!(
            "from pyviews.{module} import IValue as {namespace}, {handlers} as {namespace}Handlers, {delegate} as {namespace}Callback\n\
             from pyviews.{payload_module} import Payload as {namespace}Payload\n\
             from pyviews.{envelope_module} import Envelope as {namespace}Envelope\n\
             def check_{namespace}(handlers: {namespace}Handlers, value: {namespace}, peer: {peer}, payload: {namespace}Payload, callback: {namespace}Callback) -> None:\n\
             \x20   assert_type(handlers.echo_struct(payload), {namespace}Payload)\n\
             \x20   assert_type(handlers.echo_self(value), {namespace} | None)\n\
             \x20   assert_type(handlers.echo_peer(peer), {peer} | None)\n\
             \x20   assert_type(handlers.echo_array([payload]), list[{namespace}Payload])\n\
             \x20   assert_type(handlers.echo_envelope({namespace}Envelope(payload)).item, {namespace}Payload)\n\
             \x20   assert_type(callback(value)['owner'], {namespace} | None)\n\
             \x20   assert_type(callback(value)['result'], list[{namespace}Payload])\n",
            handlers = helper("handlers"),
            delegate = helper("delegate:0"),
            payload_module = context.implementation_module_for_type(&payload(namespace)),
            envelope_module = format!("{}.envelope", namespace.to_lowercase()),
        ));
        modules.push(module);
    }
    for structure in &structs {
        let module = context.implementation_module_for_type(structure);
        common::write_python_module_file(
            &package,
            &module,
            "py",
            &python::generate_struct(&context, structure).unwrap(),
        );
        common::write_python_module_file(
            &package,
            &module,
            "pyi",
            &python_stub::generate_struct_stub(&context, structure).unwrap(),
        );
    }
    let standalone =
        python::PythonProjectionContext::standalone(identities.into_iter().filter(|identity| {
            identity.kind() != Some(TypeIdentityKind::Delegate)
                || identity.namespace() == Some("Alpha")
        }))
        .unwrap();
    let standalone_payload = payload("Alpha");
    write_python_module(
        &package,
        &standalone.implementation_module_for_type(&standalone_payload),
        python::generate_struct(&standalone, &standalone_payload).unwrap(),
        python_stub::generate_struct_stub(&standalone, &standalone_payload).unwrap(),
    );
    let class = ClassMeta {
        namespace: "Alpha".into(),
        name: "Host".into(),
        full_name: "Alpha.Host".into(),
        static_interfaces: vec![InterfaceMeta {
            namespace: "Alpha".into(),
            name: "IHostStatics".into(),
            iid: "31d44731-6281-4900-b782-040302010930".into(),
            methods: vec![MethodMeta {
                name: "EchoEnvelope".into(),
                vtable_index: 6,
                params: vec![ParamMeta {
                    name: "value".into(),
                    typ: structs[1].clone(),
                    direction: ParamDirection::In,
                }],
                return_type: Some(structs[1].clone()),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };
    for (extension, source) in [
        (
            "py",
            python::generate_class(&standalone, &class, &Default::default()),
        ),
        (
            "pyi",
            python_stub::generate_class_stub(&standalone, &class, &Default::default()),
        ),
    ] {
        assert!(source.contains("class Payload:"));
        assert!(source.contains("class Envelope:"));
        assert!(!source.contains("Alpha_Payload_struct"));
        assert!(!source.contains("Alpha_Envelope_struct"));
        fs::write(
            common::python_fixture_package(&package).join(format!("alpha__host.{extension}")),
            source,
        )
        .unwrap();
    }
    for (extension, source) in [
        (
            "py",
            python::generate_struct(&standalone, &structs[1]).unwrap(),
        ),
        (
            "pyi",
            python_stub::generate_struct_stub(&standalone, &structs[1]).unwrap(),
        ),
    ] {
        assert!(!source.contains("class Payload:"));
        assert!(source.contains("from .alpha__payload import Payload as Alpha_Payload_struct"));
        fs::write(
            common::python_fixture_package(&package)
                .join(format!("alpha__standalone_envelope.{extension}")),
            source,
        )
        .unwrap();
    }
    consumer.push_str(
        "from pyviews.alpha__host import Host, Envelope as InlineEnvelope, Payload as InlinePayload\n\
         from pyviews.alpha__standalone_envelope import Envelope as StandaloneEnvelope\n\
         from pyviews.alpha__payload import Payload as StandalonePayload\n\
         assert_type(Host.echo_envelope(InlineEnvelope()), InlineEnvelope)\n\
         assert_type(InlineEnvelope().item, InlinePayload)\n\
         assert_type(StandaloneEnvelope().item, StandalonePayload)\n"
    );
    write_python_support(&package, &modules);
    typecheck_py(&fixture.0, &consumer);

    // Imported stubs are otherwise silenced by the consumer harness.
    typecheck_py_package(&fixture.0);
    if runtime_available() {
        success(Command::new(python()).args(["-B", "-c", r#"
import ast, importlib, pathlib, typing
for path in pathlib.Path('pyviews').rglob('*.py'):
    if path.name.startswith('_'):
        continue
    module = importlib.import_module('.'.join(path.with_suffix('').parts))
    for statement in ast.parse(path.read_text(encoding='utf-8')).body:
        if isinstance(statement, ast.If) and ast.unparse(statement.test) == 'TYPE_CHECKING':
            exec(compile(ast.Module(body=statement.body, type_ignores=[]), str(path), 'exec'), vars(module))
    for value in list(vars(module).values()):
        if isinstance(value, type) and value.__module__ == module.__name__:
            typing.get_type_hints(value)
            for name, method in vars(value).items():
                if value.__name__ == 'IValue' and not name.startswith('echo_'):
                    continue
                if callable(method) and hasattr(method, '__annotations__'):
                    typing.get_type_hints(method, vars(module))
    if hasattr(module, 'Envelope'):
        assert type(module.Envelope().item).__name__ == 'Payload'
    if path.stem == 'alpha__host':
        assert type(module.Envelope().item) is module.Payload
"#]).current_dir(&fixture.0)
        .env("PYTHONPATH", common::python_fixture_search_path(&fixture.0)).output().unwrap());
    }

    for source in [
        python::generate_interface(&standalone, &interfaces[0]),
        python_stub::generate_interface_stub(&standalone, &interfaces[0]),
    ] {
        assert!(source.contains("def echo_struct(self, value: Payload) -> Payload: ..."));
        assert!(source.contains("def echo_self(self, value: IValue | None) -> IValue | None: ..."));
        assert!(!source.contains("Alpha_Payload_struct"));
    }
}

fn collision_box_type() -> TypeMeta {
    TypeMeta::Parameterized {
        namespace: "Contoso".into(),
        name: "IBox`1".into(),
        piid: "31d44731-6281-4900-b782-040302010910".into(),
        args: vec![TypeMeta::String],
    }
}

fn collision_box_interface(methods: Vec<MethodMeta>) -> InterfaceMeta {
    let TypeMeta::Parameterized { piid, args, .. } = collision_box_type() else {
        unreachable!()
    };
    InterfaceMeta {
        namespace: "Contoso".into(),
        name: "IBox_String".into(),
        generic_piid: Some(piid),
        generic_name: Some("IBox`1".into()),
        generic_args: args,
        methods,
        ..Default::default()
    }
}

fn echo_type(name: &str, typ: TypeMeta, vtable_index: usize) -> MethodMeta {
    MethodMeta {
        name: name.into(),
        vtable_index,
        params: vec![ParamMeta {
            name: "value".into(),
            typ: typ.clone(),
            direction: ParamDirection::In,
        }],
        return_type: Some(typ),
        ..Default::default()
    }
}

#[test]
fn python_full_identity_collision_preserves_local_struct_declarations() {
    for packaged in [false, true] {
        let fixture = Fixture::new();
        let package = fixture.0.join("pyviews");
        fs::create_dir_all(&package).unwrap();
        let structure = TypeMeta::Struct {
            namespace: "Contoso".into(),
            name: "IBox_String".into(),
            fields: vec![FieldMeta {
                name: "Value".into(),
                typ: TypeMeta::I32,
            }],
        };
        let envelope = TypeMeta::Struct {
            namespace: "Contoso".into(),
            name: "Envelope".into(),
            fields: vec![FieldMeta {
                name: "Item".into(),
                typ: structure.clone(),
            }],
        };
        let generic = collision_box_interface(vec![echo_type("EchoSelf", collision_box_type(), 6)]);
        let host = InterfaceMeta {
            namespace: "Contoso".into(),
            name: "IHost".into(),
            iid: "31d44731-6281-4900-b782-040302010912".into(),
            methods: vec![
                echo_type("EchoEnvelope", envelope.clone(), 6),
                echo_type("EchoBox", collision_box_type(), 7),
            ],
            ..Default::default()
        };
        let class = ClassMeta {
            namespace: "Contoso".into(),
            name: "Host".into(),
            full_name: "Contoso.Host".into(),
            static_interfaces: vec![host.clone()],
            ..Default::default()
        };
        let context = python::PythonProjectionContext::new(
            [
                generic.type_identity(),
                host.type_identity(),
                structure.type_identity(),
                envelope.type_identity(),
            ],
            packaged,
        )
        .unwrap();
        let struct_alias = context.reference_name_for_type(&structure);
        assert_eq!(struct_alias, "IBox_String_Contoso_IBox_String_struct");
        let class_module = context.implementation_module(&TypeIdentity::named(
            TypeIdentityKind::Class,
            "Contoso",
            "Host",
        ));
        let interface_module = context.implementation_module_for_interface(&host);
        for (module, source, stub) in [
            (
                interface_module.clone(),
                python::generate_interface(&context, &host),
                python_stub::generate_interface_stub(&context, &host),
            ),
            (
                class_module.clone(),
                python::generate_class(&context, &class, &Default::default()),
                python_stub::generate_class_stub(&context, &class, &Default::default()),
            ),
        ] {
            for text in [&source, &stub] {
                if packaged {
                    // Unused transitive struct dependencies are pruned from host modules;
                    // the direct Envelope import keeps its module binding clean.
                    assert!(text.contains("from ..contoso.envelope import "));
                    assert!(!text.contains("class IBox_String:"));
                } else {
                    assert!(text.contains("class IBox_String:"));
                    assert!(text.contains("class Envelope:"));
                    assert!(!text.contains(&struct_alias), "{module}: {text}");
                }
            }
            if !packaged {
                assert!(source.contains("self.item = IBox_String() if item is None else item"));
                assert!(stub.contains("    item: 'IBox_String'\n"));
            }
            write_python_module(&package, &module, source, stub);
        }
        write_python_module(
            &package,
            &context.implementation_module_for_interface(&generic),
            python::generate_interface(&context, &generic),
            python_stub::generate_interface_stub(&context, &generic),
        );
        if packaged {
            for typ in [&structure, &envelope] {
                write_python_module(
                    &package,
                    &context.implementation_module_for_type(typ),
                    python::generate_struct(&context, typ).unwrap(),
                    python_stub::generate_struct_stub(&context, typ).unwrap(),
                );
            }
        }
        let modules = if packaged {
            vec![context.implementation_module_for_interface(&host)]
        } else {
            vec![]
        };
        write_python_support(&package, &modules);
        let (class_payload, interface_payload) = if packaged {
            let module = context.implementation_module_for_type(&structure);
            (module.clone(), module)
        } else {
            ("contoso__host".into(), "contoso__i_host".into())
        };
        let (class_envelope, interface_envelope) = if packaged {
            let module = context.implementation_module_for_type(&envelope);
            (module.clone(), module)
        } else {
            ("contoso__host".into(), "contoso__i_host".into())
        };
        typecheck_py(
            &fixture.0,
            &format!(
                "from typing import assert_type\n\
                 from pyviews.{class_module} import Host\n\
                 from pyviews.{interface_module} import IHost\n\
                 from pyviews.{class_envelope} import Envelope as ClassEnvelope\n\
                 from pyviews.{interface_envelope} import Envelope as InterfaceEnvelope\n\
                 from pyviews.{class_payload} import IBox_String as ClassPayload\n\
                 from pyviews.{interface_payload} import IBox_String as InterfacePayload\n\
                 assert_type(ClassEnvelope().item, ClassPayload)\n\
                 assert_type(InterfaceEnvelope().item, InterfacePayload)\n\
                 def check(interface: IHost) -> None:\n\
                 \x20   assert_type(Host.echo_envelope(ClassEnvelope()), ClassEnvelope)\n\
                 \x20   assert_type(interface.echo_envelope(InterfaceEnvelope()), InterfaceEnvelope)\n"
            ),
        );
        typecheck_py_package(&fixture.0);
        if runtime_available() {
            success(
                Command::new(python())
                    .args([
                        "-B",
                        "-c",
                        r#"
import importlib, sys, typing
for name in sys.argv[1:]:
    module = importlib.import_module('pyviews.' + name)
    envelope = module.Envelope()
    assert type(envelope.item).__name__ == 'IBox_String'
    assert typing.get_type_hints(module.Envelope.__init__)['item'] == type(envelope.item) | None
    if hasattr(module, 'IBox_String'):
        assert type(envelope.item) is module.IBox_String
"#,
                    ])
                    .args([class_module, interface_module])
                    .current_dir(&fixture.0)
                    .env("PYTHONPATH", common::python_fixture_search_path(&fixture.0))
                    .output()
                    .unwrap(),
            );
        }
    }
}

#[test]
fn python_full_identity_collision_imports_named_peer_not_generic_self() {
    for packaged in [false, true] {
        let fixture = Fixture::new();
        let package = fixture.0.join("pyviews");
        fs::create_dir_all(&package).unwrap();
        let mut peers = Vec::new();
        let mut methods = vec![echo_type("EchoSelf", collision_box_type(), 6)];
        for (namespace, method, iid) in [
            (
                "Contoso",
                "EchoPeer",
                "31d44731-6281-4900-b782-040302010911",
            ),
            (
                "Fabrikam",
                "EchoForeign",
                "31d44731-6281-4900-b782-040302010913",
            ),
        ] {
            let typ = TypeMeta::Interface {
                namespace: namespace.into(),
                name: "IBox_String".into(),
                iid: iid.into(),
            };
            methods.push(echo_type(method, typ.clone(), 6 + methods.len()));
            peers.push(InterfaceMeta {
                namespace: namespace.into(),
                name: "IBox_String".into(),
                iid: iid.into(),
                methods: vec![echo_type("EchoSelf", typ, 6)],
                ..Default::default()
            });
        }
        let generic = collision_box_interface(methods);
        let context = python::PythonProjectionContext::new(
            std::iter::once(generic.type_identity())
                .chain(peers.iter().map(InterfaceMeta::type_identity)),
            packaged,
        )
        .unwrap();
        let mut implementation_modules = Vec::new();
        for interface in std::iter::once(&generic).chain(&peers) {
            let module = context.implementation_module_for_interface(interface);
            let source = python::generate_interface(&context, interface);
            let stub = python_stub::generate_interface_stub(&context, interface);
            for text in [&source, &stub] {
                let prefix = if packaged { ".." } else { "." };
                assert!(!text.contains(&format!("from {prefix}{module} import ")));
                if interface.generic_piid.is_some() {
                    for peer in &peers {
                        let peer_module = context.implementation_module_for_interface(peer);
                        assert!(
                            text.contains(&format!("from {prefix}{peer_module} import ")),
                            "missing named peer import: {text}"
                        );
                    }
                }
            }
            write_python_module(&package, &module, source, stub);
            if packaged && interface.generic_piid.is_none() {
                implementation_modules.push(module);
            }
        }
        write_python_support(&package, &implementation_modules);
        let generic_module = context.implementation_module_for_interface(&generic);
        let generic_name = context.projected_name_for_interface(&generic);
        let peer_module = context.implementation_module_for_interface(&peers[0]);
        let peer_name = context.projected_name_for_interface(&peers[0]);
        let foreign_module = context.implementation_module_for_interface(&peers[1]);
        let foreign_name = context.projected_name_for_interface(&peers[1]);
        typecheck_py(
            &fixture.0,
            &format!(
                "from typing import assert_type\n\
                 from pyviews.{generic_module} import {generic_name} as Box\n\
                 from pyviews.{peer_module} import {peer_name} as Peer\n\
                 from pyviews.{foreign_module} import {foreign_name} as Foreign\n\
                 def check(box: Box, peer: Peer, foreign: Foreign) -> None:\n\
                 \x20   assert_type(box.echo_self(box), Box)\n\
                 \x20   assert_type(box.echo_peer(peer), Peer)\n\
                 \x20   assert_type(box.echo_foreign(foreign), Foreign)\n\
                 \x20   assert_type(peer.echo_self(peer), Peer)\n"
            ),
        );
        typecheck_py_package(&fixture.0);
        if runtime_available() {
            success(Command::new(python()).args(["-B", "-c", &format!(r#"
import ast, importlib, pathlib, typing
module = importlib.import_module('pyviews.{generic_module}')
for statement in ast.parse(pathlib.Path(module.__file__).read_text(encoding='utf-8')).body:
    if isinstance(statement, ast.If) and ast.unparse(statement.test) == 'TYPE_CHECKING':
        exec(compile(ast.Module(body=statement.body, type_ignores=[]), module.__file__, 'exec'), vars(module))
box = module.{generic_name}
peer = importlib.import_module('pyviews.{peer_module}').{peer_name}
foreign = importlib.import_module('pyviews.{foreign_module}').{foreign_name}
for method, expected in ((box.echo_self, box), (box.echo_peer, peer), (box.echo_foreign, foreign), (peer.echo_self, peer)):
    hints = typing.get_type_hints(method)
    assert hints['value'] is expected
    assert hints['return'] == expected | None
"#)]).current_dir(&fixture.0)
        .env("PYTHONPATH", common::python_fixture_search_path(&fixture.0)).output().unwrap());
        }
    }
}

fn snapshot(directory: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn visit(root: &Path, path: &Path, files: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(path).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(root, &path, files);
            } else {
                files.insert(
                    path.strip_prefix(root).unwrap().to_path_buf(),
                    fs::read(path).unwrap(),
                );
            }
        }
    }
    let mut files = BTreeMap::new();
    visit(directory, directory, &mut files);
    files
}

#[test]
fn helper_collision_keeps_real_metadata_types_and_owned_handler_exports() {
    let fixture = Fixture::new();
    let metadata = fixture.0.join("metadata").join("Names.winmd");
    names(
        &metadata,
        &[
            ("Contoso", "IValue", "ReadValue", 0x31d44731),
            ("Contoso", "IValueHandlers", "ReadRealInterface", 0x31d44732),
        ],
    );
    let js = fixture.0.join("js");
    let py = fixture.0.join("pyviews");
    success(generate(
        &metadata,
        &js,
        "js",
        "Contoso.IValue,Contoso.IValueHandlers",
        &[],
    ));
    success(generate(
        &metadata,
        &py,
        "py",
        "Contoso.IValue,Contoso.IValueHandlers",
        &[],
    ));
    typecheck_js(&js);
    let records = python_inventory(&py);
    let item = records
        .iter()
        .find(|record| record["identity"]["name"] == "IValue")
        .unwrap();
    let helper = item["implementation"]["handler_export"].as_str().unwrap();
    assert_ne!(helper, "IValueHandlers");
    typecheck_py(
        &fixture.0,
        &format!(
            r#"
from pyviews import IValue, IValueHandlers, {helper}
from pyviews.contoso.i_value_handlers import IValueHandlers as Deep
from typing import assert_type
class Handler:
    def read_value(self) -> int: return 1
class Real:
    def read_real_interface(self) -> int: return 2
handler: {helper} = Handler()
assert_type(IValue.implement(handler).value, IValue)
assert_type(Deep.implement(Real()).value, IValueHandlers)
with IValue.implement(handler, interfaces=[(IValueHandlers, Real())]) as impl:
    assert_type(impl.value, IValue)
"#
        ),
    );
    if runtime_available() {
        success(Command::new(python()).args(["-c", r#"
import pyviews as g
import dynwinrt as dw
from pyviews.contoso.i_value_handlers import IValueHandlers
assert g.IValueHandlers is IValueHandlers and hasattr(IValueHandlers, 'from_value')
class Handler:
    def read_value(self): return 1
class Real:
    def read_real_interface(self): return 2
with dw.RoApartment(1), g.IValue.implement(Handler(), interfaces=[(IValueHandlers, Real())]) as impl:
    assert impl.value.read_value() == 1
    other = IValueHandlers.from_implementation(impl)
    try: assert other.read_real_interface() == 2
    finally: dw.release_projected(other)
"#]).current_dir(&fixture.0)
        .env("PYTHONPATH", common::python_fixture_search_path(&fixture.0)).output().unwrap());
        success(Command::new("node").args(["-e", r#"
const assert = require('node:assert/strict');
const g = require('./js');
const deep = require('./js/contoso/IValueHandlers.js');
assert.equal(typeof g.IValueHandlers.implement, 'function');
const impl = g.IValue.implement({ readValue: () => 1 }, { interfaces: [[g.IValueHandlers, { readRealInterface: () => 2 }]] });
try {
    assert.equal(impl.value.readValue(), 1);
    const other = deep.IValueHandlers.fromImplementation(impl);
    try { assert.equal(other.readRealInterface(), 2); } finally { g.releaseProjected(other); }
} finally { impl.dispose(); }
"#]).current_dir(&fixture.0)
        .env("PYTHONPATH", common::python_fixture_search_path(&fixture.0)).output().unwrap());
    }
}

#[test]
fn incremental_helper_aliases_match_clean_generation_and_retain_unrelated_modules() {
    let fixture = Fixture::new();
    let initial = fixture.0.join("initial").join("Initial.winmd");
    let extra = fixture.0.join("extra").join("Extra.winmd");
    let combined = fixture.0.join("combined").join("Combined.winmd");
    let first = [
        ("AlphaBeta", "IWidget", "ReadAlphaBeta", 0x31d44733),
        ("Control", "IWidget", "ReadControl", 0x31d44734),
    ];
    let second = [("Alpha.Beta", "IWidget", "ReadAlphaDotBeta", 0x31d44735)];
    names(&initial, &first);
    names(&extra, &second);
    names(&combined, &[first.as_slice(), second.as_slice()].concat());
    for lang in ["js", "py"] {
        let incremental = fixture.0.join(format!("{lang}_incremental"));
        let clean = fixture.0.join(format!("{lang}_clean"));
        success(generate(
            &initial,
            &incremental,
            lang,
            "AlphaBeta.IWidget,Control.IWidget",
            &[],
        ));
        let retained = if lang == "js" {
            incremental.join("control\\IWidget.js")
        } else {
            common::python_package_dir(&incremental).join("control/i_widget.py")
        };
        let original = fs::read(&retained).unwrap();
        // New manifests retain helper identity and eligibility without old WinMD.
        success(generate(
            &extra,
            &incremental,
            lang,
            "Alpha.Beta.IWidget",
            &[],
        ));
        assert_eq!(original, fs::read(&retained).unwrap());
        success(generate(
            &combined,
            &clean,
            lang,
            "Alpha.Beta.IWidget,Control.IWidget,AlphaBeta.IWidget",
            &[],
        ));
        if lang == "js" {
            assert_eq!(
                fs::read(incremental.join("index.d.ts")).unwrap(),
                fs::read(clean.join("index.d.ts")).unwrap()
            );
            typecheck_js(&incremental);
            typecheck_js(&clean);
        } else {
            assert_eq!(
                fs::read(
                    common::python_fixture_package(&incremental).join("_implementation_types.pyi")
                )
                .unwrap(),
                fs::read(common::python_fixture_package(&clean).join("_implementation_types.pyi"))
                    .unwrap()
            );
            let exports = |path: &Path| {
                python_inventory(path)
                    .into_iter()
                    .map(|record| {
                        (
                            record["identity"].to_string(),
                            (
                                record["implementation"]["handler_export"].clone(),
                                record["implementation"]["interface_export"].clone(),
                            ),
                        )
                    })
                    .collect::<BTreeMap<_, _>>()
            };
            assert_eq!(exports(&incremental), exports(&clean));
            typecheck_py(
                &fixture.0,
                r#"
from py_incremental.alpha.beta.i_widget import IWidget as A
from py_incremental.alpha_beta.i_widget import IWidget as B
from py_incremental.control.i_widget import IWidget as C
class One:
    def read_alpha_dot_beta(self) -> int: return 1
class Two:
    def read_alpha_beta(self) -> int: return 2
class Three:
    def read_control(self) -> int: return 3
with A.implement(One(), interfaces=[(B, Two()), (C, Three())]) as impl:
    value: A = impl.value
"#,
            );
        }
        let before = snapshot(&incremental);
        success(generate(
            &extra,
            &incremental,
            lang,
            "Alpha.Beta.IWidget",
            &[],
        ));
        assert_eq!(
            before,
            snapshot(&incremental),
            "repeated {lang} append must be stable"
        );
    }
}

#[test]
fn appending_a_real_type_renames_only_the_retained_helper_not_its_interface() {
    let fixture = Fixture::new();
    let first = fixture.0.join("first").join("First.winmd");
    let second = fixture.0.join("second").join("Second.winmd");
    let both = fixture.0.join("both").join("Both.winmd");
    let definitions = [
        ("Contoso", "IValue", "ReadValue", 0x31d44761),
        ("Contoso", "IValueHandlers", "ReadRealInterface", 0x31d44762),
    ];
    names(&first, &definitions[..1]);
    names(&second, &definitions[1..]);
    names(&both, &definitions);
    for lang in ["js", "py"] {
        let output = fixture.0.join(format!("{lang}views"));
        let clean = fixture.0.join(format!("{lang}clean"));
        success(generate(&first, &output, lang, "Contoso.IValue", &[]));
        success(generate(
            &second,
            &output,
            lang,
            "Contoso.IValueHandlers",
            &[],
        ));
        success(generate(
            &both,
            &clean,
            lang,
            "Contoso.IValueHandlers,Contoso.IValue",
            &[],
        ));
        if lang == "js" {
            assert_eq!(
                fs::read(output.join("index.d.ts")).unwrap(),
                fs::read(clean.join("index.d.ts")).unwrap()
            );
            typecheck_js(&output);
            let source = fs::read_to_string(output.join("contoso").join("IValue.d.ts")).unwrap();
            assert!(source.contains("export type { IValueHandlers as "));
            assert!(
                source.contains("export class IValue")
                    || source.contains("export declare class IValue")
            );
        } else {
            let inventory = python_inventory(&output);
            let real = inventory
                .iter()
                .find(|record| record["identity"]["name"] == "IValueHandlers")
                .unwrap();
            assert_eq!(real["implementation"]["interface_export"], "IValueHandlers");
            typecheck_py(
                &fixture.0,
                r#"
from pyviews import IValue, IValueHandlers
class First:
    def read_value(self) -> int: return 1
class Second:
    def read_real_interface(self) -> int: return 2
with IValue.implement(First(), interfaces=[(IValueHandlers, Second())]) as impl:
    value: IValue = impl.value
"#,
            );
            if runtime_available() {
                success(Command::new(python()).args(["-c", "import pyviews as g; from pyviews.contoso.i_value_handlers import IValueHandlers; assert g.IValueHandlers is IValueHandlers; assert hasattr(g.IValueHandlers, 'from_value')"])
                    .current_dir(&fixture.0)
        .env("PYTHONPATH", common::python_fixture_search_path(&fixture.0)).output().unwrap());
            }
        }
        let previous = snapshot(&output);
        success(generate(
            &second,
            &output,
            lang,
            "Contoso.IValueHandlers",
            &[],
        ));
        assert_eq!(previous, snapshot(&output));
    }
}

#[test]
fn python_inventory_migration_uses_metadata_not_stub_text_and_fails_atomically() {
    let fixture = Fixture::new();
    let initial = fixture.0.join("initial").join("Initial.winmd");
    let extra = fixture.0.join("extra").join("Extra.winmd");
    names(&initial, &[("Original", "IFirst", "Read", 0x31d44741)]);
    names(&extra, &[("Extra", "ISecond", "Other", 0x31d44742)]);
    for (suffix, no_pyi) in [("typed", false), ("runtime", true)] {
        let output = fixture.0.join(suffix);
        success(generate(&initial, &output, "py", "Original.IFirst", &[]));
        let records = python_inventory(&output)
            .into_iter()
            .map(|mut record| {
                record.as_object_mut().unwrap().remove("schema_version");
                record.as_object_mut().unwrap().remove("implementation");
                record.to_string()
            })
            .collect::<Vec<_>>();
        fs::write(
            output.join(".dynwinrt-generated-types"),
            records.join("\n") + "\n",
        )
        .unwrap();
        if no_pyi {
            success(generate(
                &extra,
                &output,
                "py",
                "Extra.ISecond",
                &["--no-pyi"],
            ));
            assert!(
                !common::python_fixture_package(&output)
                    .join("_implementation_types.pyi")
                    .exists()
            );
        } else {
            let before = snapshot(&output);
            let rejected = generate(&extra, &output, "py", "Extra.ISecond", &[]);
            assert!(!rejected.status.success());
            let message = String::from_utf8_lossy(&rejected.stderr);
            assert!(
                message.contains("Original.IFirst") && message.contains("--ref"),
                "{message}"
            );
            assert_eq!(before, snapshot(&output));
            success(generate(
                &extra,
                &output,
                "py",
                "Extra.ISecond",
                &["--ref", initial.to_str().unwrap()],
            ));
            assert!(
                python_inventory(&output)
                    .iter()
                    .all(|record| record["schema_version"] == 2)
            );
            assert_eq!(
                fs::read_to_string(
                    common::python_fixture_package(&output).join("_implementation_types.pyi")
                )
                .unwrap()
                .matches(" import _ImplementationPair")
                .count(),
                2
            );
        }
    }
}

#[test]
fn python_root_exports_follow_single_to_ambiguous_owner_visibility() {
    for pyi in [true, false] {
        for first in ["Alpha", "Beta"] {
            check_root_owner_visibility(first, "IStable", pyi, false);
        }
    }
}

#[test]
fn python_root_visibility_changes_even_when_helper_names_do_not() {
    check_root_owner_visibility("Alpha", "IWidgetHandlers", true, false);
}

#[test]
fn python_root_exports_also_replace_regenerated_owners_with_empty_sets() {
    check_root_owner_visibility("Alpha", "IStable", true, true);
}

fn check_root_owner_visibility(first: &str, unrelated: &str, pyi: bool, regenerate_first: bool) {
    let fixture = Fixture::new();
    let alpha = ("Alpha", "IWidget", "ReadAlpha", 0x31d44791);
    let beta = ("Beta", "IWidget", "ReadBeta", 0x31d44792);
    let stable = ("Third", unrelated, "ReadThird", 0x31d44793);
    let (first_type, second_type) = if first == "Alpha" {
        (alpha, beta)
    } else {
        (beta, alpha)
    };
    let initial = fixture.0.join("initial").join("Initial.winmd");
    let extra = fixture.0.join("extra").join("Extra.winmd");
    let third = fixture.0.join("third").join("Third.winmd");
    let combined = fixture.0.join("combined").join("Combined.winmd");
    names(&initial, &[first_type]);
    names(&extra, &[second_type]);
    names(&third, &[stable]);
    names(&combined, &[alpha, beta, stable]);
    let output = fixture.0.join("incremental");
    let clean = fixture.0.join("clean");
    let options = if pyi { &[][..] } else { &["--no-pyi"][..] };
    success(generate(
        &initial,
        &output,
        "py",
        &format!("{}.IWidget", first_type.0),
        options,
    ));
    assert!(
        fs::read_to_string(common::python_fixture_package(&output).join("__init__.py"))
            .unwrap()
            .contains("\"IWidgetHandlers\"")
    );
    success(generate(
        &third,
        &output,
        "py",
        &format!("Third.{unrelated}"),
        options,
    ));
    let before = python_inventory(&output);
    let old_owner = before
        .iter()
        .find(|record| record["identity"]["namespace"] == first)
        .unwrap();
    let unchanged_module = before
        .iter()
        .find(|record| record["identity"]["namespace"] == "Third")
        .unwrap()["implementation"]["module"]
        .as_str()
        .unwrap();
    let unchanged_source =
        fs::read(common::python_module_file(&output, &unchanged_module, "py")).unwrap();
    let selected = if regenerate_first {
        "Alpha.IWidget,Beta.IWidget".to_string()
    } else {
        format!("{}.IWidget", second_type.0)
    };
    let extra_options = if regenerate_first {
        vec!["--ref", initial.to_str().unwrap()]
    } else {
        options.to_vec()
    };
    success(generate(&extra, &output, "py", &selected, &extra_options));
    success(generate(
        &combined,
        &clean,
        "py",
        &format!("Alpha.IWidget,Beta.IWidget,Third.{unrelated}"),
        options,
    ));
    let after = python_inventory(&output);
    if unrelated == "IWidgetHandlers" {
        let owner = after
            .iter()
            .find(|record| record["identity"]["namespace"] == first)
            .unwrap();
        assert_eq!(
            old_owner["implementation"]["helpers"],
            owner["implementation"]["helpers"]
        );
    }
    if runtime_available() {
        success(Command::new(python()).args(["-I", "-c", r#"
import importlib
import json
from pathlib import Path
import sys
sys.path[:0] = [str(Path(sys.argv[1]) / name / "src") for name in ("incremental", "clean")]
import incremental
import clean
namespace = {}
exec("from incremental import *", namespace)
exec("from clean import *", {})
assert set(incremental.__all__) == set(clean.__all__)
assert incremental._EXPORTS == clean._EXPORTS
assert "IWidget" not in incremental.__all__
for name in incremental.__all__:
    assert namespace[name] is getattr(incremental, name)
third_name = sys.argv[2]
assert hasattr(getattr(incremental, third_name), "from_value")
if third_name != "IWidgetHandlers":
    assert "IWidgetHandlers" not in incremental.__all__
records = [json.loads(line) for line in (Path(sys.argv[1]) / "incremental" / ".dynwinrt-generated-types").read_text().splitlines()]
views = {}
for ns in ("Alpha", "Beta"):
    record = next(record for record in records if record["identity"]["namespace"] == ns)
    facade = importlib.import_module("incremental." + ns.lower() + ".i_widget")
    namespace_module = importlib.import_module("incremental." + ns.lower())
    helper = record["implementation"]["handler_export"]
    assert getattr(facade, helper) is getattr(namespace_module, helper)
    assert helper not in incremental.__all__
    views[ns] = facade.IWidget
class Alpha:
    def read_alpha(self): return 17
class Beta:
    def read_beta(self): return 23
from dynwinrt import RoApartment, release_projected
with RoApartment(1), views["Alpha"].implement(Alpha(), interfaces=[(views["Beta"], Beta())]) as impl:
    assert impl.value.read_alpha() == 17
    other = views["Beta"].from_implementation(impl)
    try: assert other.read_beta() == 23
    finally: release_projected(other)
"#]).arg(&fixture.0).arg(unrelated).output().unwrap());
    }
    assert_eq!(
        fs::read_to_string(common::python_fixture_package(&output).join("__init__.py")).unwrap(),
        fs::read_to_string(common::python_fixture_package(&clean).join("__init__.py")).unwrap()
    );
    assert_eq!(
        unchanged_source,
        fs::read(common::python_module_file(&output, &unchanged_module, "py")).unwrap()
    );
    if pyi {
        assert_eq!(
            fs::read_to_string(common::python_fixture_package(&output).join("__init__.pyi"))
                .unwrap(),
            fs::read_to_string(common::python_fixture_package(&clean).join("__init__.pyi"))
                .unwrap()
        );
        assert_eq!(
            fs::read(common::python_fixture_package(&output).join("_implementation_types.pyi"))
                .unwrap(),
            fs::read(common::python_fixture_package(&clean).join("_implementation_types.pyi"))
                .unwrap()
        );
        let handler = |ns: &str| {
            after
                .iter()
                .find(|record| record["identity"]["namespace"] == ns)
                .unwrap()["implementation"]["handler_export"]
                .as_str()
                .unwrap()
        };
        typecheck_py(
            &fixture.0,
            &format!(
                r#"
from incremental import *
from incremental.alpha.i_widget import IWidget as AlphaWidget, {alpha_handler}
from incremental.beta.i_widget import IWidget as BetaWidget, {beta_handler}
from typing import assert_type
class Alpha:
    def read_alpha(self) -> int: return 17
class Beta:
    def read_beta(self) -> int: return 23
class Third:
    def read_third(self) -> int: return 31
a: {alpha_handler} = Alpha()
b: {beta_handler} = Beta()
with AlphaWidget.implement(a, interfaces=[(BetaWidget, b)]) as impl:
    assert_type(impl.value, AlphaWidget)
with {unrelated}.implement(Third()) as third:
    assert_type(third.value, {unrelated})
"#,
                alpha_handler = handler("Alpha"),
                beta_handler = handler("Beta")
            ),
        );
    } else {
        assert!(
            !common::python_fixture_package(&output)
                .join("__init__.pyi")
                .exists()
        );
        assert!(
            !common::python_fixture_package(&output)
                .join("_implementation_types.pyi")
                .exists()
        );
    }
    let repeated = snapshot(&output);
    success(generate(&extra, &output, "py", &selected, &extra_options));
    assert_eq!(repeated, snapshot(&output));
}

#[test]
fn typed_append_after_no_pyi_requires_regenerating_missing_declarations() {
    let fixture = Fixture::new();
    let first = fixture.0.join("first").join("First.winmd");
    let second = fixture.0.join("second").join("Second.winmd");
    names(&first, &[("Original", "IFirst", "Read", 0x31d44771)]);
    names(&second, &[("Extra", "ISecond", "Other", 0x31d44772)]);
    let output = fixture.0.join("pyviews");
    success(generate(
        &first,
        &output,
        "py",
        "Original.IFirst",
        &["--no-pyi"],
    ));
    assert!(
        !common::python_fixture_package(&output)
            .join("original/i_first.pyi")
            .exists()
    );
    let before = snapshot(&output);
    let rejected = generate(&second, &output, "py", "Extra.ISecond", &[]);
    assert!(!rejected.status.success());
    let error = String::from_utf8_lossy(&rejected.stderr);
    assert!(
        error.contains("retained .pyi") && error.contains("Original.IFirst"),
        "{error}"
    );
    assert_eq!(before, snapshot(&output));
    success(generate(
        &second,
        &output,
        "py",
        "Original.IFirst,Extra.ISecond",
        &["--ref", first.to_str().unwrap()],
    ));
    assert!(
        common::python_fixture_package(&output)
            .join("original/i_first.pyi")
            .is_file()
    );
    assert_eq!(
        fs::read_to_string(
            common::python_fixture_package(&output).join("_implementation_types.pyi")
        )
        .unwrap()
        .matches(" import _ImplementationPair")
        .count(),
        2
    );
}

#[test]
fn legacy_interface_module_cannot_override_a_current_runtime_class() {
    let fixture = Fixture::new();
    let first = fixture.0.join("first").join("First.winmd");
    names(&first, &[("Contoso", "IValue", "Read", 0x31d44781)]);
    let output = fixture.0.join("pyviews");
    success(generate(&first, &output, "py", "Contoso.IValue", &[]));
    let legacy = python_inventory(&output)
        .into_iter()
        .map(|mut record| {
            record.as_object_mut().unwrap().remove("schema_version");
            record.as_object_mut().unwrap().remove("implementation");
            record.to_string()
        })
        .collect::<Vec<_>>();
    fs::write(
        output.join(".dynwinrt-generated-types"),
        legacy.join("\n") + "\n",
    )
    .unwrap();
    let metadata = fixture.0.join("class.winmd");
    let mut file = writer::File::new("ClassPrecedence");
    let object = file.TypeRef("System", "Object");
    file.TypeDef(
        "Contoso",
        "IValue",
        writer::TypeDefOrRef::TypeRef(object),
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
    );
    fs::write(&metadata, file.into_stream()).unwrap();
    success(generate(&metadata, &output, "py", "Contoso.IValue", &[]));
    let inventory = python_inventory(&output);
    assert!(
        inventory
            .iter()
            .any(|record| record["kind"] == "class" && record["identity"]["name"] == "IValue")
    );
    assert!(
        !inventory
            .iter()
            .any(|record| record["kind"] == "interface" && record["identity"]["name"] == "IValue")
    );
    for extension in ["py", "pyi"] {
        assert!(
            !fs::read_to_string(
                common::python_fixture_package(&output).join(format!("__init__.{extension}"))
            )
            .unwrap()
            .contains("IValueHandlers")
        );
        assert!(
            !fs::read_to_string(
                common::python_fixture_package(&output)
                    .join(format!("contoso/i_value.{extension}"))
            )
            .unwrap()
            .contains("def implement(")
        );
    }
    assert!(
        !fs::read_to_string(
            common::python_fixture_package(&output).join("_implementation_types.pyi")
        )
        .unwrap()
        .contains("contoso.i_value")
    );
}

#[test]
fn inventory_migration_keeps_unlisted_interface_modules_private() {
    let fixture = Fixture::new();
    let initial = fixture.0.join("initial").join("Initial.winmd");
    let extra = fixture.0.join("extra").join("Extra.winmd");
    names(&initial, &[("Original", "IFirst", "Read", 0x31d44741)]);
    names(&extra, &[("Extra", "ISecond", "Other", 0x31d44742)]);
    let output = fixture.0.join("shared");
    success(generate(&initial, &output, "py", "Original.IFirst", &[]));
    let package = common::python_fixture_package(&output);
    // Model a shared-only interface in a package with v1 inventory records.
    let mut entry = python_inventory(&output).remove(0);
    entry.as_object_mut().unwrap().remove("schema_version");
    entry.as_object_mut().unwrap().remove("implementation");
    fs::write(output.join(".dynwinrt-generated-types"), entry.to_string()).unwrap();
    for directory in [&package, &package.join("original")] {
        for name in ["__init__.py", "__init__.pyi"] {
            let index = directory.join(name);
            let source = fs::read_to_string(&index).unwrap();
            fs::write(index, format!("{}\n", source.lines().next().unwrap())).unwrap();
        }
    }
    success(generate(
        &extra,
        &output,
        "py",
        "Extra.ISecond",
        &["--ref", initial.to_str().unwrap()],
    ));
    assert!(package.join("original/i_first.py").is_file());
    for file in [
        "__init__.py",
        "original/__init__.py",
        "_implementation_types.pyi",
    ] {
        assert!(
            !fs::read_to_string(package.join(file))
                .unwrap()
                .contains("i_first")
        );
    }
}

#[test]
fn legacy_migration_reuses_records_already_present_without_their_metadata() {
    let fixture = Fixture::new();
    let initial = fixture.0.join("initial").join("Initial.winmd");
    let extra = fixture.0.join("extra").join("Extra.winmd");
    names(&initial, &[("Original", "IFirst", "Read", 0x31d44741)]);
    names(&extra, &[("Extra", "ISecond", "Other", 0x31d44742)]);
    let third = fixture.0.join("third").join("Third.winmd");
    names(&third, &[("Last", "IThird", "Last", 0x31d44743)]);
    let output = fixture.0.join("partial");
    success(generate(&initial, &output, "py", "Original.IFirst", &[]));
    success(generate(&extra, &output, "py", "Extra.ISecond", &[]));
    let lines = python_inventory(&output)
        .into_iter()
        .map(|mut record| {
            if record["identity"]["name"] == "IFirst" {
                record.as_object_mut().unwrap().remove("schema_version");
                record.as_object_mut().unwrap().remove("implementation");
            }
            record.to_string()
        })
        .collect::<Vec<_>>();
    fs::write(
        output.join(".dynwinrt-generated-types"),
        lines.join("\n") + "\n",
    )
    .unwrap();
    let retained =
        fs::read(common::python_fixture_package(&output).join("extra/i_second.py")).unwrap();
    success(generate(
        &third,
        &output,
        "py",
        "Last.IThird",
        &["--ref", initial.to_str().unwrap()],
    ));
    assert_eq!(
        retained,
        fs::read(common::python_fixture_package(&output).join("extra/i_second.py")).unwrap()
    );
    assert!(
        python_inventory(&output)
            .iter()
            .all(|record| record["schema_version"] == 2)
    );
}

#[test]
fn implementation_pair_types_scales_past_pyright_depth_limit_and_avoids_unused_never() {
    let empty = python_stub::generate_implementation_pair_types(&[]);
    assert!(empty.contains("from typing import Never, TypeAlias"));
    assert!(empty.contains("_ImplementationPair: TypeAlias = Never"));

    let single = python_stub::generate_implementation_pair_types(&["mod_0".into()]);
    assert!(single.contains("from typing import TypeAlias\n"));
    assert!(!single.contains("Never"));
    assert!(!single.contains("Union"));
    assert!(single.contains("_ImplementationPair: TypeAlias = _Pair0\n"));

    let modules = (0..350).map(|i| format!("pair_{i}")).collect::<Vec<_>>();
    let large = python_stub::generate_implementation_pair_types(&modules);
    assert!(large.contains("from typing import TypeAlias, Union\n"));
    assert!(!large.contains("Never"));
    assert!(!large.contains(" | "));
    assert!(large.contains("_ImplementationPair: TypeAlias = Union[\n"));
    assert!(large.contains("    _Pair349,\n"));

    let fixture = Fixture::new();
    let pkg = fixture.0.join("large_pairs");
    fs::create_dir_all(&pkg).unwrap();
    fs::write(pkg.join("__init__.py"), "").unwrap();
    fs::write(pkg.join("py.typed"), "").unwrap();
    for module in &modules {
        fs::write(
            pkg.join(format!("{module}.pyi")),
            "from typing import TypeAlias\n_ImplementationPair: TypeAlias = tuple[int, str]\n",
        )
        .unwrap();
    }
    fs::write(pkg.join("_implementation_types.pyi"), &large).unwrap();
    fs::write(
        fixture.0.join("consumer.py"),
        "from large_pairs._implementation_types import _ImplementationPair\n\
         def accept(pair: _ImplementationPair) -> _ImplementationPair:\n\
         \x20   return pair\n",
    )
    .unwrap();

    if let Some(pyright) = common::resolve_pyright() {
        fs::write(
            fixture.0.join("pyrightconfig.json"),
            serde_json::json!({
                "extraPaths": [fixture.0],
                "typeCheckingMode": "strict",
                "reportUnusedImport": "error",
                "reportPrivateUsage": "none",
                "include": ["large_pairs/_implementation_types.pyi", "consumer.py"],
            })
            .to_string(),
        )
        .unwrap();
        let output = Command::new(&pyright)
            .args(["--project", fixture.0.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "pyright strict failed on 350-pair _implementation_types.pyi:\n{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    if let Some(python) = common::resolve_mypy() {
        let output = Command::new(&python)
            .args([
                "-m",
                "mypy",
                "--strict",
                "--no-incremental",
                "--cache-dir",
                fixture.0.join(".mypy-cache").to_str().unwrap(),
            ])
            .arg(pkg.join("_implementation_types.pyi"))
            .arg(fixture.0.join("consumer.py"))
            .env("MYPYPATH", &fixture.0)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "mypy --strict failed on 350-pair _implementation_types.pyi:\n{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
