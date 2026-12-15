// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use dynwinrt_codegen::codegen::python::{self, PythonProjectionContext};
use dynwinrt_codegen::meta::{self, ClassMeta, InterfaceMeta};
use dynwinrt_codegen::types::{TypeIdentity, TypeIdentityKind};
use windows_metadata::{MethodCallAttributes, Signature, Type, TypeAttributes, TypeName, writer};

const COLLIDING: &str = "_dynwinrt_collection_item";
const HELPER_ALIAS: &str = "_dynwinrt_collection_item_2";
const COLLECTIONS: &str = "Windows.Foundation.Collections";

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!(
                "python-collection-helper-collision-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
        fs::create_dir_all(&directory).unwrap();
        Self(directory)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn python() -> PathBuf {
    common::resolve_python()
}

fn success(output: Output) {
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

fn runtime_available() -> bool {
    let available = Command::new(python())
        .args([
            "-c",
            "from dynwinrt import DynWinRTValue; assert hasattr(DynWinRTValue, 'create_vector')",
        ])
        .output()
        .is_ok_and(|output| output.status.success());
    assert!(
        available || std::env::var("DYNWINRT_REQUIRE_IMPLEMENTATION_RUNTIME").as_deref() != Ok("1"),
        "the collection-helper collision probe requires the current Python binding"
    );
    if !available {
        eprintln!("Skipping the collection-helper runtime probe; set DYNWINRT_TEST_PYTHON.");
    }
    available
}

fn closed(namespace: &str, name: &str, generics: Vec<Type>) -> Type {
    Type::Name(TypeName {
        namespace: namespace.into(),
        name: name.into(),
        generics,
    })
}

fn default_attribute(file: &mut writer::File, implementation: writer::InterfaceImpl) {
    let attribute = file.TypeRef("Windows.Foundation.Metadata", "DefaultAttribute");
    let constructor = file.MemberRef(
        ".ctor",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::Void,
            types: vec![],
        },
        writer::MemberRefParent::TypeRef(attribute),
    );
    file.Attribute(
        writer::HasAttribute::InterfaceImpl(implementation),
        writer::AttributeType::MemberRef(constructor),
        &[],
    );
}

fn collection_class(file: &mut writer::File, namespace: &str, name: &str, interface: Type) {
    let object = file.TypeRef("System", "Object");
    let class = file.TypeDef(
        namespace,
        name,
        writer::TypeDefOrRef::TypeRef(object),
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
    );
    let implementation = file.InterfaceImpl(class, &interface);
    default_attribute(file, implementation);
}

fn collision_metadata(path: &Path) {
    let mut file = writer::File::new("PythonCollectionHelperCollision");
    collection_class(
        &mut file,
        "Audit.Vector",
        COLLIDING,
        closed(COLLECTIONS, "IVector`1", vec![Type::Object]),
    );
    collection_class(
        &mut file,
        "Audit.Map",
        COLLIDING,
        closed(COLLECTIONS, "IMap`2", vec![Type::Object, Type::Object]),
    );
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, file.into_stream()).unwrap();
}

fn metadata_set(custom: &Path, windows_winmd: &Path) -> String {
    format!("{};{}", custom.display(), windows_winmd.display())
}

fn parse_classes(custom: &Path, windows_winmd: &Path) -> Vec<ClassMeta> {
    ["Audit.Vector", "Audit.Map"]
        .into_iter()
        .map(|namespace| {
            meta::parse_class(&metadata_set(custom, windows_winmd), namespace, COLLIDING)
                .unwrap()
                .unwrap_or_else(|| panic!("parse {namespace}.{COLLIDING}"))
        })
        .collect()
}

fn class_identity(class: &ClassMeta) -> TypeIdentity {
    TypeIdentity::named(TypeIdentityKind::Class, &class.namespace, &class.name)
}

fn projection_context(classes: &[ClassMeta], packaged: bool) -> PythonProjectionContext {
    let identities = classes.iter().map(class_identity).chain(
        classes
            .iter()
            .flat_map(ClassMeta::all_interfaces)
            .map(InterfaceMeta::type_identity),
    );
    PythonProjectionContext::new(identities, packaged).unwrap()
}

fn module_name(context: &PythonProjectionContext, namespace: &str) -> String {
    context.implementation_module_for_named(TypeIdentityKind::Class, namespace, COLLIDING)
}

fn assert_collision_safe(source: &str, operation: &str) {
    assert!(
        source.contains("_dynwinrt_collection_item as _dynwinrt_collection_item_2"),
        "{source}"
    );
    assert!(source.contains(&format!("class {COLLIDING}(")), "{source}");
    assert!(
        source.contains(&format!("{HELPER_ALIAS}(")),
        "missing aliased helper in {operation}:\n{source}"
    );
    assert!(
        !source.contains("from ._runtime import _dynwinrt_collection_item\n"),
        "{source}"
    );
}

struct Modules {
    vector_class: String,
    map_class: String,
}

fn modules(context: &PythonProjectionContext) -> Modules {
    Modules {
        vector_class: module_name(context, "Audit.Vector"),
        map_class: module_name(context, "Audit.Map"),
    }
}

fn write_standalone(root: &Path, classes: &[ClassMeta]) -> Modules {
    let package = root.join("pyviews");
    fs::create_dir_all(&package).unwrap();
    fs::write(
        common::python_fixture_package(&package).join("__init__.py"),
        "",
    )
    .unwrap();
    fs::write(
        package.join("_runtime.py"),
        python::generate_runtime_support_module(),
    )
    .unwrap();

    let context = projection_context(classes, false);
    for class in classes {
        let module = context.implementation_module(&class_identity(class));
        let source = python::generate_class(&context, class, &Default::default());
        assert_collision_safe(&source, &module);
        fs::write(
            common::python_fixture_package(&package).join(format!("{module}.py")),
            source,
        )
        .unwrap();
    }
    modules(&context)
}

fn generate_packaged(
    root: &Path,
    custom: &Path,
    windows_winmd: &Path,
    classes: &[ClassMeta],
    no_pyi: bool,
) -> Modules {
    let package = root.join("pyviews");
    let mut command = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"));
    command
        .args(["generate", "--winmd"])
        .arg(custom)
        .args(["--ref"])
        .arg(windows_winmd)
        .args(["--output"])
        .arg(&package)
        .args([
            "--lang",
            "py",
            "--class-name",
            "Audit.Vector._dynwinrt_collection_item,Audit.Map._dynwinrt_collection_item",
        ]);
    if no_pyi {
        command.arg("--no-pyi");
    }
    success(command.output().unwrap());
    let context = projection_context(classes, true);
    let modules = modules(&context);
    for (module, operation) in [
        (&modules.vector_class, "vector operations"),
        (&modules.map_class, "map operations"),
    ] {
        let source = fs::read_to_string(
            common::python_fixture_package(&package).join(format!("{module}.py")),
        )
        .unwrap();
        assert_collision_safe(&source, operation);
    }
    modules
}

fn runtime_probe(root: &Path, modules: &Modules) {
    fs::write(
        root.join("probe.py"),
        format!(
            r#"
import importlib
import os
import dynwinrt as dw

support = importlib.import_module("pyviews._runtime")
vector_module = importlib.import_module("pyviews.{vector_class}")
map_module = importlib.import_module("pyviews.{map_class}")
Vector = vector_module.{COLLIDING}
Map = map_module.{COLLIDING}

if "DYNWINRT_EXPECT_OLD_COLLECTION_HELPER" not in os.environ:
    for module in (vector_module, map_module):
        assert module.{HELPER_ALIAS} is support._dynwinrt_collection_item
        assert module.{COLLIDING} is not support._dynwinrt_collection_item

with dw.RoApartment(1), dw.projected_lifetime_scope():
    live = dw.DynWinRTValue.activation_factory("Windows.Foundation.Uri")

    vector = Vector._from_native(
        dw.DynWinRTValue.create_vector([], dw.DynWinRTType.object())
    )
    vector.append(None)
    vector.append(live)
    assert vector[0] is None
    item = vector[1]
    assert item is not None and item.identity_raw() == live.identity_raw()
    item.release()
    vector.replace_all([live, None])
    assert vector[1] is None
    projected = type('Projected', (), {{'_obj': live}})()
    assert vector.extend(item for item in [projected, None]) is None
    assert vector.__iadd__([projected]) is vector
    for index in (2, 4):
        item = vector[index]
        assert item is not None and item.identity_raw() == live.identity_raw()
        item.release()

    mapping = Map._from_native(
        dw.DynWinRTValue.create_map(
            [], [], dw.DynWinRTType.object(), dw.DynWinRTType.object()
        )
    )
    assert mapping.insert(None, None) is False
    assert mapping.lookup(None) is None
    assert mapping.insert(live, live) is False
    value = mapping.lookup(live)
    assert value is not None and value.identity_raw() == live.identity_raw()
    value.release()
    mapping.remove(None)
    stored = mapping.setdefault(None, projected)
    assert isinstance(stored, dw.DynWinRTValue) and stored is not live
    assert stored.identity_raw() == live.identity_raw()
    stored.release()
    existing = mapping.setdefault(None, object())
    assert isinstance(existing, dw.DynWinRTValue)
    assert existing.identity_raw() == live.identity_raw()
    existing.release()
    mapping.update({{None: None}})
    mapping.update([(live, projected)])
    assert mapping[None] is None
    for operation in (
        lambda: mapping.update({{None: object()}}),
        lambda: vector.extend([42]),
    ):
        try:
            operation()
        except TypeError:
            pass
        else:
            raise AssertionError('bulk helper accepted an unboxed input')
    assert not live.is_released()

    live.release()

print("collection-helper-collision-ok")
"#,
            vector_class = modules.vector_class,
            map_class = modules.map_class,
        ),
    )
    .unwrap();
    let output = Command::new(python())
        .args(["-B", "probe.py"])
        .current_dir(root)
        .env("PYTHONPATH", common::python_fixture_search_path(root))
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("collection-helper-collision-ok"),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    success(output);
}

fn old_hardcoded_binding_fails(root: &Path, modules: &Modules) {
    for module in [&modules.vector_class, &modules.map_class] {
        let path =
            common::python_fixture_package(&root.join("pyviews")).join(format!("{module}.py"));
        let source = fs::read_to_string(&path).unwrap();
        let old = source
            .replace(
                "from ._runtime import _dynwinrt_collection_item as _dynwinrt_collection_item_2",
                "from ._runtime import _dynwinrt_collection_item",
            )
            .replace("_dynwinrt_collection_item_2(", "_dynwinrt_collection_item(");
        fs::write(path, old).unwrap();
    }
    let output = Command::new(python())
        .args(["-B", "probe.py"])
        .current_dir(root)
        .env("PYTHONPATH", common::python_fixture_search_path(root))
        .env("DYNWINRT_EXPECT_OLD_COLLECTION_HELPER", "1")
        .output()
        .unwrap();
    assert!(
        !output.status.success(),
        "old hardcoded helper unexpectedly passed"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("TypeError"),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

fn strict_typecheck(root: &Path, modules: &Modules, no_pyi: bool) {
    let Some(python_exe) = common::resolve_mypy() else {
        return;
    };
    let typing_mod = if no_pyi { "_runtime" } else { "_typing" };
    let consumer = format!(
        r#"
from typing import assert_type
from dynwinrt import DynWinRTValue
from pyviews.{typing_mod} import _DynWinRTObjectReturn
from pyviews.{vector_class} import {COLLIDING} as Vector
from pyviews.{map_class} import {COLLIDING} as Map

class Projected:
    def __init__(self, value: DynWinRTValue) -> None:
        self._obj = value

def vectors(vector: Vector, value: DynWinRTValue, projected: Projected) -> None:
    vector.append(None)
    vector.append(value)
    vector.replace_all([None, value])
    assert_type(vector.extend([projected, None]), None)
    assert_type(vector.__iadd__([projected]), Vector)
    vector += [projected, value]

def maps(mapping: Map, value: DynWinRTValue) -> None:
    mapping.insert(None, None)
    mapping.insert(value, value)
    mapping.update({{value: value, None: None}})
    mapping.update({{Projected(value): Projected(value)}})
    mapping.update([(None, Projected(value))])
    assert_type(mapping.setdefault(value, Projected(value)), _DynWinRTObjectReturn)
"#,
        typing_mod = typing_mod,
        vector_class = modules.vector_class,
        map_class = modules.map_class,
    );
    fs::write(root.join("typing_probe.py"), &consumer).unwrap();
    let binding_stubs = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("bindings")
        .join("py")
        .canonicalize()
        .unwrap();
    fs::write(
        root.join("invalid_probe.py"),
        format!(
            r#"from dynwinrt import DynWinRTValue
from pyviews.{vector_class} import {COLLIDING} as Vector
from pyviews.{map_class} import {COLLIDING} as Map

class WrongObject:
    _obj: int = 42

def invalid(vector: Vector, mapping: Map, value: DynWinRTValue) -> None:
    vector.extend([WrongObject()])
    vector += [42]
    mapping.update({{None: object()}})
    mapping.update({{object(): value}})
    mapping.setdefault(None, 42)
"#,
            vector_class = modules.vector_class,
            map_class = modules.map_class,
        ),
    )
    .unwrap();
    let installed = std::env::var("DYNWINRT_TEST_INSTALLED_RUNTIME").as_deref() == Ok("1");
    for source_stubs in if installed {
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
                "--follow-imports=silent",
                "--no-incremental",
                "--cache-dir",
                "mypy-cache",
            ])
            .current_dir(root)
            .env_remove("PYTHONPATH");
        if *source_stubs {
            command.env(
                "MYPYPATH",
                std::env::join_paths(std::iter::once(binding_stubs.clone()).chain(
                    std::env::split_paths(&common::python_fixture_search_path(root)),
                ))
                .unwrap(),
            );
        } else {
            command.env("MYPYPATH", common::python_fixture_mypy_path(root, false));
        }
        success(command.arg("typing_probe.py").output().unwrap());
        let output = command.arg("invalid_probe.py").output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        let errors = text
            .lines()
            .filter(|line| line.contains(": error:"))
            .collect::<Vec<_>>();
        assert_eq!(output.status.code(), Some(1), "{text}");
        assert_eq!(errors.len(), 5, "{text}");
        for (line, code) in errors.iter().zip([
            "[list-item]",
            "[list-item]",
            "[dict-item]",
            "[type-var]",
            "[arg-type]",
        ]) {
            assert!(
                line.starts_with("invalid_probe.py:") && line.ends_with(code),
                "{text}"
            );
        }
    }
    if !no_pyi && let Some(pyright) = common::resolve_pyright() {
        fs::write(
            root.join("pyright_probe.py"),
            format!("# pyright: strict, reportPrivateUsage=false\n{consumer}"),
        )
        .unwrap();
        common::python_fixture_pyright_config(root);
        success(
            Command::new(pyright)
                .args(["--pythonpath"])
                .arg(&python_exe)
                .arg("pyright_probe.py")
                .current_dir(root)
                .env_remove("PYTHONPATH")
                .output()
                .unwrap(),
        );
    }
}

fn assert_incremental_parity(
    complete: &Path,
    root: &Path,
    custom: &Path,
    windows_winmd: &Path,
    no_pyi: bool,
) {
    let incremental = root.join("pyviews");
    for class in [
        "Audit.Vector._dynwinrt_collection_item",
        "Audit.Map._dynwinrt_collection_item",
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"));
        command
            .args(["generate", "--winmd"])
            .arg(custom)
            .args(["--ref"])
            .arg(windows_winmd)
            .args(["--lang", "py", "--class-name", class, "--output"])
            .arg(&incremental);
        if no_pyi {
            command.arg("--no-pyi");
        }
        success(command.output().unwrap());
    }
    let modules = |directory: &Path| {
        let mut files = fs::read_dir(common::python_package_dir(directory))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| {
                Path::new(name)
                    .extension()
                    .is_some_and(|ext| ext == "py" || ext == "pyi")
            })
            .collect::<Vec<_>>();
        files.sort();
        files
    };
    let files = modules(&complete.join("pyviews"));
    assert_eq!(modules(&incremental), files);
    for file in files {
        assert_eq!(
            fs::read(common::python_package_dir(&complete.join("pyviews")).join(&file)).unwrap(),
            fs::read(common::python_package_dir(&incremental).join(&file)).unwrap(),
            "incremental helper surface drift: {}",
            file.to_string_lossy()
        );
    }
}

#[test]
fn string_result_helper_yields_to_map_and_vector_class_names() {
    let Some(windows_winmd) = common::resolve_windows_winmd() else {
        return;
    };
    let fixture = Fixture::new();
    let custom = fixture.0.join("Strings.winmd");
    let mut file = writer::File::new("StringHelperCollision");
    for (namespace, interface, args) in [
        ("Audit.Vector", "IVector`1", vec![Type::String]),
        ("Audit.Map", "IMap`2", vec![Type::String, Type::String]),
    ] {
        collection_class(
            &mut file,
            namespace,
            "_dynwinrt_string",
            closed(COLLECTIONS, interface, args),
        );
    }
    fs::write(&custom, file.into_stream()).unwrap();
    let available = runtime_available();
    for mode in ["typed", "no_pyi"] {
        let root = fixture.0.join(mode);
        let package = root.join("pyviews");
        let mut command = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"));
        command
            .args(["generate", "--winmd"])
            .arg(&custom)
            .arg("--ref")
            .arg(&windows_winmd)
            .arg("--output")
            .arg(&package)
            .args([
                "--lang",
                "py",
                "--class-name",
                "Audit.Vector._dynwinrt_string,Audit.Map._dynwinrt_string",
            ]);
        if mode == "no_pyi" {
            command.arg("--no-pyi");
        }
        success(command.output().unwrap());
        let mut imports = String::new();
        for (namespace, alias) in [("Audit.Vector", "Vector"), ("Audit.Map", "Map")] {
            let class = meta::parse_class(
                &metadata_set(&custom, &windows_winmd),
                namespace,
                "_dynwinrt_string",
            )
            .unwrap()
            .unwrap();
            let module = projection_context(std::slice::from_ref(&class), true)
                .implementation_module(&class_identity(&class));
            let source = fs::read_to_string(
                common::python_fixture_package(&package).join(format!("{module}.py")),
            )
            .unwrap();
            assert!(
                source.contains("_dynwinrt_string as _dynwinrt_string_2"),
                "{source}"
            );
            imports.push_str(&format!(
                "from pyviews.{module} import _dynwinrt_string as {alias}\n"
            ));
        }
        if available {
            success(
                Command::new(python())
                    .args([
                        "-B",
                        "-c",
                        &format!(
                            r#"{imports}
import dynwinrt as dw
with dw.RoApartment(1), dw.projected_lifetime_scope():
    t = dw.DynWinRTType.hstring()
    box = dw.DynWinRTValue.from_hstring
    vector = Vector._from_native(dw.DynWinRTValue.create_vector([box('hello')], t))
    mapping = Map._from_native(dw.DynWinRTValue.create_map([box('key')], [box('hello')], t, t))
    assert vector.get_at(0) == mapping.lookup('key') == 'hello'
"#
                        ),
                    ])
                    .current_dir(&root)
                    .env("PYTHONPATH", common::python_fixture_search_path(&root))
                    .output()
                    .unwrap(),
            );
        }
    }
}

#[test]
fn collection_helper_aliases_execute_for_packaged_and_standalone_outputs() {
    let Some(windows_winmd) = common::resolve_windows_winmd() else {
        return;
    };
    let fixture = Fixture::new();
    let custom = fixture.0.join("metadata").join("Collision.winmd");
    collision_metadata(&custom);
    let classes = parse_classes(&custom, &windows_winmd);
    assert_eq!(classes.len(), 2);

    let standalone = fixture.0.join("standalone");
    let modules = write_standalone(&standalone, &classes);
    if runtime_available() {
        runtime_probe(&standalone, &modules);
        old_hardcoded_binding_fails(&standalone, &modules);
    }

    let packaged = fixture.0.join("packaged");
    let modules = generate_packaged(&packaged, &custom, &windows_winmd, &classes, false);
    assert_incremental_parity(
        &packaged,
        &fixture.0.join("incremental"),
        &custom,
        &windows_winmd,
        false,
    );
    strict_typecheck(&packaged, &modules, false);
    if runtime_available() {
        runtime_probe(&packaged, &modules);
    }

    let no_pyi = fixture.0.join("no_pyi");
    let modules = generate_packaged(&no_pyi, &custom, &windows_winmd, &classes, true);
    assert_incremental_parity(
        &no_pyi,
        &fixture.0.join("incremental_no_pyi"),
        &custom,
        &windows_winmd,
        true,
    );
    assert!(
        fs::read_dir(common::python_package_dir(&no_pyi.join("pyviews")))
            .unwrap()
            .all(|entry| {
                entry
                    .unwrap()
                    .path()
                    .extension()
                    .is_none_or(|ext| ext != "pyi")
            })
    );
    strict_typecheck(&no_pyi, &modules, true);
    if runtime_available() {
        runtime_probe(&no_pyi, &modules);
    }
}
