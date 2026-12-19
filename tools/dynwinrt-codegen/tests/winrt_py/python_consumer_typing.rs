// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::common;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use dynwinrt_codegen::codegen::{python, python_stub};
use dynwinrt_codegen::meta::{ClassMeta, InterfaceMeta, MethodMeta, ParamDirection, ParamMeta};
use dynwinrt_codegen::types::{TypeIdentity, TypeIdentityKind, TypeKind, TypeMeta, TypeRef};
use windows_metadata::{MethodCallAttributes, Signature, Type, TypeAttributes, TypeName, writer};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("target")
            .join(format!(
                "pc{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn python() -> PathBuf {
    common::resolve_python()
}

fn diagnostics(output: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn has_mypy() -> bool {
    common::resolve_mypy().is_some()
}

#[test]
fn expected_negative_does_not_hide_checker_config_errors() {
    let fixture = Fixture::new();
    let negative = fixture.0.join("negative.py");
    fs::write(&negative, "def f(x: int) -> None: ...\nf('bad')\n").unwrap();

    fn rejects_stderr(
        checker: &str,
        rule: &str,
        check: impl FnOnce() -> Vec<String> + std::panic::UnwindSafe,
    ) {
        let panic = std::panic::catch_unwind(check)
            .expect_err("accepted negative diagnostics despite a malformed config");
        let message = panic.downcast_ref::<String>().unwrap();
        assert!(
            message.contains(&format!("unexpected {checker} stderr")),
            "{message}"
        );
        assert!(
            message.contains("negative.py") && message.contains(rule),
            "{message}"
        );
    }
    if let Some(python) = common::resolve_mypy() {
        fs::write(fixture.0.join("mypy.ini"), "strict = true\n").unwrap();
        rejects_stderr("mypy", "[arg-type]", || {
            crate::support::mypy_negative_errors(
                Command::new(&python)
                    .args(["-m", "mypy", "--strict", "--config-file", "mypy.ini"])
                    .current_dir(&fixture.0),
                &negative,
            )
        });
    }
    if let Some(pyright) = common::resolve_pyright() {
        fs::write(
            fixture.0.join("pyrightconfig.json"),
            r#"{"typeCheckingMode":"strictt"}"#,
        )
        .unwrap();
        rejects_stderr("pyright", "reportArgumentType", || {
            crate::support::pyright_negative_errors(
                Command::new(&pyright)
                    .args(["--project", "pyrightconfig.json"])
                    .arg(&negative)
                    .current_dir(&fixture.0),
                &negative,
            )
        });
    }
}

fn has_implementation_runtime() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    let available = *AVAILABLE.get_or_init(|| {
        Command::new(python())
            .args(["-c", "from dynwinrt import DynWinRTImplementationHandle"])
            .output()
            .is_ok_and(|output| output.status.success())
    });
    assert!(
        available || std::env::var("DYNWINRT_REQUIRE_IMPLEMENTATION_RUNTIME").as_deref() != Ok("1"),
        "DYNWINRT_REQUIRE_IMPLEMENTATION_RUNTIME=1 but the matching runtime is unavailable"
    );
    if !available {
        eprintln!("Skipping native consumers: set DYNWINRT_TEST_PYTHON to the matching runtime.");
    }
    available
}

fn typecheck(fixture: &Fixture, packages: &[&str], consumer: &str, errors: &[&str]) {
    typecheck_batch_with_imports(fixture, packages, &[(consumer, errors)], "normal");
}

fn typecheck_batch(fixture: &Fixture, packages: &[&str], cases: &[(&str, &[&str])]) {
    typecheck_batch_with_imports(fixture, packages, cases, "normal");
}

fn typecheck_batch_with_imports(
    fixture: &Fixture,
    packages: &[&str],
    cases: &[(&str, &[&str])],
    follow_imports: &str,
) {
    let mut files = Vec::with_capacity(cases.len());
    for (index, (consumer, errors)) in cases.iter().enumerate() {
        let name = format!("consumer_{index}.py");
        fs::write(fixture.0.join(&name), consumer).unwrap();
        files.push((name, *errors));
    }
    let has_errors = files.iter().any(|(_, errors)| !errors.is_empty());
    let installed = std::env::var("DYNWINRT_TEST_INSTALLED_RUNTIME").as_deref() == Ok("1");
    for source_stubs in if installed && follow_imports == "silent" {
        &[false][..]
    } else if installed {
        &[true, false][..]
    } else {
        &[true][..]
    } {
        let mut command = Command::new(python());
        command
            .args([
                "-B",
                "-m",
                "mypy",
                "--strict",
                "--no-incremental",
                "--follow-imports",
                follow_imports,
                "--no-pretty",
                "--show-error-codes",
                "--cache-dir",
                if *source_stubs {
                    ".mypy_cache_src"
                } else {
                    ".mypy_cache_inst"
                },
            ])
            .args(
                packages
                    .iter()
                    .map(|name| common::python_fixture_package(&fixture.0.join(name))),
            )
            .args(files.iter().map(|(name, _)| name.as_str()))
            .current_dir(&fixture.0)
            .env_remove("PYTHONPATH");
        command.env(
            "MYPYPATH",
            common::python_fixture_mypy_path(&fixture.0, *source_stubs),
        );
        let output = command.output().unwrap();
        let text = diagnostics(&output);
        if !has_errors {
            assert!(output.status.success(), "{text}");
        } else {
            assert_eq!(output.status.code(), Some(1), "{text}");
            let mut grouped: BTreeMap<String, Vec<&str>> = BTreeMap::new();
            let mut unexpected = Vec::new();
            for line in text.lines().filter(|line| line.contains(": error:")) {
                if let Some((file, _)) = line.split_once(':')
                    && files.iter().any(|(name, _)| name == file)
                {
                    grouped.entry(file.to_string()).or_default().push(line);
                } else {
                    unexpected.push(line);
                }
            }
            assert!(
                unexpected.is_empty(),
                "mypy reported unexpected errors outside consumers:\n{}\nfull output:\n{text}",
                unexpected.join("\n")
            );
            for (name, errors) in &files {
                let actual = grouped.get(name).map(Vec::as_slice).unwrap_or(&[]);
                assert_eq!(
                    actual.len(),
                    errors.len(),
                    "error count mismatch in {name}:\n{text}"
                );
                for (line, code) in actual.iter().zip(*errors) {
                    assert!(line.starts_with(&format!("{name}:")), "{text}");
                    assert!(line.ends_with(code), "{text}");
                }
            }
        }
    }
}

fn pyright_batch(fixture: &Fixture, cases: &[(&str, usize)]) {
    let Some(pyright) = common::resolve_pyright() else {
        return;
    };
    let mut files = Vec::with_capacity(cases.len());
    for (index, (consumer, expected_errors)) in cases.iter().enumerate() {
        let name = format!("pyright_consumer_{index}.py");
        fs::write(
            fixture.0.join(&name),
            format!("# pyright: strict\n{consumer}"),
        )
        .unwrap();
        files.push((name, *expected_errors));
    }
    common::python_fixture_pyright_config(&fixture.0);
    let mut cmd = Command::new(pyright);
    cmd.args(["--outputjson", "--pythonpath"])
        .arg(python())
        .args(files.iter().map(|(name, _)| name.as_str()))
        .current_dir(&fixture.0)
        .env_remove("PYTHONPATH");
    let output = cmd.output().unwrap();
    let text = diagnostics(&output);
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!("failed to parse pyright JSON output ({err}):\n{text}");
    });
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut unexpected = Vec::new();
    for diag in parsed["generalDiagnostics"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|d| d["severity"].as_str() == Some("error"))
    {
        let fname = diag["file"]
            .as_str()
            .and_then(|f| Path::new(f).file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("");
        if files.iter().any(|(name, _)| name == fname) {
            *counts.entry(fname.to_string()).or_default() += 1;
        } else {
            unexpected.push(diag.to_string());
        }
    }
    assert!(
        unexpected.is_empty(),
        "pyright reported errors outside consumers:\n{}\n{text}",
        unexpected.join("\n")
    );
    let total_expected: usize = files.iter().map(|(_, expected)| *expected).sum();
    for (name, expected) in &files {
        let actual = counts.get(name).copied().unwrap_or(0);
        assert_eq!(
            actual, *expected,
            "pyright error mismatch for {name}:\n{text}"
        );
    }
    assert_eq!(output.status.success(), total_expected == 0, "{text}");
}

fn typecheck_and_pyright_batch(
    fixture: &Fixture,
    packages: &[&str],
    mypy_cases: &[(&str, &[&str])],
    pyright_cases: &[(&str, usize)],
    follow_imports: &str,
) {
    typecheck_batch_with_imports(fixture, packages, mypy_cases, follow_imports);
    pyright_batch(fixture, pyright_cases);
}

fn parameter(typ: TypeMeta) -> ParamMeta {
    ParamMeta {
        name: "value".into(),
        typ,
        direction: ParamDirection::In,
    }
}

fn interface(name: &str, id: u32, methods: Vec<MethodMeta>) -> InterfaceMeta {
    InterfaceMeta {
        namespace: "Contoso".into(),
        name: name.into(),
        iid: format!("{id:08x}-1111-1111-1111-111111111111"),
        methods,
        ..Default::default()
    }
}

fn class(name: &str, interface: InterfaceMeta) -> ClassMeta {
    ClassMeta {
        namespace: "Contoso".into(),
        name: name.into(),
        full_name: format!("Contoso.{name}"),
        default_interface: Some(interface),
        is_referenced_as_value: true,
        ..Default::default()
    }
}

fn generate_fixture(fixture: &Fixture, package: &str) {
    let named = vec![MethodMeta {
        name: "get_Name".into(),
        vtable_index: 6,
        is_property_getter: true,
        return_type: Some(TypeMeta::String),
        ..Default::default()
    }];
    let item = interface("IItem", 1, named.clone());
    let unrelated = interface("IUnrelated", 2, named);
    let closable = InterfaceMeta {
        namespace: "Windows.Foundation".into(),
        name: "IClosable".into(),
        iid: "30d5a829-7fa4-4026-83bb-d75bae4ea99e".into(),
        methods: vec![MethodMeta {
            name: "Close".into(),
            vtable_index: 6,
            ..Default::default()
        }],
        ..Default::default()
    };
    let mut resource = class("Resource", item.clone());
    resource.required_interfaces.push(closable.clone());
    let mut derived = class("DerivedResource", item.clone());
    derived.required_interfaces.push(closable.clone());
    derived.base_class = Some(TypeRef {
        namespace: "Contoso".into(),
        name: "Resource".into(),
        kind: TypeKind::Class,
    });
    let content = interface(
        "IContent",
        3,
        vec![
            MethodMeta {
                name: "get_Content".into(),
                vtable_index: 6,
                is_property_getter: true,
                return_type: Some(TypeMeta::Object),
                ..Default::default()
            },
            MethodMeta {
                name: "put_Content".into(),
                vtable_index: 7,
                is_property_setter: true,
                params: vec![parameter(TypeMeta::Object)],
                ..Default::default()
            },
            MethodMeta {
                name: "SetObject".into(),
                vtable_index: 8,
                params: vec![parameter(TypeMeta::Object)],
                ..Default::default()
            },
            MethodMeta {
                name: "SetObjects".into(),
                vtable_index: 9,
                params: vec![parameter(TypeMeta::Array(Box::new(TypeMeta::Object)))],
                ..Default::default()
            },
            MethodMeta {
                name: "GetResources".into(),
                raw_name: "GetResources".into(),
                vtable_index: 10,
                return_type: Some(TypeMeta::Array(Box::new(TypeMeta::RuntimeClass {
                    namespace: "Contoso".into(),
                    name: "Resource".into(),
                    default_interface: Some(Box::new(TypeMeta::Interface {
                        namespace: "Contoso".into(),
                        name: "IItem".into(),
                        iid: "00000001-1111-1111-1111-111111111111".into(),
                    })),
                }))),
                ..Default::default()
            },
            MethodMeta {
                name: "GetCounts".into(),
                raw_name: "GetCounts".into(),
                vtable_index: 11,
                return_type: Some(TypeMeta::Array(Box::new(TypeMeta::I32))),
                ..Default::default()
            },
            MethodMeta {
                name: "GetItems".into(),
                raw_name: "GetItems".into(),
                vtable_index: 12,
                return_type: Some(TypeMeta::Array(Box::new(TypeMeta::Interface {
                    namespace: "Contoso".into(),
                    name: "IItem".into(),
                    iid: "00000001-1111-1111-1111-111111111111".into(),
                }))),
                ..Default::default()
            },
        ],
    );
    let classes = [
        resource,
        derived,
        class("Unrelated", unrelated.clone()),
        class("Content", content.clone()),
    ];
    let resource_type = TypeMeta::RuntimeClass {
        namespace: "Contoso".into(),
        name: "Resource".into(),
        default_interface: None,
    };
    let mut interfaces = vec![item, unrelated, closable, content];
    for (name, definition, piid, args) in [
        (
            "IVector_Object",
            "IVector`1",
            "913337e9-11a1-4345-a3a2-4e7f956e222d",
            vec![TypeMeta::Object],
        ),
        (
            "IVector_Resource",
            "IVector`1",
            "913337e9-11a1-4345-a3a2-4e7f956e222d",
            vec![resource_type.clone()],
        ),
        (
            "IMap_Object_Object",
            "IMap`2",
            "3c2925fe-8519-45c1-aa79-197b6718c1c1",
            vec![TypeMeta::Object, TypeMeta::Object],
        ),
        (
            "IMap_String_Object",
            "IMap`2",
            "3c2925fe-8519-45c1-aa79-197b6718c1c1",
            vec![TypeMeta::String, TypeMeta::Object],
        ),
        (
            "IMap_Resource_Resource",
            "IMap`2",
            "3c2925fe-8519-45c1-aa79-197b6718c1c1",
            vec![resource_type.clone(), resource_type],
        ),
        (
            "IMap_Guid_Object",
            "IMap`2",
            "3c2925fe-8519-45c1-aa79-197b6718c1c1",
            vec![TypeMeta::Guid, TypeMeta::Object],
        ),
    ] {
        let methods = if definition == "IVector`1" {
            vec![
                MethodMeta {
                    name: "GetAt".into(),
                    vtable_index: 6,
                    params: vec![ParamMeta {
                        name: "index".into(),
                        typ: TypeMeta::U32,
                        direction: ParamDirection::In,
                    }],
                    return_type: Some(args[0].clone()),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Append".into(),
                    vtable_index: 13,
                    params: vec![parameter(args[0].clone())],
                    ..Default::default()
                },
            ]
        } else if definition == "IMap`2" {
            vec![MethodMeta {
                name: "Insert".into(),
                raw_name: "Insert".into(),
                vtable_index: 10,
                params: vec![
                    ParamMeta {
                        name: "key".into(),
                        typ: args[0].clone(),
                        direction: ParamDirection::In,
                    },
                    ParamMeta {
                        name: "value".into(),
                        typ: args[1].clone(),
                        direction: ParamDirection::In,
                    },
                ],
                return_type: Some(TypeMeta::Bool),
                collection_inputs: vec![
                    (0, dynwinrt_codegen::meta::CollectionInputRole::Key),
                    (1, dynwinrt_codegen::meta::CollectionInputRole::Value),
                ],
                ..Default::default()
            }]
        } else {
            Vec::new()
        };
        interfaces.push(InterfaceMeta {
            namespace: "Windows.Foundation.Collections".into(),
            name: name.into(),
            generic_name: Some(definition.into()),
            generic_piid: Some(piid.into()),
            generic_args: args,
            methods,
            ..Default::default()
        });
    }
    let identities = classes
        .iter()
        .map(|class| TypeIdentity::named(TypeIdentityKind::Class, &class.namespace, &class.name))
        .chain(interfaces.iter().map(InterfaceMeta::type_identity));
    let context = python::PythonProjectionContext::new(identities, true).unwrap();
    let directory = fixture.0.join(package);
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join("__init__.py"), "").unwrap();
    fs::write(directory.join("__init__.pyi"), "").unwrap();
    fs::write(
        directory.join("_runtime.py"),
        python::generate_runtime_support_module(),
    )
    .unwrap();
    fs::write(
        directory.join("_runtime.pyi"),
        python_stub::generate_runtime_support_stub(),
    )
    .unwrap();
    fs::write(
        directory.join("_typing.pyi"),
        python_stub::generate_typing_support_module(),
    )
    .unwrap();
    fs::write(
        directory.join("_implementation_types.pyi"),
        python_stub::generate_implementation_pair_types(&[]),
    )
    .unwrap();
    let shared = interfaces.iter().map(|iface| iface.iid.clone()).collect();
    for iface in interfaces {
        let module = context.implementation_module(&iface.type_identity());
        fs::write(
            directory.join(format!("{module}.py")),
            python::generate_interface(&context, &iface),
        )
        .unwrap();
        fs::write(
            directory.join(format!("{module}.pyi")),
            python_stub::generate_interface_stub(&context, &iface),
        )
        .unwrap();
    }
    for class in classes {
        let identity = TypeIdentity::named(TypeIdentityKind::Class, &class.namespace, &class.name);
        let module = context.implementation_module(&identity);
        fs::write(
            directory.join(format!("{module}.py")),
            python::generate_class(&context, &class, &shared),
        )
        .unwrap();
        fs::write(
            directory.join(format!("{module}.pyi")),
            python_stub::generate_class_stub(&context, &class, &shared),
        )
        .unwrap();
    }
}

#[test]
fn strict_consumers_separate_instances_factories_and_native_object_inputs() {
    if !has_mypy() {
        return;
    }
    let fixture = Fixture::new();
    generate_fixture(&fixture, "first");
    generate_fixture(&fixture, "second");
    let resource = TypeIdentity::named(TypeIdentityKind::Class, "Contoso", "Resource");
    let resource_map_module = common::python_module(TypeIdentity::closed_generic(
        TypeIdentityKind::Interface,
        "Windows.Foundation.Collections",
        "IMap`2",
        [resource.clone(), resource],
    ));
    let nullable_keys_mypy = r#"from typing import assert_type
from dynwinrt import DynWinRTValue
from first._typing import _DynWinRTObjectReturn
from first.contoso__resource import Resource
from first.windows__foundation__collections__i_map_object_object import IMap_Object_Object
from first.__RESOURCE_MAP_MODULE__ import IMap_Resource_Resource

def nullable_reference_keys(
    objects: IMap_Object_Object, resources: IMap_Resource_Resource,
    resource: Resource
) -> None:
    objects[None] = None
    assert_type(objects[None], _DynWinRTObjectReturn)
    resources[None] = None
    resources.update({None: None})
    resources.update({resource: resource})
    resources.update([(None, resource), (resource, None)])
    assert_type(resources.setdefault(resource, resource), Resource | None)
    assert_type(resources.setdefault(None, None), Resource | None)
    assert_type(resources[None], Resource | None)
"#
    .replace("__RESOURCE_MAP_MODULE__", &resource_map_module);
    let nullable_keys_pyright = r#"from typing import assert_type
from first._typing import _DynWinRTObjectReturn  # pyright: ignore[reportPrivateUsage]
from first.contoso__resource import Resource
from first.windows__foundation__collections__i_map_object_object import IMap_Object_Object
from first.__RESOURCE_MAP_MODULE__ import IMap_Resource_Resource

def nullable_reference_keys(
    objects: IMap_Object_Object, resources: IMap_Resource_Resource
) -> None:
    objects[None] = None
    assert_type(objects[None], _DynWinRTObjectReturn)
    resources[None] = None
    resources.update({None: None})
    assert_type(resources.setdefault(None, None), Resource | None)
    assert_type(resources[None], Resource | None)
"#
    .replace("__RESOURCE_MAP_MODULE__", &resource_map_module);
    let invalid_key_mypy = r#"from first.windows__foundation__collections__i_map_guid_object import IMap_Guid_Object
from first.windows__foundation__collections__i_map_string_object import IMap_String_Object
from uuid import UUID

def invalid_key(guid: IMap_Guid_Object, string: IMap_String_Object) -> None:
    guid[None] = None
    guid.get(None)
    guid.update({None: None})
    guid.setdefault(None, None)
    string[None] = None
    string.get(None)
    string.update({None: None})
    string.setdefault(None, None)
"#;
    let invalid_key_pyright = r#"from first.windows__foundation__collections__i_map_guid_object import IMap_Guid_Object
from first.windows__foundation__collections__i_map_string_object import IMap_String_Object

def invalid_key(guid: IMap_Guid_Object, string: IMap_String_Object) -> None:
    guid[None] = None
    guid.get(None)
    guid.update({None: None})
    guid.setdefault(None, None)
    string[None] = None
    string.get(None)
    string.update({None: None})
    string.setdefault(None, None)
"#;
    typecheck_and_pyright_batch(
        &fixture,
        &["first", "second"],
        &[
            (
                r#"from typing import assert_type
from dynwinrt import DynWinRTValue, _DynWinRTProjector
from first.contoso__i_item import IItem
from first.contoso__resource import Resource, ResourceLike
from first._typing import _DynWinRTObjectReturn
from first.contoso__derived_resource import DerivedResource
from first.contoso__content import Content
from first.windows__foundation__collections__i_map_object_object import IMap_Object_Object
from first.windows__foundation__collections__i_vector_object import IVector_Object
from first.windows__foundation__collections__i_vector_resource import IVector_Resource
from second.contoso__i_item import IItem as OtherItem
from second.contoso__derived_resource import DerivedResource as OtherDerived

def use_item(value: IItem) -> str:
    return value.name

def use_base(value: ResourceLike) -> str:
    with value as entered:
        assert_type(entered, ResourceLike)
        return entered.name

def valid(raw: DynWinRTValue, resource: Resource, derived: DerivedResource,
          other: OtherDerived, item: OtherItem, content: Content) -> None:
    use_item(resource)
    use_item(derived)
    use_item(other)
    use_item(item)
    use_base(derived)
    use_base(other)
    with derived as entered:
        assert_type(entered, DerivedResource)
    projector: _DynWinRTProjector[IItem] = IItem
    assert_type(projector.from_value(raw), IItem)
    assert_type(IItem.from_value(raw), IItem)
    assert_type(resource.as_interface(IItem), IItem)
    assert_type(resource.as_interface(OtherItem), OtherItem)
    assert_type(content.content, _DynWinRTObjectReturn)
    content.content = resource
    content.content = other
    content.content = item
    content.content = raw
    content.set_object(derived)
    content.set_objects([resource, other, item, raw])

def collections(resource: Resource, derived: OtherDerived, raw: DynWinRTValue,
                vector: IVector_Object, resources: IVector_Resource,
                mapping: IMap_Object_Object) -> None:
    vector[0] = resource
    vector[1:2] = [resource, derived, raw]
    vector.insert(0, derived)
    vector.append(derived)
    assert_type(vector.extend([resource, derived, raw, None]), None)
    assert_type(vector.__iadd__([resource, derived, raw, None]), IVector_Object)
    resources[0] = derived
    resources[1:2] = [resource, derived]
    resources.insert(0, derived)
    resources.append(derived)
    assert_type(resources.extend([resource, derived, None]), None)
    assert_type(resources.__iadd__([resource, derived, None]), IVector_Resource)
    mapping[resource] = derived
    mapping.update({resource: derived, raw: raw, None: None})
    mapping.update([(resource, derived), (raw, raw), (None, None)])
    assert_type(mapping.setdefault(resource, derived), _DynWinRTObjectReturn)
    assert_type(vector[0], _DynWinRTObjectReturn)
    assert_type(vector[:], list[_DynWinRTObjectReturn])
    assert_type(resources[0], Resource | None)
    assert_type(mapping[resource], _DynWinRTObjectReturn)
    del mapping[resource]
"#,
                &[],
            ),
            (
                r#"from dynwinrt import DynWinRTValue, DynWinRtDelegate
from first.contoso__i_item import IItem
from first.contoso__i_unrelated import IUnrelated
from first.contoso__resource import Resource, ResourceLike
from first.contoso__unrelated import Unrelated
from first.contoso__content import Content
from first.windows__foundation__collections__i_map_object_object import IMap_Object_Object
from first.windows__foundation__collections__i_vector_object import IVector_Object
from first.windows__foundation__collections__i_vector_resource import IVector_Resource
from second.contoso__unrelated import Unrelated as OtherUnrelated

class WrongObject:
    _obj: int = 42

def use_item(value: IItem) -> None:
    pass

def use_base(value: ResourceLike) -> None:
    pass

def invalid(raw: DynWinRTValue, resource: Resource, unrelated: Unrelated,
            other: OtherUnrelated, interface: IUnrelated, content: Content) -> None:
    use_item(unrelated)
    use_item(other)
    use_item(interface)
    use_base(unrelated)
    resource.as_interface(Resource)
    content.content = object()
    content.content = 42
    content.content = 3.14
    content.content = Resource
    content.set_object(WrongObject())
    content.set_objects([42])

def invalid_collections(resource: Resource, unrelated: Unrelated,
                       vector: IVector_Object, resources: IVector_Resource,
                       mapping: IMap_Object_Object) -> None:
    vector[0] = object()
    vector[0] = [resource]
    vector[:] = resource
    vector[:] = [42]
    vector.extend([object()])
    vector += [WrongObject()]
    resources[0] = unrelated
    resources.append(unrelated)
    resources.extend([unrelated])
    resources += [unrelated]
    mapping[WrongObject()] = resource
    mapping[resource] = object()
"#,
                &[
                    "[arg-type]",
                    "[arg-type]",
                    "[arg-type]",
                    "[arg-type]",
                    "[arg-type]",
                    "[assignment]",
                    "[assignment]",
                    "[assignment]",
                    "[assignment]",
                    "[arg-type]",
                    "[list-item]",
                    "[call-overload]",
                    "[call-overload]",
                    "[call-overload]",
                    "[list-item]",
                    "[list-item]",
                    "[list-item]",
                    "[call-overload]",
                    "[arg-type]",
                    "[list-item]",
                    "[list-item]",
                    "[index]",
                    "[assignment]",
                ],
            ),
            (&nullable_keys_mypy, &[]),
            (
                invalid_key_mypy,
                &[
                    "[index]",
                    "[call-overload]",
                    "[type-var]",
                    "[arg-type]",
                    "[index]",
                    "[call-overload]",
                    "[type-var]",
                    "[arg-type]",
                ],
            ),
        ],
        &[(&nullable_keys_pyright, 0), (invalid_key_pyright, 10)],
        "normal",
    );
}

#[test]
fn reference_array_results_preserve_null_elements() {
    if !has_mypy() {
        return;
    }
    let fixture = Fixture::new();
    generate_fixture(&fixture, "views");
    let source = fs::read_to_string(
        common::python_fixture_package(&fixture.0.join("views")).join("contoso__content.py"),
    )
    .unwrap();
    assert!(source.contains("def get_resources(self) -> list[Resource | None]:"));
    assert!(source.contains("_dynwinrt_wrap_values('contoso__resource', 'Resource'"));
    assert!(source.contains("def get_items(self) -> list[IItem | None]:"));
    assert!(source.contains("_dynwinrt_wrap_values('contoso__i_item', 'IItem'"));
    assert!(source.contains("def get_counts(self) -> list[int]:"));
    let valid = r#"from typing import assert_type
from views.contoso__content import Content
from views.contoso__i_item import IItem
from views.contoso__resource import Resource

def consume(content: Content) -> list[str]:
    resources = content.get_resources()
    assert_type(resources, list[Resource | None])
    assert_type(content.get_items(), list[IItem | None])
    assert_type(content.get_counts(), list[int])
    return [resource.name for resource in resources if resource is not None]
"#;
    let invalid = r#"from views.contoso__content import Content

def consume(content: Content) -> str:
    return content.get_resources()[0].name
"#;
    typecheck_and_pyright_batch(
        &fixture,
        &["views"],
        &[(valid, &[]), (invalid, &["[union-attr]"])],
        &[(valid, 0), (invalid, 1)],
        "normal",
    );

    if has_implementation_runtime() {
        let script = r#"from dynwinrt import RoApartment, project_as, projected_lifetime_scope
from views.contoso__content import Content
from views.contoso__i_content import IContent

class ContentHandlers:
    def get_content(self):
        return None

    def set_content(self, _value):
        pass

    def set_object(self, _value):
        pass

    def set_objects(self, _value):
        pass

    def get_resources(self):
        return [None]

    def get_counts(self):
        return [1, 2]

    def get_items(self):
        return [None]

with RoApartment(1), projected_lifetime_scope():
    with IContent.implement(ContentHandlers()) as owner:
        content = project_as(owner.value, Content)
        resources = content.get_resources()
        assert isinstance(resources, list)
        assert resources == [None]
        items = content.get_items()
        assert isinstance(items, list)
        assert items == [None]
        counts = content.get_counts()
        assert isinstance(counts, list)
        assert counts == [1, 2]
print("nullable-reference-array-native-ok", flush=True)
"#;
        fs::write(fixture.0.join("reference_array_runtime.py"), script).unwrap();
        let output = Command::new(python())
            .args(["-B", "reference_array_runtime.py"])
            .current_dir(&fixture.0)
            .env("PYTHONPATH", common::python_fixture_search_path(&fixture.0))
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", diagnostics(&output));
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("nullable-reference-array-native-ok"),
            "{}",
            diagnostics(&output)
        );
    }
}

#[test]
fn real_windows_consumers_accept_file_stream_content_and_composition_instances() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        return;
    };
    if !has_mypy() {
        return;
    }
    let fixture = Fixture::new();
    let output = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--class-name",
            "Windows.Storage.FileIO,Windows.Storage.StorageFile,\
             Windows.Media.Playback.MediaPlayer,Windows.Media.SpeechSynthesis.SpeechSynthesisStream,\
             Windows.UI.Xaml.Controls.Button,Windows.UI.Xaml.Controls.TextBlock,\
             Windows.UI.Composition.ExpressionAnimation,Windows.UI.Composition.ContainerVisual",
            "--lang",
            "py",
            "--output",
        ])
        .arg(fixture.0.join("sdk"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", diagnostics(&output));
    typecheck(
        &fixture,
        &["sdk"],
        r#"from typing import assert_type
from dynwinrt import DynWinRTValue
from sdk._typing import _DynWinRTObjectReturn
from sdk.windows.storage import FileIO, StorageFile
from sdk.windows.media.playback import MediaPlayer
from sdk.windows.media.speech_synthesis import SpeechSynthesisStream
from sdk.windows.storage.streams import Buffer, IBuffer
from sdk.windows.ui.xaml.controls import Button, TextBlock
from sdk.windows.ui.composition import ContainerVisual, ExpressionAnimation

async def file_io(file: StorageFile) -> str:
    await FileIO.write_text_async(file, "hello")
    await FileIO.append_text_async(file, " world")
    return await FileIO.read_text_async(file)

def stream_source(player: MediaPlayer, stream: SpeechSynthesisStream) -> None:
    player.set_stream_source(stream)

def buffer_view(buffer: Buffer, data: bytes) -> IBuffer:
    assert_type(IBuffer.from_bytes(data), IBuffer)
    assert_type(buffer.as_interface(IBuffer), IBuffer)
    return buffer

def content(button: Button, text: TextBlock) -> None:
    assert_type(button.content, _DynWinRTObjectReturn)
    button.content = text

def reference(animation: ExpressionAnimation, visual: ContainerVisual) -> None:
    animation.set_reference_parameter("target", visual)
    with visual as entered:
        assert_type(entered, ContainerVisual)
"#,
        &[],
    );
}

#[test]
fn interface_factory_preserves_subclass_types_and_runtime_identity() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        return;
    };
    if !has_mypy() {
        return;
    }
    let fixture = Fixture::new();
    let output = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--class-name",
            "Windows.Storage.Streams.Buffer",
            "--lang",
            "py",
            "--output",
        ])
        .arg(fixture.0.join("sdk"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", diagnostics(&output));
    let prelude = r#"from typing import assert_type
from dynwinrt import DynWinRTValue
from sdk.windows.storage.streams import Buffer, IBuffer

class TaggedBuffer(IBuffer):
    def tag(self) -> str:
        return "tagged"

class SpecializedBuffer(TaggedBuffer):
    pass
"#;
    let valid = format!(
        r#"{prelude}
from dynwinrt import _DynWinRTProjector

def valid(raw: DynWinRTValue, buffer: Buffer, factory: type[TaggedBuffer]) -> None:
    assert_type(IBuffer.from_value(raw), IBuffer)
    assert_type(TaggedBuffer.from_value(raw), TaggedBuffer)
    assert_type(SpecializedBuffer.from_value(raw), SpecializedBuffer)
    assert_type(factory.from_value(raw), TaggedBuffer)
    assert_type(TaggedBuffer.from_value(raw).tag(), str)
    assert_type(buffer.as_interface(IBuffer), IBuffer)
    assert_type(buffer.as_interface(TaggedBuffer), TaggedBuffer)
    assert_type(buffer.as_interface(SpecializedBuffer), SpecializedBuffer)
    projector: _DynWinRTProjector[TaggedBuffer] = TaggedBuffer
    assert_type(projector.from_value(raw), TaggedBuffer)
    assert_type(TaggedBuffer.from_bytes(b"static factory"), IBuffer)
    assert_type(memoryview(buffer), memoryview)
    assert_type(memoryview(IBuffer.from_value(raw)), memoryview)
    assert_type(memoryview(TaggedBuffer.from_value(raw)), memoryview)
    assert_type(IBuffer.from_bytes(memoryview(buffer)), IBuffer)
    assert_type(Buffer.from_bytes(memoryview(buffer)), Buffer)
"#
    );
    let invalid = format!(
        r#"{prelude}
def invalid(raw: DynWinRTValue, buffer: Buffer) -> None:
    TaggedBuffer.from_value(object())
    tagged: TaggedBuffer = IBuffer.from_value(raw)
    specialized: SpecializedBuffer = TaggedBuffer.from_value(raw)
    IBuffer.from_value(raw).tag()
    static_result: TaggedBuffer = TaggedBuffer.from_bytes(b"base result")
    buffer.as_interface(Buffer)
"#
    );
    typecheck_batch(
        &fixture,
        &["sdk"],
        &[
            (&valid, &[]),
            (
                &invalid,
                &[
                    "[arg-type]",
                    "[assignment]",
                    "[assignment]",
                    "[attr-defined]",
                    "[assignment]",
                    "[arg-type]",
                ],
            ),
        ],
    );
    if has_implementation_runtime() {
        fs::write(
            fixture.0.join("factory_runtime.py"),
            format!(
                r#"{prelude}
import collections.abc
import hashlib
import io
import sys
from dynwinrt import RoApartment, projected_lifetime_scope, release_projected

with RoApartment(1), projected_lifetime_scope():
    buffer = Buffer.from_bytes(b"subclass factory")
    base = IBuffer.from_value(buffer._obj)
    tagged = TaggedBuffer.from_value(buffer._obj)
    specialized = SpecializedBuffer.from_value(buffer._obj)
    assert type(base) is IBuffer
    assert type(tagged) is TaggedBuffer
    assert type(specialized) is SpecializedBuffer
    assert tagged.tag() == "tagged"
    assert specialized.to_bytes() == b"subclass factory"
    assert TaggedBuffer.from_value(tagged._obj) is tagged
    assert buffer.as_interface(TaggedBuffer) is tagged
    assert buffer.as_interface(SpecializedBuffer) is specialized
    assert type(TaggedBuffer.from_bytes(b"static factory")) is IBuffer

    if sys.version_info >= (3, 12):
        assert isinstance(buffer, collections.abc.Buffer)
        assert isinstance(base, collections.abc.Buffer)
        assert isinstance(tagged, collections.abc.Buffer)
        assert isinstance(specialized, collections.abc.Buffer)
        assert not isinstance(buffer._obj, collections.abc.Buffer)

    with memoryview(buffer) as mv_buf, memoryview(base) as mv_base, memoryview(tagged) as mv_tag, memoryview(specialized) as mv_spec:
        assert bytes(mv_buf) == b"subclass factory"
        assert bytes(mv_base) == b"subclass factory"
        assert bytes(mv_tag) == b"subclass factory"
        assert bytes(mv_spec) == b"subclass factory"
        mv_buf[0] = ord("S")
        assert bytes(mv_base) == b"Subclass factory"
        assert specialized.to_bytes() == b"Subclass factory"
        assert hashlib.sha256(base).digest() == hashlib.sha256(b"Subclass factory").digest()
        assert io.BytesIO(b"SUB").readinto(tagged) == 3
        assert bytes(mv_spec[:3]) == b"SUB"
        try:
            release_projected(buffer)
        except BufferError:
            pass
        else:
            raise AssertionError("release_projected must fail while memoryview is active")

    # Verify Length < Capacity exposes only initialized Length bytes.
    partial = Buffer(64)
    partial.length = 5
    with memoryview(partial) as mv_partial:
        assert len(mv_partial) == 5
        mv_partial[:] = b"hello"
    assert bytes(partial) == b"hello"
    assert IBuffer.from_bytes(memoryview(partial)).to_bytes() == b"hello"
print("subclass-factory-native-ok", flush=True)
"#
            ),
        )
        .unwrap();
        let output = Command::new(python())
            .args(["-B", "factory_runtime.py"])
            .current_dir(&fixture.0)
            .env("PYTHONPATH", common::python_fixture_search_path(&fixture.0))
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", diagnostics(&output));
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("subclass-factory-native-ok"),
            "{}",
            diagnostics(&output)
        );
    }
}

#[test]
fn resource_dictionary_keys_are_scoped_and_typed_in_stubs_and_inline_sources() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        return;
    };
    if !has_mypy() {
        return;
    }
    let runtime = has_implementation_runtime();
    let fixture = Fixture::new();
    let metadata = fixture.0.join("ResourceKeys.winmd");
    let mut file = writer::File::new("ResourceKeys");
    let object = file.TypeRef("System", "Object");
    let default = file.TypeRef("Windows.Foundation.Metadata", "DefaultAttribute");
    let default_constructor = file.MemberRef(
        ".ctor",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::Void,
            types: vec![],
        },
        writer::MemberRefParent::TypeRef(default),
    );
    for namespace in ["Microsoft.UI.Xaml", "Contoso"] {
        let class = file.TypeDef(
            namespace,
            "ResourceDictionary",
            writer::TypeDefOrRef::TypeRef(object),
            TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
        );
        let implementation = file.InterfaceImpl(
            class,
            &Type::Name(TypeName {
                namespace: "Windows.Foundation.Collections".into(),
                name: "IMap`2".into(),
                generics: vec![Type::Object, Type::Object],
            }),
        );
        file.Attribute(
            writer::HasAttribute::InterfaceImpl(implementation),
            writer::AttributeType::MemberRef(default_constructor),
            &[],
        );
    }
    for (name, base_namespace, base_name) in [
        (
            "DerivedResources",
            "Microsoft.UI.Xaml",
            "ResourceDictionary",
        ),
        ("GrandchildResources", "Contoso", "DerivedResources"),
        ("UnrelatedResources", "Contoso", "ResourceDictionary"),
    ] {
        let base = file.TypeRef(base_namespace, base_name);
        let class = file.TypeDef(
            "Contoso",
            name,
            writer::TypeDefOrRef::TypeRef(base),
            TypeAttributes::Public | TypeAttributes::WindowsRuntime,
        );
        let implementation =
            file.InterfaceImpl(class, &Type::named("Windows.Foundation", "IStringable"));
        file.Attribute(
            writer::HasAttribute::InterfaceImpl(implementation),
            writer::AttributeType::MemberRef(default_constructor),
            &[],
        );
    }
    fs::write(&metadata, file.into_stream()).unwrap();

    let consumer = r#"from enum import Enum, StrEnum
from typing import assert_type
from dynwinrt import DynWinRTValue
from views.microsoft__ui__xaml__resource_dictionary import ResourceDictionary
from views.windows__ui__xaml__resource_dictionary import ResourceDictionary as UwpResourceDictionary
from views.windows__ui__xaml__color_palette_resources import ColorPaletteResources
from views.contoso__derived_resources import DerivedResources
from views.__TYPING_MODULE__ import _DynWinRTObjectReturn  # pyright: ignore[reportPrivateUsage]
from views.contoso__grandchild_resources import GrandchildResources

class ResourceKey(StrEnum):
    STYLE = "AccentButtonStyle"

class LegacyResourceKey(str, Enum):
    STYLE = "AccentButtonStyle"

class Carrier:
    def __init__(self, value: DynWinRTValue) -> None:
        self._obj = value

def keys(resources: ResourceDictionary, raw: DynWinRTValue, carrier: Carrier) -> None:
    assert_type(resources.lookup("AccentButtonStyle"), _DynWinRTObjectReturn)
    assert_type(resources["AccentButtonStyle"], _DynWinRTObjectReturn)
    assert_type(resources.get("AccentButtonStyle"), _DynWinRTObjectReturn)
    assert_type(resources.get("absent", 17), _DynWinRTObjectReturn | int)
    assert_type(resources.get(key="absent", default=17), _DynWinRTObjectReturn | int)
    assert_type(resources.has_key("AccentButtonStyle"), bool)
    assert_type(resources.insert("new", carrier), bool)
    resources["new"] = raw
    resources.update({"new": raw}, other=carrier)
    resources.update([("new", carrier)])
    assert_type(resources.setdefault("new", carrier), _DynWinRTObjectReturn)
    assert_type(resources.pop("new"), _DynWinRTObjectReturn)
    assert_type(resources.pop("absent", 17), _DynWinRTObjectReturn | int)
    resources.remove("new")
    del resources["new"]
    for key in (raw, carrier, None):
        assert_type(resources.lookup(key), _DynWinRTObjectReturn)
        assert_type(resources[key], _DynWinRTObjectReturn)

def stock_contract(resources: UwpResourceDictionary) -> None:
    assert_type(resources.lookup("style"), _DynWinRTObjectReturn)
    assert_type(resources["style"], _DynWinRTObjectReturn)
    assert_type(resources.get("style"), _DynWinRTObjectReturn)

def inherited_keys(
    resources: DerivedResources | GrandchildResources | ColorPaletteResources, raw: DynWinRTValue
) -> None:
    assert_type(resources.lookup("style"), _DynWinRTObjectReturn)
    assert_type(resources["style"], _DynWinRTObjectReturn)
    assert_type(resources.get("absent", 17), _DynWinRTObjectReturn | int)
    assert_type(resources.pop(raw, 17), _DynWinRTObjectReturn | int)
    assert_type(resources.has_key("style"), bool)
    assert_type(resources.insert("style", raw), bool)
    resources.update({"style": raw})
    resources["style"] = raw
    resources.remove("style")
    del resources["style"]

def raw_key_defaults(resources: ResourceDictionary, raw: DynWinRTValue) -> None:
    assert_type(resources.get(raw, 17), _DynWinRTObjectReturn | int)
    assert_type(resources.pop(raw, 17), _DynWinRTObjectReturn | int)

def string_enum_keys(resources: ResourceDictionary | UwpResourceDictionary, raw: DynWinRTValue) -> None:
    for key in (ResourceKey.STYLE, LegacyResourceKey.STYLE):
        assert_type(resources.lookup(key), _DynWinRTObjectReturn)
        assert_type(resources[key], _DynWinRTObjectReturn)
        assert_type(resources.get(key), _DynWinRTObjectReturn)
        assert_type(resources.get(key, 17), _DynWinRTObjectReturn | int)
        assert_type(resources.has_key(key), bool)
        assert_type(resources.insert(key, raw), bool)
        resources[key] = raw
        resources.update({key: raw})
        resources.update([(key, raw)])
        assert_type(resources.setdefault(key, raw), _DynWinRTObjectReturn)
        assert_type(resources.pop(key), _DynWinRTObjectReturn)
        resources.remove(key)
        del resources[key]
"#;
    let like_consumer = r#"
from collections.abc import Iterator
from views.microsoft__ui__xaml__resource_dictionary import ResourceDictionaryLike
from views.windows__ui__xaml__resource_dictionary import ResourceDictionaryLike as UwpResourceDictionaryLike

class PythonChild(ResourceDictionary):
    pass

def base_contracts(
    direct: DerivedResources, indirect: GrandchildResources,
    palette: ColorPaletteResources, python_child: PythonChild
) -> None:
    base: ResourceDictionaryLike = direct
    base = indirect
    base = python_child
    assert_type(base.lookup("style"), _DynWinRTObjectReturn)
    uwp_base: UwpResourceDictionaryLike = palette
    assert_type(uwp_base.lookup("style"), _DynWinRTObjectReturn)

def like_keys(resources: ResourceDictionaryLike, concrete: ResourceDictionary) -> None:
    resources = concrete
    assert_type(resources.lookup("style"), _DynWinRTObjectReturn)
    assert_type(resources["style"], _DynWinRTObjectReturn)
    assert_type(resources.get("style"), _DynWinRTObjectReturn)
    assert_type(resources.pop("absent", 17), _DynWinRTObjectReturn | int)
    assert_type(resources.__iter__(), Iterator[_DynWinRTObjectReturn])
    assert_type(iter(concrete), Iterator[_DynWinRTObjectReturn])
"#;
    let invalid = r#"from dynwinrt import DynWinRTValue
from views.microsoft__ui__xaml__resource_dictionary import ResourceDictionary
from views.contoso__resource_dictionary import ResourceDictionary as Unrelated
from views.contoso__unrelated_resources import UnrelatedResources
from views.windows__foundation__collections__i_map_object_object import IMap_Object_Object
from views.__MAP_VIEW_MODULE__ import IMapView_Object_Object

def invalid(resources: ResourceDictionary, other: Unrelated, mapping: IMap_Object_Object,
            view: IMapView_Object_Object, raw: DynWinRTValue, unrelated_child: UnrelatedResources) -> None:
    resources.lookup(17)
    resources[17]
    resources.insert("style", 42)
    resources.update(style=17)
    other.lookup(17)
    mapping.lookup(17)
    view.lookup(17)
    unrelated_child.lookup(17)
"#;
    let invalid = invalid.replace(
        "__MAP_VIEW_MODULE__",
        &common::python_module(TypeIdentity::closed_generic(
            TypeIdentityKind::Interface,
            "Windows.Foundation.Collections",
            "IMapView",
            [
                TypeMeta::Object.type_identity(),
                TypeMeta::Object.type_identity(),
            ],
        )),
    );
    let run_variant = |no_pyi: bool| {
        let variant_fixture = Fixture::new();
        let mut command = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"));
        command
            .args(["generate", "--winmd"])
            .arg(format!("{};{}", metadata.display(), winmd.display()))
            .args([
                "--class-name",
                "Microsoft.UI.Xaml.ResourceDictionary,Contoso.ResourceDictionary,Windows.UI.Xaml.ResourceDictionary,\
                 Contoso.DerivedResources,Contoso.GrandchildResources,Contoso.UnrelatedResources,Windows.UI.Xaml.ColorPaletteResources",
                "--lang",
                "py",
                "--output",
            ])
            .arg(variant_fixture.0.join("views"));
        if no_pyi {
            command.arg("--no-pyi");
        }
        let output = command.output().unwrap();
        assert!(output.status.success(), "{}", diagnostics(&output));
        let source = fs::read_to_string(
            common::python_fixture_package(&variant_fixture.0.join("views"))
                .join("microsoft__ui__xaml__resource_dictionary.py"),
        )
        .unwrap();
        assert_eq!(source.matches("def lookup(").count(), 1);
        assert!(source.contains(
            "_dynwinrt_to_winrt_object(str.__str__(key), _dynwinrt_property_type.String)"
        ));
        for module in [
            "contoso__derived_resources",
            "contoso__grandchild_resources",
            "windows__ui__xaml__color_palette_resources",
        ] {
            let derived = fs::read_to_string(
                common::python_fixture_package(&variant_fixture.0.join("views"))
                    .join(format!("{module}.py")),
            )
            .unwrap();
            assert!(derived.contains("def lookup(self, key: str |"));
            assert!(derived.contains(
                "_dynwinrt_to_winrt_object(str.__str__(key), _dynwinrt_property_type.String)"
            ));
            assert!(derived.contains(".invoke(self._collection_obj,"));
        }
        let other = fs::read_to_string(
            common::python_fixture_package(&variant_fixture.0.join("views"))
                .join("contoso__resource_dictionary.py"),
        )
        .unwrap();
        assert!(!other.contains("to_winrt_object"));
        let unrelated_child = fs::read_to_string(
            common::python_fixture_package(&variant_fixture.0.join("views"))
                .join("contoso__unrelated_resources.py"),
        )
        .unwrap();
        assert!(!unrelated_child.contains("to_winrt_object"));
        let typing_module = if no_pyi { "_runtime" } else { "_typing" };
        let consumer_src = consumer.replace("__TYPING_MODULE__", typing_module);
        let full_consumer = format!("{consumer_src}{}", if no_pyi { "" } else { like_consumer });
        typecheck_and_pyright_batch(
            &variant_fixture,
            if no_pyi { &[] } else { &["views"] },
            &[
                (&full_consumer, &[]),
                (
                    &invalid,
                    &[
                        "[arg-type]",
                        "[index]",
                        "[arg-type]",
                        "[call-overload]",
                        "[arg-type]",
                        "[arg-type]",
                        "[arg-type]",
                        "[arg-type]",
                    ],
                ),
            ],
            &[(&full_consumer, 0)],
            if no_pyi { "silent" } else { "normal" },
        );
        if runtime {
            let output = Command::new(python())
                .args(["-B", "-c", r#"
import ast
from enum import Enum, StrEnum
from pathlib import Path
from types import SimpleNamespace
from typing import get_overloads, get_type_hints, get_args
import threading
from dynwinrt import (
    DynWinRTArray, DynWinRTImplementation, DynWinRTImplementationMethod,
    DynWinRTInterfacePlan, DynWinRTMethodSig, DynWinRTType, DynWinRTValue, RoApartment, WinGUID,
    projected_lifetime_scope, to_winrt_object, unbox_object,
)
from dynwinrt.values import Char16
from views.microsoft__ui__xaml__resource_dictionary import ResourceDictionary
from views.contoso__resource_dictionary import ResourceDictionary as Unrelated
from views.windows.foundation.collections import IMap_Object_Object

class ResourceKey(StrEnum):
    STYLE = "enum resource"

class LegacyResourceKey(str, Enum):
    STYLE = "legacy enum resource"

class DisplayKey(str):
    def __str__(self):
        return "not the stored key"

source = ast.parse((Path("views") / "src" / "views" / "microsoft__ui__xaml__resource_dictionary.py").read_text(encoding="utf-8"))
owner = next(node for node in source.body if isinstance(node, ast.ClassDef) and node.name == "ResourceDictionary")
assert sum(isinstance(node, ast.FunctionDef) and node.name == "lookup" for node in owner.body) == 1
for method in (ResourceDictionary.get, ResourceDictionary.pop):
    overloads = get_overloads(method)
    assert len(overloads) == 2
    hints = get_type_hints(overloads[1])
    assert hints["default"].__name__.startswith("_MapDefaultT")
    assert hints["default"] in get_args(hints["return"])
with RoApartment(1), projected_lifetime_scope():
    key = to_winrt_object("raw key")
    value = to_winrt_object("raw value")
    identities = key.identity_raw(), value.identity_raw()
    native = DynWinRTValue.create_map([key], [value], DynWinRTType.object(), DynWinRTType.object())
    assert not native._try_query_interface(WinGUID.parse("94ea2b94-e9cc-49e0-c0ff-ee64ca8f5b90"))
    resources = ResourceDictionary._from_native(native.cast(WinGUID.parse("00000000-0000-0000-c000-000000000046")))
    carrier = SimpleNamespace(_obj=key)
    for source_key in (key, carrier):
        assert resources.lookup(source_key).identity_raw() == identities[1]
        assert resources[source_key].identity_raw() == identities[1]
        assert resources.get(source_key).identity_raw() == identities[1]
        assert resources.has_key(source_key)
    assert resources.insert("boxed by projection", value) is False
    assert {unbox_object(item) for item in resources} == {"raw key", "boxed by projection"}
    assert resources.has_key("raw key")
    assert resources.lookup("raw key").identity_raw() == identities[1]
    fallback = object()
    assert resources.get("absent", fallback) is fallback
    assert resources.pop("absent", default=fallback) is fallback
    for string_key in (ResourceKey.STYLE, LegacyResourceKey.STYLE, DisplayKey("stored key"), Char16("x")):
        assert resources.insert(string_key, value) is False
        assert resources.insert(string_key, value) is True
        assert resources.has_key(string_key) and string_key in resources
        assert resources.lookup(string_key).identity_raw() == identities[1]
        assert resources.lookup(str.__str__(string_key)).identity_raw() == identities[1]
        assert resources[string_key].identity_raw() == identities[1]
        assert resources.get(string_key).identity_raw() == identities[1]
        assert str.__str__(string_key) in {unbox_object(item) for item in resources}
        resources.remove(string_key)
        assert not resources.has_key(string_key)
        resources[string_key] = value
        assert resources.setdefault(string_key, None).identity_raw() == identities[1]
        del resources[string_key]
        resources.update({string_key: value})
        assert resources.pop(string_key).identity_raw() == identities[1]
        resources.update([(string_key, value)])
        del resources[string_key]
        assert resources.setdefault(string_key, value).identity_raw() == identities[1]
        assert resources.pop(string_key).identity_raw() == identities[1]
        assert resources.get(string_key, fallback) is fallback
        assert resources.pop(string_key, default=fallback) is fallback
        try:
            resources[string_key]
        except KeyError as error:
            assert error.args == (string_key,)
        else:
            raise AssertionError("missing string subclass key was accepted")
    for mapping in (IMap_Object_Object.from_value(native), Unrelated._from_native(native.cast(WinGUID.parse("00000000-0000-0000-c000-000000000046")))):
        for enum_key in (ResourceKey.STYLE, LegacyResourceKey.STYLE):
            try:
                mapping.lookup(enum_key)
            except TypeError as error:
                assert "enum" in str(error), error
            else:
                raise AssertionError("unrelated Object-key map auto-boxed a StrEnum key")
    generic = IMap_Object_Object.from_value(native)
    for invalid in (17, DynWinRTValue.from_i32(17), SimpleNamespace(_obj="not native")):
        errors = []
        for projection in (generic, resources):
            try:
                projection.lookup(invalid)
            except (TypeError, OSError) as error:
                if isinstance(error, OSError):
                    assert error.winerror == -2147024809, error
                errors.append((type(error), str(error)))
            else:
                raise AssertionError("invalid Object input reached native dispatch")
        assert errors[0] == errors[1], errors
    assert (key.identity_raw(), value.identity_raw()) == identities
    assert not native.is_released()
    released = to_winrt_object("released")
    released.release()
    for source_key in (released, SimpleNamespace(_obj=released)):
        try:
            resources.lookup(source_key)
        except RuntimeError as error:
            assert "released" in str(error), error
        else:
            raise AssertionError("released key reached native dispatch")
    iid = WinGUID.parse("96369f54-8eb6-48f0-abce-c1b211e627c3")
    signature = DynWinRTMethodSig().add_out(DynWinRTType.hstring())
    interface = DynWinRTType.register_interface("Windows.Foundation.IStringable", iid).add_method("ToString", signature)
    plan = DynWinRTInterfacePlan.create("Windows.Foundation.IStringable", interface, [
        DynWinRTImplementationMethod("ToString", 6, signature)
    ])
    calls = []
    def callback(*args):
        calls.append(args)
        return [DynWinRTValue.from_hstring("live")]
    owner = DynWinRTImplementation.create([plan], callback)
    source = owner.to_value()
    array = DynWinRTArray.from_object_values([source], DynWinRTType.object())
    guarded = array.get(0)
    assert not guarded._try_query_interface(WinGUID.parse("94ea2b94-e9cc-49e0-c0ff-ee64ca8f5b90"))
    failures = []
    def foreign():
        try:
            with RoApartment(1), projected_lifetime_scope():
                foreign_native = DynWinRTValue.create_map([], [], DynWinRTType.object(), DynWinRTType.object())
                foreign_resources = ResourceDictionary._from_native(
                    foreign_native.cast(WinGUID.parse("00000000-0000-0000-c000-000000000046"))
                )
                assert not foreign_resources.has_key("ok")
                for source_key in (guarded, SimpleNamespace(_obj=guarded)):
                    try:
                        foreign_resources.lookup(source_key)
                    except RuntimeError as error:
                        assert "owning COM apartment thread" in str(error), error
                    else:
                        raise AssertionError("non-agile key reached native dispatch")
        except BaseException as error:
            failures.append(error)
    thread = threading.Thread(target=foreign)
    thread.start()
    thread.join(10)
    assert not thread.is_alive() and not failures, failures
    assert not calls and not guarded.is_released() and not source.is_released()
    owner.release()
print("resource-key-fixture-ok")
"#])
                .current_dir(&variant_fixture.0)
                .env("PYTHONPATH", common::python_fixture_search_path(&variant_fixture.0))
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", diagnostics(&output));
            assert!(String::from_utf8_lossy(&output.stdout).contains("resource-key-fixture-ok"));
        }
    };
    for no_pyi in [false, true] {
        run_variant(no_pyi);
    }
}

#[test]
fn collection_subscripts_accept_projected_inputs_and_keep_raw_outputs() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        return;
    };
    if !has_mypy() {
        return;
    }
    let fixture = Fixture::new();
    let output = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--class-name",
            "Windows.Foundation.Collections.PropertySet,Windows.Foundation.Uri",
            "--lang",
            "py",
            "--output",
        ])
        .arg(fixture.0.join("sdk"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", diagnostics(&output));
    let imports = r#"from typing import assert_type
from dynwinrt import DynWinRTValue
from sdk._typing import _DynWinRTObjectReturn
from sdk.windows.foundation import Uri
from sdk.windows.foundation.collections import IMap_String_Object, PropertySet
from sdk.windows__foundation__collections__property_set import (
    IMap_String_Object as EmbeddedMap, PropertySetLike,
)

class NativeCarrier:
    def __init__(self, raw: DynWinRTValue) -> None:
        self._obj = raw

class KeyedValues:
    def __init__(self, uri: Uri) -> None:
        self.uri = uri
    def keys(self) -> list[str]:
        return ["uri"]
    def __getitem__(self, key: str) -> Uri:
        return self.uri
"#;
    let valid = format!(
        r#"{imports}
def valid(uri: Uri, raw: DynWinRTValue, properties: PropertySet,
          like: PropertySetLike, mapping: IMap_String_Object,
          embedded: EmbeddedMap) -> None:
    like = properties
    properties["uri"] = uri
    properties["raw"] = raw
    like["uri"] = uri
    mapping["uri"] = uri
    embedded["uri"] = uri
    properties.update({{"uri": uri, "raw": raw, "null": None}})
    properties.update([("uri", uri), ("raw", raw), ("null", None)])
    properties.update(uri=uri, raw=raw, null=None)
    properties.update({{"uri": uri}}, keyword=raw)
    properties.update(KeyedValues(uri))
    properties.update({{"carrier": NativeCarrier(raw)}})
    like.update({{"uri": uri}})
    like.update([("uri", uri)], keyword=uri)
    like.update(keyword=uri)
    mapping.update({{"uri": uri}})
    mapping.update([("uri", uri)], keyword=uri)
    mapping.update(keyword=uri)
    embedded.update({{"uri": uri}})
    embedded.update([("uri", uri)], keyword=uri)
    embedded.update(keyword=uri)
    assert_type(properties.setdefault("uri", uri), _DynWinRTObjectReturn)
    assert_type(properties.setdefault("raw", raw), _DynWinRTObjectReturn)
    assert_type(properties.setdefault("null"), _DynWinRTObjectReturn)
    assert_type(properties.setdefault(key="uri", default=uri), _DynWinRTObjectReturn)
    assert_type(like.setdefault("uri", uri), _DynWinRTObjectReturn)
    assert_type(mapping.setdefault("uri", uri), _DynWinRTObjectReturn)
    assert_type(embedded.setdefault("uri", uri), _DynWinRTObjectReturn)
    assert_type(properties.get("missing", uri), _DynWinRTObjectReturn)
    assert_type(properties.pop("missing", uri), _DynWinRTObjectReturn)
    assert_type(properties["uri"], _DynWinRTObjectReturn)
    assert_type(like["uri"], _DynWinRTObjectReturn)
    assert_type(mapping["uri"], _DynWinRTObjectReturn)
    assert_type(embedded["uri"], _DynWinRTObjectReturn)
    del properties["uri"]
    del mapping["uri"]
"#
    );
    let invalid = format!(
        r#"{imports}
class WrongObject:
    _obj: int = 42

def invalid(uri: Uri, properties: PropertySet, mapping: IMap_String_Object) -> None:
    properties["plain"] = object()
    properties["float"] = 3.14
    properties["wrong"] = WrongObject()
    mapping["number"] = 42
    mapping["class"] = Uri
    mapping[42] = uri
    result: Uri = properties["uri"]
    properties.update({{"wrong": WrongObject()}})
    properties.update([("unboxed", object())])
    properties.update(unboxed=3.14)
    properties.update({{42: uri}})
    mapping.update({{"class": Uri}})
    properties.setdefault("unboxed", 42)
    properties.setdefault("wrong", WrongObject())
    properties.setdefault(42, uri)
"#
    );
    typecheck_batch(
        &fixture,
        &["sdk"],
        &[
            (&valid, &[]),
            (
                &invalid,
                &[
                    "[assignment]",
                    "[assignment]",
                    "[assignment]",
                    "[assignment]",
                    "[assignment]",
                    "[index]",
                    "[assignment]",
                    "[dict-item]",
                    "[list-item]",
                    "[call-overload]",
                    "[type-var]",
                    "[dict-item]",
                    "[arg-type]",
                    "[arg-type]",
                    "[arg-type]",
                ],
            ),
        ],
    );
    if has_implementation_runtime() {
        fs::write(
            fixture.0.join("collections_runtime.py"),
            r#"from dynwinrt import (
    DynWinRTImplementation, DynWinRTImplementationMethod, DynWinRTInterfacePlan,
    DynWinRTMethodSig, DynWinRTType, DynWinRTValue, RoApartment, WinGUID,
    projected_lifetime_scope, release_projected,
)
import threading
from sdk.windows.foundation import Uri
from sdk.windows.foundation.collections import IMap_String_Object, PropertySet
from sdk.windows__foundation__collections__property_set import IMap_String_Object as EmbeddedMap

class NativeCarrier:
    def __init__(self, obj):
        self._obj = obj

class IgnoredDefault:
    @property
    def _obj(self):
        raise AssertionError("an existing key evaluated its unused default")

with RoApartment(1), projected_lifetime_scope():
    uri = Uri("https://example.com/collection-input")
    properties = PropertySet()
    mapping = IMap_String_Object.create({"uri": uri})
    for index, collection in enumerate((properties, mapping, EmbeddedMap.from_value(properties._obj))):
        collection["uri"] = uri
        value = collection["uri"]
        assert value is uri
        assert value._obj.identity_raw() == uri._obj.identity_raw()
        collection["null"] = DynWinRTValue.null_value()
        assert collection["null"] is None
        collection.insert("raw", uri._obj)
        value = collection["raw"]
        assert value is uri
        assert value._obj.identity_raw() == uri._obj.identity_raw()
        carrier = NativeCarrier(uri._obj)
        collection.update({"bulk": uri, "carrier": carrier}, keyword=uri)
        collection.update((entry for entry in [("pair", uri), ("raw", uri._obj)]))
        key = f"default_{index}"
        missing = collection.setdefault(key, carrier)
        existing = collection.setdefault(key, IgnoredDefault())
        for result in (missing, existing, collection[key]):
            assert result is uri
            assert result._obj.identity_raw() == uri._obj.identity_raw()
        assert not uri._obj.is_released()
        assert uri.absolute_uri == "https://example.com/collection-input"
        assert collection.get("absent", uri) is uri
        assert collection.pop("absent", uri) is uri
        assert not collection.has_key("absent")
        assert collection.setdefault("null-default") is None
        assert collection.setdefault("null-default", IgnoredDefault()) is None
        del collection["uri"]
        assert not collection.has_key("uri")

    class WrongObject:
        _obj = 42

    for invalid in (object(), 42, 3.14, WrongObject(), Uri):
        for operation in (
            lambda: properties.update({"invalid": invalid}),
            lambda: properties.update([("invalid", invalid)]),
            lambda: properties.update(invalid=invalid),
            lambda: properties.setdefault("invalid", invalid),
        ):
            try:
                operation()
            except TypeError:
                pass
            else:
                raise AssertionError(f"accepted invalid input {type(invalid).__name__}")
            assert not properties.has_key("invalid")
        assert properties.setdefault("null-default", invalid) is None
    for operation in (
        lambda: properties.update({42: uri}),
        lambda: properties.setdefault(42, uri),
    ):
        try:
            operation()
        except TypeError:
            pass
        else:
            raise AssertionError("accepted a non-string key")
    try:
        properties.update((entry for entry in [("early", uri), ("late", 42)]))
    except TypeError:
        pass
    else:
        raise AssertionError("accepted an invalid later entry")
    assert properties["early"]._obj.identity_raw() == uri._obj.identity_raw()
    assert not properties.has_key("late")

    released = Uri("https://example.com/released")
    release_projected(released)
    for operation in (
        lambda: properties.update(released=released),
        lambda: properties.setdefault("released", released),
    ):
        try:
            operation()
        except RuntimeError as error:
            assert "released" in str(error)
        else:
            raise AssertionError("accepted a released input")
    assert properties.setdefault("null-default", released) is None
    assert not properties.has_key("released")

    iid = WinGUID.parse("96369f54-8eb6-48f0-abce-c1b211e627c3")
    signature = DynWinRTMethodSig().add_out(DynWinRTType.hstring())
    stringable = DynWinRTType.register_interface("Tests.IMapDefaultOwner", iid)
    stringable = stringable.add_method("ToString", signature)
    plan = DynWinRTInterfacePlan.create(
        "Tests.IMapDefaultOwner", stringable,
        [DynWinRTImplementationMethod("ToString", 6, signature)],
    )
    owner = DynWinRTImplementation.create(
        [plan], lambda *_: [DynWinRTValue.from_hstring("owner alive")],
    )
    source = owner.to_value()
    retained = properties.setdefault("owned", NativeCarrier(source))
    assert isinstance(retained, DynWinRTValue)
    assert retained.identity_raw() == source.identity_raw()
    errors = []

    def worker():
        with RoApartment(1):
            foreign = PropertySet()
            foreign["existing"] = None
            assert foreign.setdefault("existing", NativeCarrier(retained)) is None
            for operation in (
                lambda: foreign.update({"foreign": NativeCarrier(retained)}),
                lambda: foreign.setdefault("foreign", NativeCarrier(retained)),
            ):
                try:
                    operation()
                except RuntimeError as error:
                    assert "non-agile" in str(error) or "thread" in str(error)
                    errors.append(error)
                else:
                    raise AssertionError("accepted a foreign-thread non-agile input")
            assert not foreign.has_key("foreign")

    thread = threading.Thread(target=worker)
    thread.start()
    thread.join()
    assert len(errors) == 2
    source_view = source.cast(iid)
    assert stringable.method(6).invoke(source_view, []).to_string() == "owner alive"
    source_view.release()
    owner.release()
    source.release()
    retained.release()
    assert not owner.is_closed
    del properties["owned"]
    assert owner.is_closed
assert uri._obj.is_released() and missing._obj.is_released()
print("collection-subscript-native-ok", flush=True)
"#,
        )
        .unwrap();
        let output = Command::new(python())
            .args(["-B", "collections_runtime.py"])
            .current_dir(&fixture.0)
            .env("PYTHONPATH", common::python_fixture_search_path(&fixture.0))
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", diagnostics(&output));
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("collection-subscript-native-ok"),
            "{}",
            diagnostics(&output)
        );
    }
}

#[test]
fn collection_comparisons_preserve_native_identity_and_python_value_semantics() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        return;
    };
    if !has_mypy() || !has_implementation_runtime() {
        eprintln!("Skipping SDK collection comparisons: mypy or runtime unavailable.");
        return;
    }
    let fixture = Fixture::new();
    let output = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--class-name",
            "Windows.Data.Json.JsonArray,Windows.Data.Json.JsonObject,Windows.Data.Json.JsonValue,\
             Windows.Foundation.Collections.PropertySet,Windows.Foundation.Collections.StringMap,\
             Windows.Foundation.Uri,Windows.Devices.Geolocation.Geopoint,\
             Windows.UI.Xaml.ResourceDictionary",
            "--lang",
            "py",
            "--output",
        ])
        .arg(fixture.0.join("sdk"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", diagnostics(&output));
    let imports = r#"from typing import assert_type
from dynwinrt import DynWinRTValue
from dynwinrt.values import object_value_view
from sdk._typing import _DynWinRTObjectReturn
from sdk.windows.data.json import IJsonValue, JsonArray, JsonObject, JsonValue
from sdk.windows.foundation import Uri
from sdk.windows.foundation.collections import IMap_String_Object, PropertySet
"#;
    let valid = format!(
        r#"{imports}
def valid(value: JsonValue, interface: IJsonValue, array: JsonArray,
          mapping: JsonObject, properties: PropertySet, uri: Uri) -> None:
    array.append(value)
    assert_type(value in array, bool)
    assert_type(array.index(value, -3, 3), int)
    assert_type(array.count(interface), int)
    array.remove(value)
    view = array.get_view()
    if view is not None:
        assert_type(view.index(value), int)
        assert_type(view.count(value), int)
    assert_type(mapping == {{"value": value}}, bool)
    assert_type(value in mapping.values(), bool)
    assert_type(("value", value) in mapping.items(), bool)
    assert_type(properties == {{"uri": uri}}, bool)
    assert_type(properties == properties, bool)
    assert_type(properties == properties.as_interface(IMap_String_Object), bool)
    assert_type(properties.get_view() == properties.get_view(), bool)
    assert_type(object_value_view(properties) == {{"uri": uri}}, bool)
    properties.update({{"uri": uri}})
    stored = properties.setdefault("default", uri)
    assert_type(stored, _DynWinRTObjectReturn)
    assert_type(stored in properties.values(), bool)
    assert_type(("default", stored) in properties.items(), bool)
    assert_type(properties["uri"], _DynWinRTObjectReturn)
"#
    );
    let invalid = format!(
        r#"{imports}
def invalid(array: JsonArray, properties: PropertySet, uri: Uri) -> None:
    array.append(None)
    array.append(uri)
    properties["implicit"] = 1
    raw: DynWinRTValue = properties["nullable"]
"#
    );
    typecheck_batch(
        &fixture,
        &["sdk"],
        &[
            (&valid, &[]),
            (
                &invalid,
                &["[arg-type]", "[arg-type]", "[assignment]", "[assignment]"],
            ),
        ],
    );
    fs::write(
        fixture.0.join("comparison_runtime.py"),
        r#"from collections.abc import Mapping, MutableMapping, MutableSequence, Sequence
import math
from dynwinrt import DynWinRTType, DynWinRTValue, RoApartment, release_projected, to_winrt_object
from dynwinrt.values import object_value_view
from sdk.windows.data.json import IJsonValue, JsonArray, JsonObject, JsonValue
from sdk.windows.devices.geolocation import BasicGeoposition, Geopoint
from sdk.windows.foundation import IStringable, Uri
from sdk.windows.foundation.collections import (
    IMap_Object_Object, IMap_String_Object, IMapView_String_Object, PropertySet, StringMap,
)
from sdk.windows__data__json__json_array import IID_IJsonValue, IVector_IJsonValue

class Index:
    def __init__(self, value):
        self.value = value
    def __index__(self):
        return self.value

def raises(error_type, operation):
    try:
        operation()
    except error_type:
        return
    raise AssertionError(f"{error_type.__name__} was not raised")

with RoApartment():
    value = JsonValue.create_string_value("same")
    different = JsonValue.create_string_value("same")
    other = JsonValue.create_string_value("other")
    array = JsonArray()
    array.extend([other, value, value, other])
    mutable = IVector_IJsonValue.from_value(array._obj)
    readonly = array.get_view()
    assert isinstance(array, MutableSequence) and isinstance(readonly, Sequence)
    interface = value.as_interface(IJsonValue)
    assert interface._obj.identity_raw() == value._obj.identity_raw()
    assert value._obj.identity_raw() != different._obj.identity_raw()
    assert value._obj != interface._obj and value != interface
    for sequence in (array, mutable, readonly):
        assert sequence.index_of(value) == (1, True)
        for candidate in (value, interface, value._obj):
            assert candidate in sequence and sequence.count(candidate) == 2
            assert sequence.index(candidate) == 1
            assert sequence.index(candidate, 2) == 2
            assert sequence.index(candidate, Index(-3), Index(-1)) == 1
            raises(ValueError, lambda: sequence.index(candidate, 2, 2))
            raises(ValueError, lambda: sequence.index(candidate, 3, 20))
        assert different not in sequence and sequence.count(different) == 0
        raises(ValueError, lambda: sequence.index(different))
        assert None not in sequence
    array.remove(value)
    assert array.index(value) == 1 and len(array) == 3
    mutable.remove(value._obj)
    assert value not in array and len(array) == 2
    raises(ValueError, lambda: array.remove(different))
    assert not value._obj.is_released() and value.get_string() == "same"
    try:
        value in readonly
    except OSError as error:
        assert error.winerror == -2147483636  # RO_E_CHANGED_STATE
    else:
        raise AssertionError("mutating JsonArray did not invalidate its native view")
    readonly = array.get_view()
    released_json = value.as_interface(IJsonValue)
    release_projected(released_json)
    for sequence in (array, mutable, readonly):
        raises(RuntimeError, lambda: released_json in sequence)
        raises(RuntimeError, lambda: sequence.index(released_json))
        raises(RuntimeError, lambda: sequence.count(released_json))
    raises(RuntimeError, lambda: array.remove(released_json))
    assert value.get_string() == "same"
    interface = value.as_interface(IJsonValue)

    nullable = IVector_IJsonValue.from_value(DynWinRTValue.create_vector(
        [DynWinRTValue.null_value(), value._obj, DynWinRTValue.null_value()],
        DynWinRTType.interface(IID_IJsonValue),
    ))
    assert None in nullable and DynWinRTValue.null_value() in nullable
    assert nullable.index(DynWinRTValue.null_value(), 1) == 2
    assert nullable.count(None) == 2
    nullable.remove(DynWinRTValue.null_value())
    assert nullable[0].get_string() == "same" and nullable[1] is None
    json_null = JsonValue.create_null_value()
    array.append(json_null)
    assert json_null in array and None not in array
    before = array.stringify()
    raises(TypeError, lambda: array.extend([value, None]))
    raises(TypeError, lambda: mutable.append(DynWinRTValue.null_value()))
    assert array.stringify() == before

    json_map = JsonObject()
    json_map["value"] = value
    for mapping in (json_map, json_map.get_view()):
        assert mapping == mapping and mapping == {"value": value}
        assert mapping == {"value": interface} and mapping == {"value": value._obj}
        assert mapping != {"value": different}
        assert value in mapping.values() and ("value", value) in mapping.items()
    before = json_map.stringify()
    raises(TypeError, lambda: json_map.__setitem__("bad", None))
    assert json_map.stringify() == before

    uri = Uri("https://example.com/same")
    other_uri = Uri("https://example.com/same")
    stringable = uri.as_interface(IStringable)
    assert uri.equals(other_uri)
    assert uri._obj.identity_raw() != other_uri._obj.identity_raw()
    single_key = IMap_Object_Object.create({})
    stored_key_value = single_key.setdefault(uri, stringable)
    assert stored_key_value is uri
    assert stored_key_value._obj.identity_raw() == uri._obj.identity_raw()
    single_key.update([(stringable, uri)])
    for mapping in (single_key, single_key.get_view()):
        single_alias = {stringable: uri}
        assert len(mapping) == 1
        assert mapping == single_alias and single_alias == mapping
        for aliased_keys in (
            {uri: uri, stringable: uri},
            {uri: other_uri, stringable: uri},
            {uri: uri, stringable: other_uri},
            {uri._obj: uri, stringable._obj: uri},
        ):
            assert len(aliased_keys) == 2
            assert mapping != aliased_keys and aliased_keys != mapping
        assert mapping[uri] is uri
    object_keys = IMap_Object_Object.create({uri: uri, None: None})
    for mapping in (object_keys, object_keys.get_view()):
        assert mapping == {stringable: uri._obj, None: None}
        assert mapping == mapping and mapping != {other_uri: uri, None: None}
        assert uri in mapping and stringable in mapping
        assert (stringable, uri) in mapping.items()
        assert mapping != {uri: uri, stringable: None}
        assert {uri: uri, stringable: None} != mapping
    box = to_winrt_object(1)
    bulk_properties = PropertySet()
    bulk_properties.update({"uri": uri}, null=None)
    first_default = bulk_properties.setdefault("default", stringable)
    existing_default = bulk_properties.setdefault("default", other_uri)
    assert first_default is uri and existing_default is uri
    assert first_default._obj.identity_raw() == existing_default._obj.identity_raw() == uri._obj.identity_raw()
    assert bulk_properties == {"uri": stringable, "null": None, "default": uri}
    assert first_default in bulk_properties.values() and ("default", stringable) in bulk_properties.items()
    assert not uri._obj.is_released() and uri.absolute_uri == "https://example.com/same"
    properties = PropertySet()
    properties["uri"] = uri
    properties["box"] = box
    properties["null"] = None
    mutable_map = properties.as_interface(IMap_String_Object)
    readonly_map = properties.get_view()
    typed_readonly = IMapView_String_Object.from_value(readonly_map._obj)
    expected = {"uri": stringable, "box": box, "null": DynWinRTValue.null_value()}
    for mapping in (properties, mutable_map, readonly_map, typed_readonly):
        assert isinstance(mapping, Mapping)
        assert mapping == mapping and mapping == expected and expected == mapping
        assert mapping == properties and properties == mapping
        assert uri in mapping.values() and ("uri", stringable) in mapping.items()
        assert other_uri not in mapping.values() and ("uri", other_uri) not in mapping.items()
        assert ("missing", uri) not in mapping.items()
        assert mapping != {"uri": other_uri, "box": box, "null": None}
        assert mapping != {"uri": uri, "box": to_winrt_object(1), "null": None}
        assert mapping != {"uri": uri, "box": 1, "null": None}
        assert mapping != {"uri": uri} and mapping != list(expected.items())
        raises(TypeError, lambda: hash(mapping))
    assert isinstance(mutable_map, MutableMapping)
    assert not isinstance(readonly_map, MutableMapping)
    assert properties["box"] != properties["box"]

    converted = object_value_view(properties)
    converted_readonly = object_value_view(readonly_map)
    for view in (converted, converted_readonly):
        assert view == view and view == converted
        assert view == {"uri": uri, "box": 1, "null": None}
        assert view != {"uri": other_uri, "box": 1, "null": None}
        assert uri in view.values() and ("uri", stringable) in view.items()
        assert 1 in view.values() and ("box", 1) in view.items()
    converted["nan"] = float("nan")
    assert math.isnan(converted["nan"]) and converted != converted
    del converted["nan"]
    readonly_map = properties.get_view()
    converted_readonly = object_value_view(readonly_map)
    assert converted == converted_readonly
    assert uri.absolute_uri == other_uri.absolute_uri
    assert not uri._obj.is_released() and not box.is_released()

    strings = StringMap()
    strings["key"] = "text"
    assert strings == {"key": "text"} and {"key": "text"} == strings
    assert strings.get_view() == strings
    assert "text" in strings.values() and ("key", "text") in strings.items()
    position = BasicGeoposition(latitude=1, longitude=2, altitude=3)
    point = Geopoint(position)
    assert point.position == position and position != BasicGeoposition()

    expected["uri"] = uri._obj
    released = uri.as_interface(IStringable)
    release_projected(released)
    for operation in (
        lambda: properties == {"uri": released, "box": box, "null": None},
        lambda: released in properties.values(),
        lambda: ("uri", released) in properties.items(),
        lambda: converted == {"uri": released, "box": 1, "null": None},
    ):
        raises(RuntimeError, operation)
    assert uri.absolute_uri == "https://example.com/same"
    release_projected(properties)
    raises(RuntimeError, lambda: properties == properties)
    raises(RuntimeError, lambda: converted == converted)
    assert readonly_map == expected and uri.absolute_uri == "https://example.com/same"
print("collection-comparison-native-ok", flush=True)
"#,
    )
    .unwrap();
    let output = Command::new(python())
        .args(["-B", "comparison_runtime.py"])
        .current_dir(&fixture.0)
        .env("PYTHONPATH", common::python_fixture_search_path(&fixture.0))
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", diagnostics(&output));
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("collection-comparison-native-ok"),
        "{}",
        diagnostics(&output)
    );
}

#[test]
fn thread_pool_abi_names_keep_precise_callable_and_native_inputs() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        return;
    };
    if !has_mypy() {
        return;
    }
    let fixture = Fixture::new();
    let output = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--class-name",
            "Windows.System.Threading.ThreadPool",
            "--lang",
            "py",
            "--output",
        ])
        .arg(fixture.0.join("sdk"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", diagnostics(&output));
    typecheck_batch(
        &fixture,
        &["sdk"],
        &[
            (
                r#"from typing import assert_type
from dynwinrt import DynWinRTValue, DynWinRtDelegate, WinRTCoroutine
from sdk.windows.system.threading import ThreadPool, WorkItemOptions, WorkItemPriority

def supported(native: DynWinRtDelegate, raw: DynWinRTValue) -> None:
    first: WinRTCoroutine[None] = ThreadPool.run_async(
        lambda action: assert_type(action, DynWinRTValue)
    )
    second: WinRTCoroutine[None] = ThreadPool.run_with_priority_async(
        lambda action: assert_type(action, DynWinRTValue), WorkItemPriority.Normal
    )
    third: WinRTCoroutine[None] = ThreadPool.run_with_priority_and_options_async(
        lambda action: assert_type(action, DynWinRTValue),
        WorkItemPriority.Normal, WorkItemOptions.TimeSliced,
    )
    ThreadPool.run_async(native)
    ThreadPool.run_with_priority_async(raw, WorkItemPriority.Normal)
    ThreadPool.run_with_priority_and_options_async(
        native, WorkItemPriority.Normal, WorkItemOptions.TimeSliced
    )
    _ = first, second, third
"#,
                &[],
            ),
            (
                r#"from dynwinrt import DynWinRtDelegate
from sdk.windows.system.threading import ThreadPool, WorkItemOptions, WorkItemPriority

def invalid(native: DynWinRtDelegate) -> None:
    ThreadPool.run_async(native, WorkItemPriority.Normal)
    ThreadPool.run_async(native, WorkItemPriority.Normal, WorkItemOptions.TimeSliced)
    ThreadPool.run_async(handler=native, priority=WorkItemPriority.Normal)
    ThreadPool.run_async(
        handler=native, priority=WorkItemPriority.Normal, options=WorkItemOptions.TimeSliced
    )
"#,
                &[
                    "[call-arg]",
                    "[call-arg]",
                    "[call-arg]",
                    "[call-arg]",
                    "[call-arg]",
                ],
            ),
        ],
    );
}

#[test]
fn map_changed_handlers_receive_typed_observable_maps_and_arguments() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        return;
    };
    if !has_mypy() {
        return;
    }
    let fixture = Fixture::new();
    let output = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--class-name",
            "Windows.Foundation.Collections.PropertySet,Windows.Foundation.Collections.StringMap,\
             Windows.Foundation.PropertyValue",
            "--lang",
            "py",
            "--output",
        ])
        .arg(fixture.0.join("sdk"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", diagnostics(&output));
    let valid = r#"from typing import assert_type
from dynwinrt import DynWinRTValue, DynWinRtDelegate
from sdk._typing import _DynWinRTObjectReturn  # pyright: ignore[reportPrivateUsage]
from sdk.windows.foundation.collections import (
    CollectionChange, IMapChangedEventArgs_String, IObservableMap_String_Object,
    IObservableMap_String_String, PropertySet, StringMap,
)

def typed(
    properties: PropertySet,
    strings: StringMap,
    native: DynWinRtDelegate,
    raw: DynWinRTValue,
) -> None:
    def on_properties(
        sender: IObservableMap_String_Object, args: IMapChangedEventArgs_String
    ) -> None:
        assert_type(sender, IObservableMap_String_Object)
        assert_type(args, IMapChangedEventArgs_String)
        assert_type(len(sender), int)
        assert_type(sender[args.key], _DynWinRTObjectReturn)
        assert_type(next(iter(sender.values())), _DynWinRTObjectReturn)
        assert_type(args.collection_change, CollectionChange)

    assert_type(properties.lookup("key"), _DynWinRTObjectReturn)
    properties.subscribe_map_changed(on_properties)
    properties.once_map_changed(
        lambda sender, args: assert_type(sender, IObservableMap_String_Object)
    )
    token = properties.on_map_changed(
        lambda sender, args: assert_type(args, IMapChangedEventArgs_String)
    )
    properties.off_map_changed(token)
    properties.off_map_changed(properties.on_map_changed(native))
    properties.subscribe_map_changed(raw)()
    strings.subscribe_map_changed(
        lambda sender, args: assert_type(sender, IObservableMap_String_String)
    )
    strings.subscribe_map_changed(lambda sender, args: assert_type(sender[args.key], str))
    strings.update()
    strings.update({"a": "b"})
    strings.update([("a", "b")])
    strings.update(a="b")
    strings.update({"a": "b"}, c="d")
"#;
    let invalid = r#"from dynwinrt import DynWinRtDelegate
from sdk.windows.foundation.collections import PropertySet, StringMap

def wrong_sender(sender: int, args: object) -> None: ...
def wrong_args(sender: object, args: str) -> None: ...

def untyped(
    properties: PropertySet,
    strings: StringMap,
    native: DynWinRtDelegate,
) -> None:
    properties.subscribe_map_changed(wrong_sender)
    strings.once_map_changed(wrong_args)
    properties.on_map_changed(lambda sender, args: args.index)
    strings.subscribe_map_changed(lambda sender, args: sender[0])
    strings.once_map_changed(native)
"#;
    // The 5 invalid calls produce 9 pyright strict diagnostics because
    // `on_map_changed` accepts both a plain callback and the branded
    // `MapChangedEventHandler_String_ObjectCallable` protocol, so the
    // missing `.index` attribute on line 15 is reported across all members
    // of the callable union.
    typecheck_batch(
        &fixture,
        &["sdk"],
        &[
            (valid, &[]),
            (
                invalid,
                &[
                    "[arg-type]",
                    "[arg-type]",
                    "[attr-defined]",
                    "[index]",
                    "[arg-type]",
                ],
            ),
        ],
    );
    pyright_batch(&fixture, &[(valid, 0), (invalid, 9)]);
    if let Some(pyright) = common::resolve_pyright() {
        let mut extra_paths =
            std::env::split_paths(&common::python_fixture_search_path(&fixture.0))
                .collect::<Vec<_>>();
        if std::env::var("DYNWINRT_TEST_INSTALLED_RUNTIME").as_deref() != Ok("1") {
            extra_paths.push(common::python_source_runtime(&fixture.0));
        }
        let stubs_config = fixture.0.join("pyrightconfig.stubs.json");
        fs::write(
            &stubs_config,
            serde_json::json!({
                "typeCheckingMode": "strict",
                "reportUnusedImport": "none",
                "reportPrivateUsage": "none",
                "extraPaths": extra_paths,
                "include": ["sdk/src/sdk/**/*.pyi"],
            })
            .to_string(),
        )
        .unwrap();
        let output = Command::new(pyright)
            .args(["--pythonpath"])
            .arg(python())
            .args(["-p"])
            .arg(&stubs_config)
            .current_dir(&fixture.0)
            .env_remove("PYTHONPATH")
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", diagnostics(&output));
    }

    if has_implementation_runtime() {
        fs::write(
            fixture.0.join("map_events_runtime.py"),
            r#"from collections.abc import Callable
from typing import get_type_hints

from dynwinrt import (
    DynWinRTValue, DynWinRtDelegate, RoApartment, projected_lifetime_scope,
)
from sdk.windows.foundation import PropertyValue
from sdk.windows.foundation.collections import (
    CollectionChange, IMapChangedEventArgs_String, IObservableMap_String_Object,
    IObservableMap_String_String, PropertySet, StringMap,
)

callback_annotation = (
    Callable[..., object] | DynWinRTValue | DynWinRtDelegate
)
assert get_type_hints(PropertySet.on_map_changed)["callback"] == callback_annotation
assert get_type_hints(PropertySet.subscribe_map_changed)["callback"] == callback_annotation
assert get_type_hints(PropertySet.once_map_changed)["callback"] == Callable[..., object]

with RoApartment(1), projected_lifetime_scope():
    properties = PropertySet()
    changes = []

    def on_properties(sender, args):
        assert isinstance(sender, IObservableMap_String_Object), type(sender)
        assert isinstance(args, IMapChangedEventArgs_String), type(args)
        value = sender[args.key]
        looked_up = sender.lookup(args.key)
        assert (looked_up is None) == (value is None)
        if value is not None:
            assert looked_up.identity_raw() == value.identity_raw()
            looked_up.release()
        listed = list(sender.values())
        assert (listed[-1] is None) == (value is None)
        changes.append((
            type(sender).__name__,
            type(args).__name__,
            type(value).__name__ if value is not None else None,
            value is None,
        ))
        if listed[-1] is not None:
            listed[-1].release()
        if value is not None:
            value.release()

    unsubscribe = properties.subscribe_map_changed(on_properties)
    properties["null"] = None
    properties["null"] = PropertyValue.create_int32(1)
    unsubscribe()
    assert changes[0] == (
        "IObservableMap_String_Object",
        "IMapChangedEventArgs_String",
        None,
        True,
    ), changes
    assert changes[1][0:2] == (
        "IObservableMap_String_Object",
        "IMapChangedEventArgs_String",
    ), changes
    assert changes[1][2:] == ("DynWinRTValue", False), changes

    strings = StringMap()
    string_changes = []
    stop = strings.subscribe_map_changed(
        lambda sender, args: string_changes.append(
            (type(sender).__name__, type(args).__name__, sender[args.key])
        )
    )
    strings["k"] = "value"
    stop()
    assert string_changes == [
        ("IObservableMap_String_String", "IMapChangedEventArgs_String", "value")
    ], string_changes

print("map-changed-native-ok", changes, string_changes, flush=True)
"#,
        )
        .unwrap();
        let output = Command::new(python())
            .args(["-B", "map_events_runtime.py"])
            .current_dir(&fixture.0)
            .env("PYTHONPATH", common::python_fixture_search_path(&fixture.0))
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", diagnostics(&output));
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("map-changed-native-ok"), "{stdout}");
        assert!(
            stdout.contains(
                "('IObservableMap_String_Object', 'IMapChangedEventArgs_String', None, True)"
            ),
            "{stdout}"
        );
        assert!(stdout.contains("'DynWinRTValue', False"), "{stdout}");
    }
}

#[test]
fn natural_sdk_consumers_guard_only_nullable_results() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        return;
    };
    if !has_mypy() {
        return;
    }
    let fixture = Fixture::new();
    let output = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--class-name",
            "Windows.Foundation.Uri,Windows.Foundation.Collections.PropertySet,\
             Windows.Data.Json.JsonObject,Windows.Globalization.Calendar,\
             Windows.Security.Cryptography.CryptographicBuffer,\
             Windows.Security.Cryptography.Core.HashAlgorithmProvider,\
             Windows.Storage.StorageFolder,Windows.Storage.FileIO,\
             Windows.Storage.Streams.DataReader,Windows.Storage.Streams.DataWriter,\
             Windows.Storage.Streams.InMemoryRandomAccessStream,\
             Windows.Devices.Sensors.Accelerometer",
            "--lang",
            "py",
            "--output",
        ])
        .arg(fixture.0.join("sdk"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", diagnostics(&output));
    let imports = r#"from collections.abc import Sequence
from typing import assert_type
from dynwinrt import DynWinRTValue, WinRTCoroutine
from sdk._typing import _DynWinRTObjectReturn
from sdk.windows.data.json import IJsonValue, JsonObject
from sdk.windows.devices.sensors import Accelerometer
from sdk.windows.foundation import Uri
from sdk.windows.foundation.collections import PropertySet
from sdk.windows.globalization import Calendar
from sdk.windows.security.cryptography import CryptographicBuffer
from sdk.windows.security.cryptography.core import HashAlgorithmProvider
from sdk.windows.storage import CreationCollisionOption, FileIO, IStorageItem, StorageFile, StorageFolder
from sdk.windows.storage.streams import DataReader, DataWriter, InMemoryRandomAccessStream
"#;
    typecheck(
        &fixture,
        &["sdk"],
        &format!(
            r#"{imports}
def uri_demo() -> str:
    uri = Uri("https://example.com/a/b?x=1&y=two")
    query = {{
        entry.name: entry.value
        for entry in uri.query_parsed
        if entry is not None
    }}
    return uri.combine_uri("c/d").absolute_uri + str(query)

def json_demo() -> list[str]:
    parsed = JsonObject.parse('{{"tags": ["a", "b"]}}')
    assert_type(JsonObject.try_parse("{{}}"), tuple[JsonObject | None, bool])
    tags = parsed.get_named_array("tags")
    assert_type(tags[0], IJsonValue)
    return [value.get_string() for value in tags]

def sensor_demo() -> float | None:
    accelerometer = Accelerometer.get_default()
    if accelerometer is None:
        return None
    reading = accelerometer.get_current_reading()
    return None if reading is None else reading.acceleration_x

def calendar_demo(calendar: Calendar) -> str:
    languages: Sequence[str] = calendar.languages
    return languages[0]

def crypto_demo(data: bytes) -> str:
    buffer = CryptographicBuffer.create_from_byte_array(data)
    digest = HashAlgorithmProvider.open_algorithm("SHA256").hash_data(buffer)
    return CryptographicBuffer.encode_to_hex_string(digest)

def object_values(properties: PropertySet) -> _DynWinRTObjectReturn:
    assert_type(properties["count"], _DynWinRTObjectReturn)
    return properties.lookup("count")

async def streams_demo() -> str:
    stream = InMemoryRandomAccessStream()
    writer = DataWriter(stream.get_output_stream_at(0))
    writer.write_string("streamed text")
    written = await writer.store_async()
    reader = DataReader(stream.get_input_stream_at(0))
    return reader.read_string(await reader.load_async(written))

async def storage_demo(path: str) -> list[str]:
    folder = await StorageFolder.get_folder_from_path_async(path)
    file = await folder.create_file_async("notes.txt", CreationCollisionOption.ReplaceExisting)
    await FileIO.write_text_async(file, "first line")
    assert_type(folder.create_file_async("a.txt"), WinRTCoroutine[StorageFile])
    assert_type(folder.try_get_item_async("notes.txt"), WinRTCoroutine[IStorageItem | None])
    assert_type(folder.get_parent_async(), WinRTCoroutine[StorageFolder | None])
    return [item.name for item in await folder.get_files_async() if item is not None]
"#
        ),
        &[],
    );
}

#[test]
fn detach_stream_results_require_none_guards_on_classes_and_interfaces() {
    let Some(winmd_path) = common::resolve_windows_winmd() else {
        return;
    };
    let winmd = winmd_path.to_str().unwrap();
    let fixture = Fixture::new();
    let package = fixture.0.join("streams_generated");
    let output = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args([
            "generate",
            "--winmd",
            winmd,
            "--class-name",
            "Windows.Storage.Streams.DataWriter,Windows.Storage.Streams.DataReader,\
             Windows.Storage.Streams.InMemoryRandomAccessStream",
            "--lang",
            "py",
            "--output",
        ])
        .arg(&package)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", diagnostics(&output));

    let package = common::python_package_dir(&package);
    // Exclusive interfaces are not CLI roots. Resolve their declarations
    // independently so the class facts cannot hide a missing interface fact.
    let declarations = ["DataWriter", "DataReader"].map(|name| {
        dynwinrt_codegen::meta::parse_class(winmd, "Windows.Storage.Streams", name)
            .unwrap()
            .unwrap()
            .default_interface
            .unwrap()
    });
    let seed = interface(
        "IDetachDeclarations",
        1,
        declarations
            .iter()
            .map(|declaration| MethodMeta {
                name: format!("Get{}", declaration.name),
                return_type: Some(TypeMeta::Interface {
                    namespace: declaration.namespace.clone(),
                    name: declaration.name.clone(),
                    iid: declaration.iid.clone(),
                }),
                ..Default::default()
            })
            .collect(),
    );
    let resolved =
        dynwinrt_codegen::meta::resolve_python_dependencies(winmd, &[], &[seed], &[]).unwrap();
    let context = python::PythonProjectionContext::new(
        resolved
            .classes
            .iter()
            .map(|class| {
                TypeIdentity::named(TypeIdentityKind::Class, &class.namespace, &class.name)
            })
            .chain(resolved.interfaces.iter().map(InterfaceMeta::type_identity))
            .chain(resolved.enums.iter().map(TypeMeta::type_identity)),
        true,
    )
    .unwrap();
    for (declaration, result) in declarations.iter().zip(["IOutputStream", "IInputStream"]) {
        let interface = resolved
            .interfaces
            .iter()
            .find(|interface| interface.type_identity() == declaration.type_identity())
            .unwrap();
        assert_eq!(interface.iid, declaration.iid);
        let detach = interface
            .methods
            .iter()
            .find(|method| method.raw_name == "DetachStream")
            .unwrap();
        assert!(detach.documented_null_result, "{}", interface.name);
        let module = context.implementation_module(&interface.type_identity());
        let stub = python_stub::generate_interface_stub(&context, interface);
        assert!(stub.contains(&format!("def detach_stream(self) -> {result} | None: ...")));
        assert!(stub.contains("def detach_buffer(self) -> IBuffer: ..."));
        fs::write(package.join(format!("{module}.pyi")), stub).unwrap();
        fs::write(
            package.join(format!("{module}.py")),
            python::generate_interface(&context, interface),
        )
        .unwrap();
    }
    for (module, result) in [
        ("data_writer", "IOutputStream"),
        ("data_reader", "IInputStream"),
    ] {
        let path = package.join(format!("windows__storage__streams__{module}"));
        let stub = fs::read_to_string(path.with_extension("pyi")).unwrap();
        assert!(stub.contains(&format!("def detach_stream(self) -> {result} | None: ...")));
        assert!(stub.contains("def detach_buffer(self) -> IBuffer: ..."));
        let runtime = fs::read_to_string(path.with_extension("py")).unwrap();
        assert!(runtime.contains(&format!("def detach_stream(self) -> {result} | None:")));
    }

    if has_mypy() {
        let valid = include_str!("../fixtures/python_detach_stream_valid.py");
        let invalid = include_str!("../fixtures/python_detach_stream_invalid.py");
        typecheck_and_pyright_batch(
            &fixture,
            &["streams_generated"],
            &[(valid, &[]), (invalid, &["[union-attr]"; 8])],
            &[(valid, 0), (invalid, 8)],
            "normal",
        );
    }
    if has_implementation_runtime() {
        let output = Command::new(python())
            .args(["-B", "-c"])
            .arg(include_str!("../fixtures/python_detach_stream_native.py"))
            .current_dir(&fixture.0)
            .env("PYTHONPATH", common::python_fixture_search_path(&fixture.0))
            .output()
            .unwrap();
        println!("{}", diagnostics(&output));
        assert!(output.status.success(), "{}", diagnostics(&output));
    }
}

#[test]
fn mutable_collection_mutators_accept_none() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        return;
    };
    if !has_mypy() {
        return;
    }
    let fixture = Fixture::new();
    let output = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--class-name",
            "Windows.Storage.StorageLibrary,Windows.Data.Json.JsonObject,\
             Windows.Foundation.Collections.StringMap,Windows.Foundation.Uri,\
             Windows.Foundation.Collections.PropertySet,Windows.UI.Xaml.ResourceDictionary",
            "--lang",
            "py",
            "--output",
        ])
        .arg(fixture.0.join("sdk"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", diagnostics(&output));

    let stringable = TypeMeta::Interface {
        namespace: "Windows.Foundation".into(),
        name: "IStringable".into(),
        iid: "96369f54-8eb6-48f0-abce-c1b211e627c3".into(),
    };
    let stringable_map_type = TypeMeta::Parameterized {
        namespace: "Windows.Foundation.Collections".into(),
        name: "IMap`2".into(),
        piid: "3c2925fe-8519-45c1-aa79-197b6718c1c1".into(),
        args: vec![stringable.clone(), stringable.clone()],
    };
    let stringable_map = InterfaceMeta {
        namespace: "Windows.Foundation.Collections".into(),
        name: "IMap_IStringable_IStringable".into(),
        generic_name: Some("IMap`2".into()),
        generic_piid: Some("3c2925fe-8519-45c1-aa79-197b6718c1c1".into()),
        generic_args: vec![stringable.clone(), stringable.clone()],
        methods: vec![
            MethodMeta {
                name: "Lookup".into(),
                raw_name: "Lookup".into(),
                vtable_index: 6,
                params: vec![parameter(stringable.clone())],
                return_type: Some(stringable.clone()),
                element_access: Some(dynwinrt_codegen::meta::ElementAccess::Mutable),
                collection_inputs: vec![(0, dynwinrt_codegen::meta::CollectionInputRole::Key)],
                ..Default::default()
            },
            MethodMeta {
                name: "get_Size".into(),
                raw_name: "get_Size".into(),
                vtable_index: 7,
                is_property_getter: true,
                return_type: Some(TypeMeta::U32),
                ..Default::default()
            },
            MethodMeta {
                name: "HasKey".into(),
                raw_name: "HasKey".into(),
                vtable_index: 8,
                params: vec![parameter(stringable.clone())],
                return_type: Some(TypeMeta::Bool),
                collection_inputs: vec![(0, dynwinrt_codegen::meta::CollectionInputRole::Key)],
                ..Default::default()
            },
            MethodMeta {
                name: "GetView".into(),
                raw_name: "GetView".into(),
                vtable_index: 9,
                return_type: Some(TypeMeta::Object),
                ..Default::default()
            },
            MethodMeta {
                name: "Insert".into(),
                raw_name: "Insert".into(),
                vtable_index: 10,
                params: vec![
                    ParamMeta {
                        name: "key".into(),
                        typ: stringable.clone(),
                        direction: ParamDirection::In,
                    },
                    ParamMeta {
                        name: "value".into(),
                        typ: stringable.clone(),
                        direction: ParamDirection::In,
                    },
                ],
                return_type: Some(TypeMeta::Bool),
                collection_inputs: vec![
                    (0, dynwinrt_codegen::meta::CollectionInputRole::Key),
                    (1, dynwinrt_codegen::meta::CollectionInputRole::Value),
                ],
                ..Default::default()
            },
            MethodMeta {
                name: "Remove".into(),
                raw_name: "Remove".into(),
                vtable_index: 11,
                params: vec![parameter(stringable.clone())],
                collection_inputs: vec![(0, dynwinrt_codegen::meta::CollectionInputRole::Key)],
                ..Default::default()
            },
            MethodMeta {
                name: "Clear".into(),
                raw_name: "Clear".into(),
                vtable_index: 12,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let stringable_context = python::PythonProjectionContext::new(
        [
            stringable.type_identity(),
            stringable_map_type.type_identity(),
        ],
        true,
    )
    .unwrap();
    let stringable_module = stringable_context.implementation_module_for_interface(&stringable_map);
    fs::write(
        common::python_fixture_package(&fixture.0.join("sdk"))
            .join(format!("{stringable_module}.py")),
        python::generate_interface(&stringable_context, &stringable_map),
    )
    .unwrap();
    fs::write(
        common::python_fixture_package(&fixture.0.join("sdk"))
            .join(format!("{stringable_module}.pyi")),
        python_stub::generate_interface_stub(&stringable_context, &stringable_map),
    )
    .unwrap();
    let object_map_stub = fs::read_to_string(
        common::python_fixture_package(&fixture.0.join("sdk"))
            .join("windows__foundation__collections__i_map_object_object.pyi"),
    )
    .unwrap();
    assert!(
        object_map_stub.contains("MutableMapping[_DynWinRTObjectReturn, _DynWinRTObjectReturn]")
    );
    let pair_stub = fs::read_to_string(
        common::python_fixture_package(&fixture.0.join("sdk")).join(format!(
            "{}.pyi",
            common::python_module(TypeIdentity::closed_generic(
                TypeIdentityKind::Interface,
                "Windows.Foundation.Collections",
                "IKeyValuePair`2",
                [
                    TypeMeta::Object.type_identity(),
                    TypeMeta::Object.type_identity()
                ],
            ))
        )),
    )
    .unwrap();
    assert!(pair_stub.contains("def key(self) -> _DynWinRTObjectReturn: ..."));
    assert!(pair_stub.contains("def value(self) -> _DynWinRTObjectReturn: ..."));
    // Generic mutable collections accept native null. The stock JsonObject
    // has a validated, non-null JSON value contract instead.
    typecheck(
        &fixture,
        &["sdk"],
        &r#"from typing import assert_type
from dynwinrt import DynWinRTValue
from sdk._typing import _DynWinRTObjectReturn
from sdk.windows.data.json import IJsonValue, JsonObject, JsonValue
from sdk.windows.foundation import IStringable, Uri
from sdk.windows.foundation.collections import (
    IMap_Object_Object,
    IMap_String_String,
    IObservableVector_StorageFolder,
)
from sdk.windows.storage import StorageFolder
from sdk.windows__foundation__collections__property_set import IMap_String_Object
from sdk.__STRINGABLE_MODULE__ import (
    IMap_IStringable_IStringable,
)

def vector(folders: IObservableVector_StorageFolder) -> None:
    IObservableVector_StorageFolder.create([None])
    folders.append(None)
    folders.extend([None])
    folders.insert(0, None)
    folders[0] = None
    assert_type(folders[0], StorageFolder | None)

def mapping(values: JsonObject, json_null: JsonValue) -> None:
    values.update({"k": json_null})
    values.setdefault("k", json_null)
    values["k"] = json_null
    assert_type(values["k"], IJsonValue)

def object_values(values: IMap_String_Object, uri: Uri) -> None:
    values["none"] = None
    values["uri"] = uri
    assert_type(values["none"], _DynWinRTObjectReturn)

def reference_keys(
    objects: IMap_Object_Object, stringable: IMap_IStringable_IStringable
) -> None:
    objects[None] = None
    stringable[None] = None
    assert_type(objects[None], _DynWinRTObjectReturn)
    assert_type(stringable[None], IStringable | None)

def string_keys(values: IMap_String_String) -> None:
    values["key"] = "value"
    values.get("key")
"#
        .replace("__STRINGABLE_MODULE__", &stringable_module),
        &[],
    );

    if has_implementation_runtime() {
        // Nested IReference<T> collection wrappers call the local boxing
        // helper. Generate an otherwise synthetic module to prove recursive
        // helper detection emits it; the runtime script below imports and
        // invokes the emitted helper. A scalar collection is the negative
        // control and must not emit it.
        let reference = TypeMeta::Parameterized {
            namespace: "Windows.Foundation".into(),
            name: "IReference`1".into(),
            piid: "61c17706-2d65-11e0-9ae8-d48564015472".into(),
            args: vec![TypeMeta::I32],
        };
        let iterable = TypeMeta::Parameterized {
            namespace: "Windows.Foundation.Collections".into(),
            name: "IIterable`1".into(),
            piid: "faa585ea-6214-4217-afda-7f46de5869b3".into(),
            args: vec![reference.clone()],
        };
        let mapping = TypeMeta::Parameterized {
            namespace: "Windows.Foundation.Collections".into(),
            name: "IMap`2".into(),
            piid: "3c2925fe-8519-45c1-aa79-197b6718c1c1".into(),
            args: vec![TypeMeta::String, reference.clone()],
        };
        let nested = interface(
            "INestedReferences",
            99,
            vec![
                MethodMeta {
                    name: "SetValues".into(),
                    raw_name: "SetValues".into(),
                    params: vec![parameter(iterable.clone())],
                    ..Default::default()
                },
                MethodMeta {
                    name: "SetMapping".into(),
                    raw_name: "SetMapping".into(),
                    params: vec![parameter(mapping.clone())],
                    ..Default::default()
                },
            ],
        );
        let nested_context = python::PythonProjectionContext::new(
            [
                nested.type_identity(),
                iterable.type_identity(),
                mapping.type_identity(),
                reference.type_identity(),
            ],
            true,
        )
        .unwrap();
        let nested_module = nested_context.implementation_module_for_interface(&nested);
        let nested_source = python::generate_interface(&nested_context, &nested);
        assert!(!nested_source.contains("def _dynwinrt_box_reference("));
        assert!(nested_source.contains("_dynwinrt_box_reference"));
        assert!(nested_source.contains("_dynwinrt_vector_view(value, lambda item:"));
        assert!(nested_source.contains("_dynwinrt_map(value, lambda item:"));
        assert!(nested_source.contains("_dynwinrt_box_reference("));
        fs::write(
            common::python_fixture_package(&fixture.0.join("sdk"))
                .join(format!("{nested_module}.py")),
            nested_source,
        )
        .unwrap();

        let scalar = interface(
            "IScalarCollection",
            100,
            vec![MethodMeta {
                name: "SetValues".into(),
                raw_name: "SetValues".into(),
                params: vec![parameter(TypeMeta::Parameterized {
                    namespace: "Windows.Foundation.Collections".into(),
                    name: "IIterable`1".into(),
                    piid: "faa585ea-6214-4217-afda-7f46de5869b3".into(),
                    args: vec![TypeMeta::I32],
                })],
                ..Default::default()
            }],
        );
        let scalar_source = python::generate_interface(&nested_context, &scalar);
        assert!(!scalar_source.contains("def _dynwinrt_box_reference(value, value_type, wrap):"));
        assert!(!scalar_source.contains("_dynwinrt_box_reference("));

        let script = r#"from dynwinrt import (
    DynWinRTMethodSig, DynWinRTType, DynWinRTValue, RoApartment, WinGUID,
    projected_lifetime_scope,
)
from sdk.windows.foundation.collections import (
    IIterable_StorageFolder,
    IMap_Object_Object,
    IMap_String_String,
    IObservableVector_StorageFolder,
    IVector_String,
    IVector_StorageFolder,
)
from sdk.__STRINGABLE_MODULE__ import (
    IMap_IStringable_IStringable,
)
from sdk.windows__data__json__json_object import IID_IJsonValue, IMap_String_IJsonValue
from sdk.__NESTED_MODULE__ import _dynwinrt_box_reference

with RoApartment(1), projected_lifetime_scope():
    boxed = _dynwinrt_box_reference(
        17, DynWinRTType.i32_type(), DynWinRTValue.from_i32
    )
    assert not boxed.is_null()
    boxed.release()
    null = _dynwinrt_box_reference(
        None, DynWinRTType.i32_type(), DynWinRTValue.from_i32
    )
    assert null.is_null()
    null.release()

    for vector_type in (IVector_StorageFolder, IObservableVector_StorageFolder):
        vector = vector_type.create([None])
        assert vector[0] is None
        vector.append(None)
        vector.insert(0, None)
        vector[1] = None
        vector[1:2] = [None, None]
        vector.extend([None])
        assert list(vector) == [None] * len(vector)

        base = vector.as_vector() if hasattr(vector, "as_vector") else vector
        view = base.get_view()
        assert view is not None
        assert view[0] is None
        assert list(view) == [None] * len(view)
        iterator = base.as_interface(IIterable_StorageFolder).first()
        assert iterator is not None
        assert next(iterator) is None

    native = DynWinRTValue.create_map(
        [], [], DynWinRTType.hstring(), DynWinRTType.interface(IID_IJsonValue)
    )
    mapping = IMap_String_IJsonValue.from_value(native)
    mapping.update({"update": None})
    assert mapping.setdefault("default", None) is None
    mapping["index"] = None
    assert mapping["update"] is None
    assert mapping["default"] is None
    assert mapping["index"] is None
    assert list(mapping.values()) == [None, None, None]

    objects = IMap_Object_Object.create({None: None})
    assert None in objects
    assert objects[None] is None
    objects[None] = None
    assert objects.setdefault(None, None) is None
    assert next(iter(objects.items())) == (None, None)
    assert dict(objects) == {None: None}
    assert objects == {None: None}
    try:
        hash(objects)
    except TypeError:
        pass
    else:
        raise AssertionError("mutable maps must remain unhashable")
    object_view = objects.get_view()
    assert object_view is not None
    assert object_view[None] is None
    assert dict(object_view) == {None: None}
    del objects[None]
    assert None not in objects

    stringable = DynWinRTType.interface(
        WinGUID.parse("96369F54-8EB6-48F0-ABCE-C1B211E627C3")
    )
    stringables = IMap_IStringable_IStringable.create({None: None})
    assert None in stringables
    assert stringables[None] is None
    stringables[None] = None
    stringable_pair = DynWinRTType.parameterized(
        WinGUID.parse("02B51929-C1C4-4A7E-8940-0312B5C18500"),
        [stringable, stringable],
    )
    stringable_iterator = DynWinRTType.parameterized(
        WinGUID.parse("6A79E863-4300-459A-9966-CBB660963EE1"),
        [stringable_pair],
    )
    iterable = DynWinRTType.register_interface(
        "IIterable_IStringablePair",
        DynWinRTType.parameterized(
            WinGUID.parse("FAA585EA-6214-4217-AFDA-7F46DE5869B3"),
            [stringable_pair],
        ).iid(),
    ).add_method("First", DynWinRTMethodSig().add_out(stringable_iterator))
    iterator = DynWinRTType.register_interface(
        "IIterator_IStringablePair", stringable_iterator.iid()
    ).add_method("get_Current", DynWinRTMethodSig().add_out(stringable_pair))
    pair = DynWinRTType.register_interface(
        "IKeyValuePair_IStringable_IStringable", stringable_pair.iid()
    ).add_method("get_Key", DynWinRTMethodSig().add_out(stringable)).add_method(
        "get_Value", DynWinRTMethodSig().add_out(stringable)
    )
    iterable_value = stringables._obj.cast(iterable.iid())
    iterator_value = iterable.method(6).invoke(iterable_value, [])
    pair_value = iterator.method(6).invoke(iterator_value, [])
    assert pair.method(6).invoke(pair_value, []).is_null()
    assert pair.method(7).invoke(pair_value, []).is_null()
    del stringables[None]
    assert None not in stringables

    empty_string_map = IMap_String_String.create({})
    string_view = empty_string_map.get_view()
    assert string_view is not None
    assert string_view.split() == (None, None)

    strings = IMap_String_String.create({})
    invalid = (
        ("map key cannot be None", lambda: mapping.__setitem__(None, None)),
        ("map value cannot be None", lambda: strings.__setitem__("key", None)),
        ("map key cannot be None", lambda: IMap_String_String.create({None: "value"})),
        ("map value cannot be None", lambda: IMap_String_String.create({"key": None})),
        ("collection element cannot be None", lambda: IVector_String.create([None])),
        (
            "collection element cannot be None",
            lambda: IVector_String.create([]).append(None),
        ),
    )
    for expected, operation in invalid:
        try:
            operation()
        except TypeError as error:
            assert str(error) == expected
        else:
            raise AssertionError(f"{expected!r} was not raised")
print("nullable-collection-native-ok", flush=True)
"#
        .replace("__NESTED_MODULE__", &nested_module)
        .replace("__STRINGABLE_MODULE__", &stringable_module);
        fs::write(fixture.0.join("nullable_collections.py"), script).unwrap();
        let output = Command::new(python())
            .args(["-B", "nullable_collections.py"])
            .current_dir(&fixture.0)
            .env("PYTHONPATH", common::python_fixture_search_path(&fixture.0))
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", diagnostics(&output));
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("nullable-collection-native-ok"),
            "{}",
            diagnostics(&output)
        );
    }
}

#[test]
fn native_object_inputs_keep_projection_factories_and_context_lifetimes() {
    if !has_implementation_runtime() {
        return;
    }
    let fixture = Fixture::new();
    generate_fixture(&fixture, "views");
    let script = r#"from typing import get_type_hints
from dynwinrt import DynWinRTValue, RoApartment, project_as, projected_lifetime_scope
from views._runtime import _DynWinRTObject
from views._runtime import _DynWinRTObjectInput
from views.contoso__i_item import IItem
from views.contoso__i_content import IContent
from views.contoso__resource import Resource
from views.contoso__derived_resource import DerivedResource
from views.contoso__content import Content
from views.windows__foundation__i_closable import IClosable

class ItemHandlers:
    closed = 0

    def get_name(self) -> str:
        return "native item"

    def close(self) -> None:
        self.closed += 1

class ContentHandlers:
    def __init__(self) -> None:
        self.value: DynWinRTValue | None = None
        self.items: list[DynWinRTValue | None] = []

    def get_content(self) -> DynWinRTValue | None:
        return self.value

    def set_content(self, value: DynWinRTValue | None) -> None:
        self.value = value

    def set_object(self, value: DynWinRTValue | None) -> None:
        self.value = value

    def set_objects(self, value: list[DynWinRTValue | None]) -> None:
        self.items = value

    def get_resources(self):
        return []

    def get_counts(self):
        return []

    def get_items(self):
        return []

class WrongObject:
    _obj = 42

assert get_type_hints(Content.set_object)["value"] == _DynWinRTObjectInput
assert get_type_hints(Content.content.fset)["value"] == _DynWinRTObjectInput
assert "value" in get_type_hints(Content.set_objects)
item_handlers = ItemHandlers()
content_handlers = ContentHandlers()
with RoApartment(1), projected_lifetime_scope():
    with IItem.implement(item_handlers, IClosable.implementation(item_handlers)) as item_owner:
        with IContent.implement(content_handlers) as content_owner:
            resource = project_as(item_owner.value, Resource)
            content = project_as(content_owner.value, Content)
            interface = resource.as_interface(IItem)
            assert interface.name == "native item"
            assert IItem.from_value(resource._obj).name == "native item"
            with project_as(item_owner.value, DerivedResource) as derived:
                assert derived.__enter__() is derived
                for value in (resource, derived, interface, resource._obj):
                    content.content = value
                    result = content.content
                    assert isinstance(result, DynWinRTValue)
                    assert IItem.from_value(result).name == "native item"
                    content.set_object(value)
                    assert content_handlers.value is not None
                content.set_objects([resource, derived, interface, resource._obj])
                assert len(content_handlers.items) == 4
                assert all(item is not None for item in content_handlers.items)
                content.content = DynWinRTValue.null_value()
                assert content.content is None
            assert item_handlers.closed == 1
            try:
                with resource as entered:
                    assert entered is resource
                    raise ValueError("not suppressed")
            except ValueError as error:
                assert str(error) == "not suppressed"
            else:
                raise AssertionError("__exit__ suppressed an exception")
            assert item_handlers.closed == 2
            for invalid in (object(), 42, 3.14, WrongObject()):
                try:
                    content.set_object(invalid)
                except TypeError:
                    pass
                else:
                    raise AssertionError("invalid Object input was accepted")
            assert item_owner.take_error() is None
            assert content_owner.take_error() is None
"#;
    fs::write(fixture.0.join("runtime.py"), script).unwrap();
    let output = Command::new(python())
        .args(["-B", "runtime.py"])
        .current_dir(&fixture.0)
        .env("PYTHONPATH", common::python_fixture_search_path(&fixture.0))
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", diagnostics(&output));
}

#[test]
fn no_pyi_uri_consumer_preserves_dynamic_calls_and_reexports() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        return;
    };
    let fixture = Fixture::new();
    let output = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(winmd)
        .args([
            "--class-name",
            "Windows.Foundation.Uri",
            "--lang",
            "py",
            "--no-pyi",
            "--output",
        ])
        .arg(fixture.0.join("uri_sdk"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", diagnostics(&output));
    fs::write(
        fixture.0.join("consumer.py"),
        r#"from typing import assert_type
from uri_sdk import Uri

uri = Uri("https://example.org/")
assert_type(uri.host, str)
assert_type(uri.combine_uri("relative"), Uri | None)
"#,
    )
    .unwrap();

    // The inline baseline lacks a native mixin stub and annotations for empty specs.
    if let Some(python) = common::resolve_mypy() {
        let output = Command::new(python)
            .args([
                "-m",
                "mypy",
                "--no-site-packages",
                "--no-incremental",
                "consumer.py",
            ])
            .current_dir(&fixture.0)
            .env(
                "MYPYPATH",
                common::python_fixture_mypy_path(&fixture.0, true),
            )
            .output()
            .unwrap();
        let text = diagnostics(&output);
        assert!(
            matches!(output.status.code(), Some(0 | 1))
                && text
                    .lines()
                    .filter(|line| line.contains(": error:"))
                    .all(|line| (line.contains("\"dynwinrt.dynwinrt\"")
                        && line.contains("[import-not-found]"))
                        || (line.contains("\"_dynwinrt_impl_spec\"")
                            && line.contains("[var-annotated]"))),
            "{text}"
        );
    }
    if let Some(pyright) = common::resolve_pyright() {
        common::python_fixture_pyright_config_with_runtime(&fixture.0, true);
        let output = Command::new(pyright)
            .args(["--outputjson", "consumer.py", "uri_sdk/src"])
            .current_dir(&fixture.0)
            .output()
            .unwrap();
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(
            matches!(output.status.code(), Some(0 | 1))
                && report["generalDiagnostics"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|d| d["severity"] != "error"
                        || (d["rule"] == "reportMissingImports"
                            && d["message"]
                                .as_str()
                                .unwrap()
                                .contains("\"dynwinrt.dynwinrt\""))),
            "{}",
            diagnostics(&output)
        );
    }
}

#[test]
fn no_pyi_generated_classes_emit_like_aliases_and_typecheck_cleanly() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        return;
    };
    let fixture = Fixture::new();
    let project = fixture.0.join("nopiy_json");
    let output = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--namespace",
            "Windows.Data.Json",
            "--lang",
            "py",
            "--no-pyi",
            "--output",
        ])
        .arg(&project)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", diagnostics(&output));

    let pkg = common::python_package_dir(&project);
    assert!(!pkg.join("py.typed").exists());
    assert!(!pkg.join("_implementation_types.pyi").exists());
    for (module, alias) in [
        (
            "windows__data__json__json_array.py",
            "JsonArrayLike = JsonArray",
        ),
        (
            "windows__data__json__json_object.py",
            "JsonObjectLike = JsonObject",
        ),
        (
            "windows__data__json__json_value.py",
            "JsonValueLike = JsonValue",
        ),
    ] {
        let source = fs::read_to_string(pkg.join(module)).unwrap();
        assert!(
            source.contains(alias),
            "{module} missing {alias}:\n{source}"
        );
    }

    if let Some(py) = common::resolve_mypy() {
        for py_version in [None, Some("3.12")] {
            let cache = fixture
                .0
                .join(format!(".mypy-cache-{}", py_version.unwrap_or("default")));
            let mut cmd = Command::new(&py);
            cmd.args([
                "-m",
                "mypy",
                "--no-incremental",
                "--cache-dir",
                cache.to_str().unwrap(),
            ]);
            if let Some(version) = py_version {
                cmd.args(["--python-version", version]);
            }
            let output = cmd
                .arg(&pkg)
                .env(
                    "MYPYPATH",
                    common::python_fixture_mypy_path(&fixture.0, true),
                )
                .output()
                .unwrap();
            let text = diagnostics(&output);
            assert!(
                !text.contains("[attr-defined]")
                    && !text.contains("[name-defined]")
                    && !text.contains("Like"),
                "mypy ({py_version:?}) reported broken Like imports/names or attr errors under --no-pyi:\n{text}"
            );
            assert!(
                !text.contains("_dynwinrt_default_iid")
                    && !text.contains("_dynwinrt_collection_iid")
                    && !text.contains("_dynwinrt_interface_iid"),
                "mypy ({py_version:?}) reported base IID assignment errors under --no-pyi:\n{text}"
            );
        }
    }

    if let Some(pyright) = common::resolve_pyright() {
        let mut paths = std::env::split_paths(&common::python_fixture_search_path(&fixture.0))
            .collect::<Vec<_>>();
        paths.push(common::python_source_runtime(&fixture.0));
        fs::write(
            fixture.0.join("pyrightconfig.json"),
            serde_json::json!({
                "extraPaths": paths,
                "include": ["nopiy_json/src"],
            })
            .to_string(),
        )
        .unwrap();
        let output = Command::new(&pyright)
            .args(["--project", fixture.0.to_str().unwrap()])
            .output()
            .unwrap();
        let text = diagnostics(&output);
        assert!(
            !text.contains("Like\" is unknown import symbol")
                && !text.contains("Like\" is not defined"),
            "pyright reported broken Like imports/names under --no-pyi:\n{text}"
        );
    }
}
