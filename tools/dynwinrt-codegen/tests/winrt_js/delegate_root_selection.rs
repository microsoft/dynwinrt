// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::common;
use crate::support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use dynwinrt_codegen::meta;
use dynwinrt_codegen::types::{TypeIdentityKind, TypeMeta};
use windows_metadata::{
    FieldAttributes, GenericParamAttributes, HasAttributes, MethodAttributes, MethodCallAttributes,
    MethodImplAttributes, ParamAttributes, Signature, Type, TypeAttributes, TypeName, Value,
    reader, writer,
};

const NAMESPACE: &str = "Windows.System.Threading";
const DEFAULT_WINDOWS_WINMD: &str =
    r"C:\Program Files (x86)\Windows Kits\10\UnionMetadata\10.0.26100.0\Windows.winmd";
static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let path = repo().join("target").join(format!(
            "dr{}-{}",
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

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn windows_winmd() -> Option<PathBuf> {
    support::resolve_windows_winmd()
}

fn stock_metadata_paths(winmd: &Path) -> String {
    let mut inputs = vec![winmd.to_str().unwrap().to_owned()];
    if !meta::list_namespaces(&inputs[0])
        .iter()
        .any(|namespace| namespace == "Windows" || namespace.starts_with("Windows."))
    {
        // Keep a versioned Facade's matching contract; an unversioned Facade needs
        // the CLI's versioned-SDK discovery. Both retain the original input.
        let matching_native = winmd
            .parent()
            .filter(|parent| {
                parent
                    .file_name()
                    .is_some_and(|name| name.eq_ignore_ascii_case("Facade"))
            })
            .and_then(Path::parent)
            .filter(|parent| {
                parent
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("10."))
            })
            .map(|version| version.join("Windows.winmd"))
            .filter(|path| path.is_file());
        let (native, selection) = if let Some(native) = matching_native {
            (native, "matching versioned SDK")
        } else {
            (native_sdk_winmd(), "CLI versioned-SDK fallback")
        };
        eprintln!(
            "Supplementing {} with native SDK contracts from {} ({selection})",
            winmd.display(),
            native.display()
        );
        inputs.push(native.to_str().unwrap().to_owned());
    }
    meta::expand_winmd_paths(&inputs.join(";"))
}

fn native_sdk_winmd() -> PathBuf {
    // Same version discovery as main.rs::find_windows_sdk_winmd, not CLR Facade sorting.
    let base = Path::new(DEFAULT_WINDOWS_WINMD)
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let mut versions = fs::read_dir(base)
        .expect("discover installed native SDK metadata")
        .map(|entry| entry.expect("read SDK metadata directory").path())
        .filter(|path| path.is_dir())
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("10."))
        .collect::<Vec<_>>();
    versions.sort();
    versions
        .into_iter()
        .rev()
        .map(|version| base.join(version).join("Windows.winmd"))
        .find(|path| path.is_file())
        .expect("installed native Windows.winmd required for delegate contracts")
}

fn metadata_index(paths: &str) -> reader::Index {
    reader::Index::new(
        paths
            .split(';')
            .map(|path| reader::File::read(path).expect("read expanded metadata input"))
            .collect(),
    )
}

fn diagnostics(output: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn generate(
    metadata: &Path,
    output: &Path,
    namespace: &str,
    roots: Option<&str>,
    language: &str,
    no_pyi: bool,
) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"));
    command
        .args(["generate", "--winmd"])
        .arg(metadata)
        .args(["--namespace", namespace, "--lang", language, "--output"])
        .arg(output);
    if let Some(roots) = roots {
        command.args(["--class-name", roots]);
    }
    if no_pyi {
        command.arg("--no-pyi");
    }
    command.output().unwrap()
}

fn generate_ok(metadata: &Path, output: &Path, roots: Option<&str>, language: &str, no_pyi: bool) {
    let result = generate(metadata, output, NAMESPACE, roots, language, no_pyi);
    assert!(result.status.success(), "{}", diagnostics(&result));
}

fn module_file(output: &Path, name: &str, language: &str, extension: &str) -> PathBuf {
    if language == "js" {
        output
            .join("windows")
            .join("system")
            .join("threading")
            .join(format!("{name}.{extension}"))
    } else {
        let module = dynwinrt_codegen::codegen::python::to_snake_case_filename(name);
        common::python_package_dir(output)
            .join(format!("windows__system__threading__{module}.{extension}"))
    }
}

fn assert_delegate(output: &Path, name: &str, language: &str, no_pyi: bool) {
    let extension = if language == "js" { "js" } else { "py" };
    let source = fs::read_to_string(module_file(output, name, language, extension)).unwrap();
    assert!(source.contains(&format!("IID_{name} = ")), "{source}");
    assert!(
        source.contains(&format!("{name}_PARAM_TYPES = [")),
        "{source}"
    );
    assert!(!source.contains(&format!("class {name}:")), "{source}");
    assert!(!source.contains(&format!("class {name}(")), "{source}");
    assert!(!source.contains("Placeholder"), "{source}");
    if language == "js" {
        assert!(
            source.contains(&format!("exports.IID_{name} = IID_{name};")),
            "{source}"
        );
        let declaration = fs::read_to_string(module_file(output, name, language, "d.ts")).unwrap();
        assert!(
            declaration.contains(&format!("export type {name} = ")),
            "{declaration}"
        );
    } else if !no_pyi {
        let stub = fs::read_to_string(module_file(output, name, language, "pyi")).unwrap();
        assert!(stub.contains(&format!("IID_{name}: WinGUID")), "{stub}");
        assert!(
            stub.contains(&format!("{name}_PARAM_TYPES: list[DynWinRTType]")),
            "{stub}"
        );
    } else {
        assert!(!module_file(output, name, language, "pyi").exists());
        assert!(!common::python_package_dir(output).join("py.typed").exists());
    }
}

fn assert_same_modules(
    expected: &Path,
    actual: &Path,
    names: &[&str],
    language: &str,
    no_pyi: bool,
) {
    let extensions = match (language, no_pyi) {
        ("js", _) => &["js", "d.ts"][..],
        ("py", false) => &["py", "pyi"][..],
        ("py", true) => &["py"][..],
        _ => unreachable!(),
    };
    for name in names {
        for extension in extensions {
            let expected = module_file(expected, name, language, extension);
            let actual = module_file(actual, name, language, extension);
            assert_eq!(
                fs::read(&expected).unwrap(),
                fs::read(&actual).unwrap(),
                "{} differs from {}",
                actual.display(),
                expected.display()
            );
        }
    }
}

#[test]
fn stock_delegate_roots_match_automatic_dependencies_in_both_languages() {
    let Some(winmd) = windows_winmd() else {
        return;
    };
    for (language, no_pyi) in [("js", false), ("py", false), ("py", true)] {
        let namespace_fixture = Fixture::new();
        let namespace = namespace_fixture.0.join("namespace");
        generate_ok(&winmd, &namespace, None, language, no_pyi);
        for (class, delegate) in [
            ("ThreadPool", "WorkItemHandler"),
            ("ThreadPoolTimer", "TimerElapsedHandler"),
        ] {
            let fixture = Fixture::new();
            let automatic = fixture.0.join("automatic");
            generate_ok(&winmd, &automatic, Some(class), language, no_pyi);
            assert_delegate(&automatic, delegate, language, no_pyi);
            for roots in [
                delegate.to_string(),
                format!("{class},{delegate}"),
                format!("{delegate},{class}"),
            ] {
                let explicit = fixture.0.join("explicit");
                generate_ok(&winmd, &explicit, Some(&roots), language, no_pyi);
                assert_delegate(&explicit, delegate, language, no_pyi);
                assert_same_modules(&automatic, &explicit, &[delegate], language, no_pyi);
                if roots.contains(class) {
                    assert_same_modules(&automatic, &explicit, &[class], language, no_pyi);
                }
            }

            let incremental = fixture.0.join("incremental");
            for roots in [
                delegate.to_string(),
                class.to_string(),
                format!("{class},{delegate}"),
                format!("{delegate},{class}"),
                format!("{delegate},{class}"),
            ] {
                generate_ok(&winmd, &incremental, Some(&roots), language, no_pyi);
                assert_delegate(&incremental, delegate, language, no_pyi);
            }
            assert_same_modules(
                &automatic,
                &incremental,
                &[class, delegate],
                language,
                no_pyi,
            );

            generate_ok(&winmd, &automatic, Some(delegate), language, no_pyi);
            if language == "js" {
                let shim = fs::read_to_string(automatic.join("lifetime.js")).unwrap();
                assert!(shim.contains(r#""delegates""#), "{shim}");
            }
            assert_delegate(&automatic, delegate, language, no_pyi);
            assert_same_modules(
                &incremental,
                &automatic,
                &[class, delegate],
                language,
                no_pyi,
            );

            assert_delegate(&namespace, delegate, language, no_pyi);
            assert_same_modules(&incremental, &namespace, &[delegate], language, no_pyi);
        }
    }
}

#[test]
fn stock_delegate_classification_preserves_winmd_identity_and_invoke_contracts() {
    let Some(winmd) = windows_winmd() else {
        return;
    };
    let paths = stock_metadata_paths(&winmd);
    assert_stock_delegate_contracts(&paths);
    let error = meta::parse_delegate(&paths, "Windows.Foundation", "EventHandler").unwrap_err();
    assert!(error.contains("open generic delegate roots"), "{error}");
    let fixture = Fixture::new();
    for language in ["js", "py"] {
        let output = fixture.0.join(language);
        let result = generate(
            Path::new(&paths),
            &output,
            "Windows.Foundation",
            Some("EventHandler"),
            language,
            false,
        );
        assert!(!result.status.success(), "{}", diagnostics(&result));
        assert!(diagnostics(&result).contains("open generic delegate roots"));
        assert!(!output.exists());
    }
}

fn assert_stock_delegate_contracts(path: &str) {
    let index = metadata_index(path);
    for (class, name) in [
        ("ThreadPool", "WorkItemHandler"),
        ("ThreadPoolTimer", "TimerElapsedHandler"),
    ] {
        let definition = index.get(NAMESPACE, name).next().unwrap();
        let base = definition.extends().unwrap();
        assert_eq!(
            (base.namespace(), base.name()),
            ("System", "MulticastDelegate")
        );
        assert!(definition.flags().contains(TypeAttributes::WindowsRuntime));
        assert!(!definition.flags().contains(TypeAttributes::Interface));
        assert!(definition.generic_params().next().is_none());
        assert!(definition.find_attribute("GuidAttribute").is_some());
        assert!(
            meta::parse_public_interface(path, NAMESPACE, name)
                .unwrap()
                .is_none()
        );

        let root = meta::parse_delegate(path, NAMESPACE, name)
            .unwrap()
            .unwrap();
        assert_eq!(
            root.type_identity().kind(),
            Some(TypeIdentityKind::Delegate)
        );
        let class = meta::parse_class(path, NAMESPACE, class).unwrap().unwrap();
        let dependencies = meta::resolve_dependencies(path, &[class], &[], &[]).unwrap();
        let dependency = dependencies
            .interfaces
            .iter()
            .find(|interface| interface.namespace == NAMESPACE && interface.name == name)
            .unwrap();
        assert_eq!(root.iid, dependency.iid);
        let invoke = root
            .methods
            .iter()
            .find(|method| method.name == "Invoke")
            .unwrap();
        let dependency_invoke = dependency
            .methods
            .iter()
            .find(|method| method.name == "Invoke")
            .unwrap();
        assert!(invoke.return_type.is_none());
        assert_eq!(invoke.params.len(), 1);
        assert_eq!(invoke.params[0].typ, dependency_invoke.params[0].typ);
        assert_eq!(
            invoke.params[0].direction,
            dependency_invoke.params[0].direction
        );
        if name == "WorkItemHandler" {
            assert_eq!(root.iid, "1d1a8b8b-fa66-414f-9cbd-b65fc99d17fa");
            assert_eq!(invoke.params[0].typ, TypeMeta::AsyncAction);
        } else {
            assert!(matches!(
                &invoke.params[0].typ,
                TypeMeta::RuntimeClass { namespace, name, .. }
                    if namespace == NAMESPACE && name == "ThreadPoolTimer"
            ));
        }
        eprintln!("{NAMESPACE}.{name}: {} -> {:?}", root.iid, invoke.params);
    }
    for (namespace, name) in [
        (NAMESPACE, "ThreadPool"),
        (NAMESPACE, "WorkItemPriority"),
        ("Windows.Foundation", "Point"),
        ("Windows.Foundation", "IStringable"),
        ("Windows.Foundation", "IUriRuntimeClass"),
        ("Windows.Foundation", "IReference"),
    ] {
        assert!(
            meta::parse_delegate(path, namespace, name)
                .unwrap()
                .is_none()
        );
    }
}

#[test]
fn sdk_facade_and_native_contract_graphs_match_generated_delegates() {
    let Some(_) = windows_winmd() else {
        return;
    };
    let native = native_sdk_winmd();
    let native_paths = stock_metadata_paths(&native);
    assert_stock_delegate_contracts(&native_paths);
    let fixture = Fixture::new();
    let version = native.parent().unwrap();
    for (index, facade) in [
        version.join("Facade").join("Windows.winmd"),
        version
            .parent()
            .unwrap()
            .join("Facade")
            .join("Windows.winmd"),
    ]
    .iter()
    .enumerate()
    {
        assert!(
            facade.is_file(),
            "SDK Facade control at {}",
            facade.display()
        );
        let raw = reader::Index::read(facade).expect("read SDK CLR Facade control");
        assert!(
            raw.get(NAMESPACE, "WorkItemHandler").next().is_none(),
            "CLR Facade control must require native metadata supplementation"
        );
        let facade_paths = stock_metadata_paths(facade);
        assert_eq!(facade_paths.split(';').next(), facade.to_str());
        assert_stock_delegate_contracts(&facade_paths);
        for language in ["js", "py"] {
            let native_output = fixture.0.join(format!("{language}-native"));
            let facade_output = fixture.0.join(format!("{language}-facade-{index}"));
            let raw_facade_output = fixture.0.join(format!("{language}-raw-facade-{index}"));
            for (input, output) in [
                (Path::new(&native_paths), &native_output),
                (Path::new(&facade_paths), &facade_output),
                (facade.as_path(), &raw_facade_output),
            ] {
                generate_ok(
                    input,
                    output,
                    Some("ThreadPool,WorkItemHandler,ThreadPoolTimer,TimerElapsedHandler"),
                    language,
                    false,
                );
                assert_delegate(output, "WorkItemHandler", language, false);
                assert_delegate(output, "TimerElapsedHandler", language, false);
                assert_same_modules(
                    &native_output,
                    output,
                    &[
                        "ThreadPool",
                        "WorkItemHandler",
                        "ThreadPoolTimer",
                        "TimerElapsedHandler",
                    ],
                    language,
                    false,
                );
            }
        }
    }
}

fn guid(file: &mut writer::File, definition: writer::TypeDef, values: Vec<Value>) {
    let attribute = file.TypeRef("Windows.Foundation.Metadata", "GuidAttribute");
    let types = values
        .iter()
        .map(|value| match value {
            Value::U32(_) => Type::U32,
            Value::U16(_) => Type::U16,
            Value::U8(_) => Type::U8,
            Value::I32(_) => Type::I32,
            Value::Utf8(_) => Type::String,
            _ => unreachable!(),
        })
        .collect();
    let constructor = file.MemberRef(
        ".ctor",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::Void,
            types,
        },
        writer::MemberRefParent::TypeRef(attribute),
    );
    file.Attribute(
        writer::HasAttribute::TypeDef(definition),
        writer::AttributeType::MemberRef(constructor),
        &values
            .into_iter()
            .map(|value| (String::new(), value))
            .collect::<Vec<_>>(),
    );
}

fn delegate_fixture() -> Vec<u8> {
    let mut file = writer::File::new("DelegateRoots");
    let base = file.TypeRef("System", "MulticastDelegate");
    let object = file.TypeRef("System", "Object");
    for name in [
        "ValidHandler",
        "ClrHandler",
        "PrivateHandler",
        "NestedHandler",
        "InterfaceHandler",
        "MissingGuid",
        "ShortGuid",
        "WrongGuidTypes",
        "MissingCtor",
        "MissingInvoke",
        "DuplicateInvoke",
        "StaticInvoke",
        "MissingParam",
        "InOutParam",
        "NativePointer",
        "PreserveSig",
        "GenericHandler",
        "Pretender",
    ] {
        let visibility = match name {
            "PrivateHandler" => TypeAttributes::default(),
            _ => TypeAttributes::Public,
        };
        let flags = visibility | TypeAttributes::Sealed;
        let flags = if name == "NestedHandler" {
            // This includes nested visibility bits absent from the writer's named constants.
            !TypeAttributes::Interface
        } else if name == "InterfaceHandler" {
            flags | TypeAttributes::Interface
        } else {
            flags
        };
        let definition = file.TypeDef(
            "Tests.DelegateRoots",
            name,
            writer::TypeDefOrRef::TypeRef(if name == "Pretender" { object } else { base }),
            if name == "ClrHandler" {
                flags
            } else {
                flags | TypeAttributes::WindowsRuntime
            },
        );
        if name == "GenericHandler" {
            file.GenericParam(
                "T",
                writer::TypeOrMethodDef::TypeDef(definition),
                0,
                GenericParamAttributes::default(),
            );
        }
        if name != "MissingGuid" {
            let mut values = vec![Value::U32(1), Value::U16(2), Value::U16(3)];
            values.extend((4..12).map(Value::U8));
            if name == "ShortGuid" {
                values = vec![Value::Utf8("not-a-guid".into())];
            } else if name == "WrongGuidTypes" {
                values[0] = Value::I32(1);
            }
            guid(&mut file, definition, values);
        }
        if name != "MissingCtor" {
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
        }
        if name == "MissingInvoke" {
            continue;
        }
        for _ in 0..if name == "DuplicateInvoke" { 2 } else { 1 } {
            file.MethodDef(
                "Invoke",
                &Signature {
                    flags: if name == "StaticInvoke" {
                        MethodCallAttributes::default()
                    } else {
                        MethodCallAttributes::HASTHIS
                    },
                    return_type: Type::Void,
                    types: vec![if name == "NativePointer" {
                        Type::PtrMut(Box::new(Type::I32), 1)
                    } else {
                        Type::I32
                    }],
                },
                MethodAttributes::Public | MethodAttributes::Virtual | MethodAttributes::NewSlot,
                if name == "PreserveSig" {
                    MethodImplAttributes::PreserveSig
                } else {
                    MethodImplAttributes::default()
                },
            );
            if name != "MissingParam" {
                file.Param(
                    "value",
                    1,
                    if name == "InOutParam" {
                        ParamAttributes::In | ParamAttributes::Out
                    } else {
                        ParamAttributes::In
                    },
                );
            }
        }
    }
    file.into_stream()
}

#[test]
fn standalone_namespace_delegates_are_emitted_without_referencing_classes() {
    let fixture = Fixture::new();
    let mut file = writer::File::new("StandaloneDelegate");
    let base = file.TypeRef("System", "MulticastDelegate");
    let definition = file.TypeDef(
        "Tests.StandaloneDelegate",
        "Handler",
        writer::TypeDefOrRef::TypeRef(base),
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
    );
    let mut values = vec![Value::U32(1), Value::U16(2), Value::U16(3)];
    values.extend((4..12).map(Value::U8));
    guid(&mut file, definition, values);
    for name in [".ctor", "Invoke"] {
        file.MethodDef(
            name,
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: Type::Void,
                types: vec![],
            },
            MethodAttributes::Public,
            MethodImplAttributes::default(),
        );
    }
    let metadata = fixture.0.join("Standalone.winmd");
    fs::write(&metadata, file.into_stream()).unwrap();
    for language in ["js", "py"] {
        let output = fixture.0.join(language);
        let result = generate(
            &metadata,
            &output,
            "Tests.StandaloneDelegate",
            None,
            language,
            false,
        );
        assert!(result.status.success(), "{}", diagnostics(&result));
        let module = if language == "js" {
            output
                .join("tests")
                .join("standalone-delegate")
                .join("Handler.js")
        } else {
            common::python_package_dir(&output).join("tests__standalone_delegate__handler.py")
        };
        let source = fs::read_to_string(module).unwrap();
        assert!(source.contains("IID_Handler = "), "{source}");
        assert!(source.contains("Handler_PARAM_TYPES = []"), "{source}");
        assert!(!source.contains("class Handler:"), "{source}");
        assert!(!source.contains("class Handler("), "{source}");
    }
}

#[test]
fn malformed_or_non_winrt_delegate_roots_fail_before_class_fallback() {
    let fixture = Fixture::new();
    let metadata = fixture.0.join("DelegateRoots.winmd");
    fs::write(&metadata, delegate_fixture()).unwrap();
    let path = metadata.to_str().unwrap();
    let namespace = "Tests.DelegateRoots";
    let valid = meta::parse_delegate(path, namespace, "ValidHandler")
        .unwrap()
        .unwrap();
    assert!(valid.is_delegate());
    assert_eq!(
        valid
            .methods
            .iter()
            .find(|method| method.name == "Invoke")
            .unwrap()
            .params[0]
            .typ,
        TypeMeta::I32
    );
    assert!(
        meta::parse_delegate(path, namespace, "Pretender")
            .unwrap()
            .is_none()
    );
    assert!(
        meta::parse_delegate(path, namespace, "DoesNotExist")
            .unwrap()
            .is_none()
    );
    for (name, reason) in [
        ("ClrHandler", "not a public Windows Runtime delegate"),
        ("PrivateHandler", "not a public Windows Runtime delegate"),
        ("NestedHandler", "not a public Windows Runtime delegate"),
        ("InterfaceHandler", "not a public Windows Runtime delegate"),
        ("MissingGuid", "missing GuidAttribute"),
        ("ShortGuid", "malformed GuidAttribute"),
        ("WrongGuidTypes", "malformed GuidAttribute"),
        (
            "MissingCtor",
            "requires .ctor and exactly one Invoke contract",
        ),
        (
            "MissingInvoke",
            "requires .ctor and exactly one Invoke contract",
        ),
        (
            "DuplicateInvoke",
            "requires .ctor and exactly one Invoke contract",
        ),
        ("StaticInvoke", "unsupported native calling convention"),
        ("MissingParam", "incomplete delegate parameter contracts"),
        ("InOutParam", "unsupported direction contract"),
        ("NativePointer", "unsupported native type PtrMut"),
        ("PreserveSig", "unsupported native calling convention"),
        ("GenericHandler", "open generic delegate roots"),
    ] {
        let error = meta::parse_delegate(path, namespace, name).unwrap_err();
        assert!(error.contains(reason), "{name}: {error}");
        for language in ["js", "py"] {
            let output = fixture.0.join(format!("{name}-{language}"));
            let result = generate(&metadata, &output, namespace, Some(name), language, false);
            assert!(!result.status.success(), "{name}: {}", diagnostics(&result));
            assert!(
                diagnostics(&result).contains(reason),
                "{}",
                diagnostics(&result)
            );
            assert!(
                !output.exists(),
                "invalid root committed {}",
                output.display()
            );
        }
    }
}

fn python() -> PathBuf {
    common::resolve_python()
}

fn has_python_delegate_runtime() -> bool {
    let available = Command::new(python())
        .args([
            "-I",
            "-c",
            "from dynwinrt import DynWinRtDelegate; assert hasattr(DynWinRtDelegate, 'create_with_signature')",
        ])
        .output()
        .is_ok_and(|output| output.status.success());
    assert!(
        available || std::env::var("DYNWINRT_REQUIRE_IMPLEMENTATION_RUNTIME").as_deref() != Ok("1"),
        "DYNWINRT_REQUIRE_IMPLEMENTATION_RUNTIME=1 requires the matching Python delegate runtime"
    );
    available
}

fn js_runtime_package(output: &Path, runtime: &Path) {
    let package = output
        .join("node_modules")
        .join("@microsoft")
        .join("dynwinrt");
    fs::create_dir_all(package.parent().unwrap()).unwrap();
    let link = Command::new("node")
        .args([
            "-e",
            "require('node:fs').symlinkSync(process.argv[1], process.argv[2], 'junction')",
        ])
        .arg(runtime)
        .arg(package)
        .output()
        .unwrap();
    assert!(link.status.success(), "runtime link failed: {link:?}");
}

fn bounded_native(command: &mut Command) -> Output {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            child.kill().unwrap();
            let output = child.wait_with_output().unwrap();
            panic!("Native delegate child timed out: {}", diagnostics(&output));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{}", diagnostics(&output));
    let evidence = String::from_utf8_lossy(&output.stdout);
    assert!(evidence.contains("\"callbacks\""), "{evidence}");
    eprintln!("{evidence}");
    output
}

pub(super) fn full_signature_fixture() -> Vec<u8> {
    let mut file = writer::File::new("DelegateSignatures");
    let value_type = file.TypeRef("System", "ValueType");
    file.TypeDef(
        "Tests.Callbacks",
        "Pair",
        writer::TypeDefOrRef::TypeRef(value_type),
        TypeAttributes::Public
            | TypeAttributes::Sealed
            | TypeAttributes::WindowsRuntime
            | TypeAttributes::SequentialLayout,
    );
    file.Field("First", &Type::I32, FieldAttributes::Public);
    file.Field("Second", &Type::I32, FieldAttributes::Public);
    file.TypeDef(
        "Tests.Callbacks",
        "ViewHolder",
        writer::TypeDefOrRef::TypeRef(value_type),
        TypeAttributes::Public
            | TypeAttributes::Sealed
            | TypeAttributes::WindowsRuntime
            | TypeAttributes::SequentialLayout,
    );
    let object_view = Type::Name(TypeName {
        namespace: "Windows.Foundation.Collections".into(),
        name: "IVectorView`1".into(),
        generics: vec![Type::Object],
    });
    file.Field("View", &object_view, FieldAttributes::Public);
    file.TypeDef(
        "Tests.Callbacks",
        "DelegateHolder",
        writer::TypeDefOrRef::TypeRef(value_type),
        TypeAttributes::Public
            | TypeAttributes::Sealed
            | TypeAttributes::WindowsRuntime
            | TypeAttributes::SequentialLayout,
    );
    file.Field(
        "Handler",
        &Type::named("Tests.Callbacks", "ValueHandler"),
        FieldAttributes::Public,
    );
    let base = file.TypeRef("System", "MulticastDelegate");
    let closed = |ns: &str, name: &str, arg| {
        Type::Name(TypeName {
            namespace: ns.into(),
            name: name.into(),
            generics: vec![arg],
        })
    };
    let notice = |arg| closed("Tests.Callbacks", "Notice`1", arg);
    let notices = Type::Array(Box::new(notice(Type::String)));
    let hosts = Type::Array(Box::new(Type::named("Tests.Callbacks", "IHost")));
    let boxed = closed("Windows.Foundation", "IReference`1", Type::I32);
    let optional = closed("Windows.Foundation", "IReference`1", Type::U32);
    let optionals = Type::Array(Box::new(optional.clone()));
    let holder = Type::named("Tests.Callbacks", "OptionalHolder");
    file.TypeDef(
        "Tests.Callbacks",
        "OptionalHolder",
        writer::TypeDefOrRef::TypeRef(value_type),
        TypeAttributes::Public
            | TypeAttributes::Sealed
            | TypeAttributes::WindowsRuntime
            | TypeAttributes::SequentialLayout,
    );
    file.Field("Number", &optional, FieldAttributes::Public);
    let cell = Type::named("Tests.Callbacks", "Cell");
    let cells = Type::Array(Box::new(cell.clone()));
    let nested = Type::named("Tests.Callbacks", "NestedCell");
    let ticket = Type::named("Tests.Callbacks", "Ticket");
    let leaf = closed(
        "Windows.Foundation",
        "IReference`1",
        Type::named("Tests.Callbacks", "Leaf"),
    );
    let envelope = Type::named("Tests.Callbacks", "Envelope");
    let job = closed(
        "Windows.Foundation",
        "IAsyncOperation`1",
        Type::named("Windows.Storage", "StorageFile"),
    );
    for (name, fields) in [
        (
            "Cell",
            vec![
                ("Peer", Type::Object),
                ("Count", optional.clone()),
                ("Label", Type::String),
            ],
        ),
        (
            "NestedCell",
            vec![("Cell", cell.clone()), ("Count", optional.clone())],
        ),
        ("Ticket", vec![("Job", job), ("Stamp", Type::U32)]),
        ("Leaf", vec![("Peer", Type::Object)]),
        (
            "Envelope",
            vec![("Value", leaf.clone()), ("Check", optional.clone())],
        ),
    ] {
        file.TypeDef(
            "Tests.Callbacks",
            name,
            writer::TypeDefOrRef::TypeRef(value_type),
            TypeAttributes::Public
                | TypeAttributes::Sealed
                | TypeAttributes::WindowsRuntime
                | TypeAttributes::SequentialLayout,
        );
        for (field, typ) in fields {
            file.Field(field, &typ, FieldAttributes::Public);
        }
    }
    let boxed_args = vec![
        ("value", boxed.clone(), ParamAttributes::In),
        ("values", Type::Array(Box::new(boxed)), ParamAttributes::In),
    ];
    for (name, id, return_type, parameters) in [
        ("OptionalFactory", 0x5d516910, optional.clone(), vec![]),
        ("OptionalBatch", 0x5d516911, optionals.clone(), vec![]),
        ("HolderFactory", 0x5d516912, holder.clone(), vec![]),
        (
            "Visit",
            0x5d516909,
            Type::I32,
            vec![(
                "peer",
                Type::named("Tests.Callbacks", "sameWinrtObject"),
                ParamAttributes::In,
            )],
        ),
        (
            "ValueHandler",
            0x5d5168f1,
            Type::I32,
            vec![
                ("first", Type::I32, ParamAttributes::In),
                ("text", Type::String, ParamAttributes::Out),
                ("second", Type::I32, ParamAttributes::In),
                ("third", Type::I32, ParamAttributes::In),
            ],
        ),
        (
            "ArrayHandler",
            0x5d5168f2,
            Type::Bool,
            vec![
                (
                    "values",
                    Type::Array(Box::new(Type::I32)),
                    ParamAttributes::In,
                ),
                (
                    "filled",
                    Type::Array(Box::new(Type::I32)),
                    ParamAttributes::Out,
                ),
                (
                    "received",
                    Type::ArrayRef(Box::new(Type::I32)),
                    ParamAttributes::Out,
                ),
            ],
        ),
        (
            "VoidBytes",
            0x5d5168f4,
            Type::Void,
            vec![("data", Type::Array(Box::new(Type::U8)), ParamAttributes::In)],
        ),
        (
            "VoidNested",
            0x5d5168f5,
            Type::Void,
            vec![(
                "inner",
                Type::named("Tests.Callbacks", "ValueHandler"),
                ParamAttributes::In,
            )],
        ),
        (
            "Notice`1",
            0x5d5168f9,
            Type::Void,
            vec![("value", Type::Generic(0), ParamAttributes::In)],
        ),
        (
            "VoidBatch",
            0x5d5168fa,
            Type::Void,
            vec![("handlers", notices.clone(), ParamAttributes::In)],
        ),
        (
            "ExchangeNotices",
            0x5d516901,
            notices.clone(),
            vec![
                ("input", notices.clone(), ParamAttributes::In),
                ("filled", notices, ParamAttributes::Out),
            ],
        ),
        (
            "Units",
            0x5d5168fd,
            Type::I32,
            vec![
                ("character", notice(Type::Char), ParamAttributes::In),
                ("integer", notice(Type::U16), ParamAttributes::In),
            ],
        ),
        (
            "EchoHosts",
            0x5d5168fe,
            hosts.clone(),
            vec![("values", hosts, ParamAttributes::In)],
        ),
        ("BoxedNotice", 0x5d5168ff, Type::Void, boxed_args.clone()),
        (
            "ObjectNotice",
            0x5d51690b,
            Type::Void,
            vec![
                ("item", Type::Object, ParamAttributes::In),
                (
                    "items",
                    Type::Array(Box::new(Type::Object)),
                    ParamAttributes::In,
                ),
            ],
        ),
        ("BoxedCheck", 0x5d516900, Type::Bool, boxed_args),
        (
            "ReadBatch",
            0x5d5168fb,
            Type::Array(Box::new(Type::named("Tests.Callbacks", "ValueHandler"))),
            vec![
                (
                    "data",
                    Type::ArrayRef(Box::new(Type::U8)),
                    ParamAttributes::Out,
                ),
                (
                    "source",
                    Type::named("Tests.Callbacks", "IHost"),
                    ParamAttributes::Out,
                ),
            ],
        ),
        (
            "ThenOutput",
            0x5d5168fc,
            Type::Bool,
            vec![
                (
                    "input",
                    Type::named("Tests.Callbacks", "ValueHandler"),
                    ParamAttributes::In,
                ),
                (
                    "then",
                    Type::named("Tests.Callbacks", "ValueHandler"),
                    ParamAttributes::Out,
                ),
                ("then_", Type::I32, ParamAttributes::Out),
            ],
        ),
        (
            "PairHandler",
            0x5d5168f6,
            Type::Void,
            vec![(
                "pair",
                Type::named("Tests.Callbacks", "Pair"),
                ParamAttributes::In,
            )],
        ),
        (
            "ViewFactory",
            0x5d5168f7,
            Type::Name(TypeName {
                namespace: "Windows.Foundation.Collections".into(),
                name: "IVectorView`1".into(),
                generics: vec![Type::String],
            }),
            vec![],
        ),
        (
            "ViewConsumer",
            0x5d5168f8,
            Type::I32,
            vec![(
                "inner",
                Type::named("Tests.Callbacks", "ViewFactory"),
                ParamAttributes::In,
            )],
        ),
        (
            "ViewItems",
            0x5d516902,
            Type::I32,
            vec![(
                "views",
                Type::Array(Box::new(closed(
                    "Windows.Foundation.Collections",
                    "IVectorView`1",
                    Type::Object,
                ))),
                ParamAttributes::In,
            )],
        ),
        (
            "HolderItems",
            0x5d516903,
            Type::I32,
            vec![(
                "holders",
                Type::Array(Box::new(Type::named("Tests.Callbacks", "ViewHolder"))),
                ParamAttributes::In,
            )],
        ),
        (
            "EchoHolder",
            0x5d516905,
            Type::named("Tests.Callbacks", "ViewHolder"),
            vec![(
                "input",
                Type::named("Tests.Callbacks", "ViewHolder"),
                ParamAttributes::In,
            )],
        ),
        (
            "ObjectViewFactory",
            0x5d516906,
            closed(
                "Windows.Foundation.Collections",
                "IVectorView`1",
                Type::Object,
            ),
            vec![],
        ),
        (
            "TwoViews",
            0x5d516907,
            Type::I32,
            vec![
                (
                    "first",
                    closed(
                        "Windows.Foundation.Collections",
                        "IVectorView`1",
                        Type::Object,
                    ),
                    ParamAttributes::In,
                ),
                (
                    "second",
                    closed(
                        "Windows.Foundation.Collections",
                        "IVectorView`1",
                        Type::Object,
                    ),
                    ParamAttributes::In,
                ),
            ],
        ),
        (
            "EchoDeferral",
            0x5d516904,
            Type::named("Windows.Foundation", "Deferral"),
            vec![(
                "input",
                Type::named("Windows.Foundation", "Deferral"),
                ParamAttributes::In,
            )],
        ),
        (
            "VoidDelegateHolder",
            0x5d516908,
            Type::Void,
            vec![(
                "holder",
                Type::named("Tests.Callbacks", "DelegateHolder"),
                ParamAttributes::In,
            )],
        ),
    ] {
        let definition = file.TypeDef(
            "Tests.Callbacks",
            name,
            writer::TypeDefOrRef::TypeRef(base),
            TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
        );
        if name == "Notice`1" {
            file.GenericParam(
                "T",
                writer::TypeOrMethodDef::TypeDef(definition),
                0,
                GenericParamAttributes::default(),
            );
        }
        let mut values = vec![Value::U32(id), Value::U16(2), Value::U16(3)];
        values.extend((4..12).map(Value::U8));
        guid(&mut file, definition, values);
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
                return_type,
                types: parameters.iter().map(|(_, typ, _)| typ.clone()).collect(),
            },
            MethodAttributes::Public | MethodAttributes::Virtual | MethodAttributes::NewSlot,
            MethodImplAttributes::default(),
        );
        for (index, (name, _, direction)) in parameters.into_iter().enumerate() {
            file.Param(name, (index + 1) as u16, direction);
        }
    }
    let flagged = vec![
        ("stamp", Type::U32, ParamAttributes::Out),
        (
            "items",
            Type::Array(Box::new(Type::I32)),
            ParamAttributes::Out,
        ),
        ("seq", Type::I32, ParamAttributes::In),
    ];
    let order_methods = vec![
        (
            "Mixed",
            Type::Bool,
            vec![
                ("label", Type::String, ParamAttributes::Out),
                ("seq", Type::I32, ParamAttributes::In),
                (
                    "items",
                    Type::ArrayRef(Box::new(Type::I32)),
                    ParamAttributes::Out,
                ),
                (
                    "values",
                    Type::Array(Box::new(Type::I32)),
                    ParamAttributes::In,
                ),
            ],
        ),
        (
            "Fill",
            Type::U32,
            vec![
                ("stamp", Type::I32, ParamAttributes::Out),
                (
                    "items",
                    Type::Array(Box::new(Type::I32)),
                    ParamAttributes::Out,
                ),
                ("seq", Type::I32, ParamAttributes::In),
            ],
        ),
        ("Flagged", Type::Void, flagged.clone()),
        (
            "Trailing",
            Type::Void,
            vec![
                (
                    "items",
                    Type::Array(Box::new(Type::I32)),
                    ParamAttributes::Out,
                ),
                ("seq", Type::I32, ParamAttributes::In),
                ("stamp", Type::U32, ParamAttributes::Out),
            ],
        ),
        (
            "GetSnapshotAsBytes",
            Type::Void,
            vec![
                (
                    "buffer",
                    Type::Array(Box::new(Type::U8)),
                    ParamAttributes::Out,
                ),
                ("bytesWritten", Type::U32, ParamAttributes::Out),
            ],
        ),
        (
            "Actual",
            Type::U32,
            vec![
                (
                    "items",
                    Type::Array(Box::new(Type::Object)),
                    ParamAttributes::Out,
                ),
                ("seq", Type::I32, ParamAttributes::In),
            ],
        ),
    ];
    for (interface, id, methods) in [
        ("IOrder", 0x2e14cba1, order_methods),
        ("IChild", 0x2e14cba4, vec![("get_Code", Type::I32, vec![])]),
        (
            "IOnly",
            0x2e14cba5,
            vec![("get_Impl", Type::named("Tests.Callbacks", "impl"), vec![])],
        ),
        (
            "IBoth",
            0x2e14cba6,
            vec![
                ("get_Impl", Type::named("Tests.Callbacks", "impl"), vec![]),
                (
                    "ReadOptional",
                    optional.clone(),
                    vec![("impl", Type::U32, ParamAttributes::In)],
                ),
                (
                    "ReadChild",
                    Type::named("Tests.Callbacks", "impl"),
                    vec![("input", optional.clone(), ParamAttributes::In)],
                ),
            ],
        ),
        (
            "IRead",
            0x2e14cba3,
            vec![
                (
                    "ReadOptional",
                    optional.clone(),
                    vec![("impl", Type::U32, ParamAttributes::In)],
                ),
                (
                    "Measure",
                    Type::U32,
                    vec![("Impl", Type::Array(Box::new(Type::U8)), ParamAttributes::In)],
                ),
                (
                    "Count",
                    Type::U32,
                    vec![(
                        "withOwnedInputs",
                        Type::Array(Box::new(Type::U8)),
                        ParamAttributes::In,
                    )],
                ),
            ],
        ),
        (
            "ILeading",
            0x2e14cba2,
            vec![("Flagged", Type::Void, flagged)],
        ),
    ] {
        let definition = file.TypeDef(
            "Tests.Callbacks",
            interface,
            writer::TypeDefOrRef::default(),
            TypeAttributes::Public
                | TypeAttributes::Interface
                | TypeAttributes::Abstract
                | TypeAttributes::WindowsRuntime,
        );
        let mut values = vec![Value::U32(id), Value::U16(2), Value::U16(3)];
        values.extend((4..12).map(Value::U8));
        guid(&mut file, definition, values);
        for (name, return_type, params) in methods {
            file.MethodDef(
                name,
                &Signature {
                    flags: MethodCallAttributes::HASTHIS,
                    return_type,
                    types: params.iter().map(|(_, typ, _)| typ.clone()).collect(),
                },
                MethodAttributes::Public
                    | MethodAttributes::Virtual
                    | MethodAttributes::Abstract
                    | MethodAttributes::NewSlot,
                MethodImplAttributes::default(),
            );
            for (index, (name, _, direction)) in params.into_iter().enumerate() {
                file.Param(name, (index + 1) as u16, direction);
            }
        }
    }
    let object = file.TypeRef("System", "Object");
    for (name, interface) in [("impl", "IChild"), ("Only", "IOnly"), ("Both", "IBoth")] {
        let class = file.TypeDef(
            "Tests.Callbacks",
            name,
            writer::TypeDefOrRef::TypeRef(object),
            TypeAttributes::Public | TypeAttributes::WindowsRuntime | TypeAttributes::Sealed,
        );
        let default = file.InterfaceImpl(class, &Type::named("Tests.Callbacks", interface));
        super::javascript_wave6_ergonomics::add_default_attr(
            &mut file,
            writer::HasAttribute::InterfaceImpl(default),
        );
    }
    let outputs = file.TypeDef(
        "Tests.Callbacks",
        "IOutputs",
        writer::TypeDefOrRef::default(),
        TypeAttributes::Public
            | TypeAttributes::Interface
            | TypeAttributes::Abstract
            | TypeAttributes::WindowsRuntime,
    );
    let mut values = vec![Value::U32(0x5d516913), Value::U16(2), Value::U16(3)];
    values.extend((4..12).map(Value::U8));
    guid(&mut file, outputs, values);
    for (name, return_type, params) in [
        ("Batch", optionals.clone(), vec![]),
        ("Holder", holder, vec![]),
        ("Pair", Type::Object, vec![("number", optional.clone())]),
        ("Fill", Type::Void, vec![("items", optionals)]),
        (
            "Receive",
            Type::Void,
            vec![("items", Type::ArrayRef(Box::new(optional.clone())))],
        ),
        ("ReadCell", cell.clone(), vec![]),
        ("ReadNested", nested, vec![]),
        ("ReadCells", cells, vec![]),
        ("ReadTicket", ticket, vec![]),
        ("ReadEnvelope", envelope, vec![]),
        (
            "ReadOptionalPair",
            optional.clone(),
            vec![("first", leaf.clone())],
        ),
        (
            "ReadOptionalBatch",
            optional,
            vec![("items", Type::ArrayRef(Box::new(leaf.clone())))],
        ),
        ("ReadLeaf", leaf.clone(), vec![]),
        ("ReadLeaves", Type::Array(Box::new(leaf)), vec![]),
        ("ReadPair", cell.clone(), vec![("first", cell.clone())]),
        (
            "ReadBatch",
            cell.clone(),
            vec![("items", Type::ArrayRef(Box::new(cell.clone())))],
        ),
        ("ReadMixed", cell.clone(), vec![("first", Type::Object)]),
        (
            "ReadOptionalCell",
            closed("Windows.Foundation", "IReference`1", cell),
            vec![],
        ),
    ] {
        file.MethodDef(
            name,
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type,
                types: params.iter().map(|(_, typ)| typ.clone()).collect(),
            },
            MethodAttributes::Public
                | MethodAttributes::Virtual
                | MethodAttributes::Abstract
                | MethodAttributes::NewSlot,
            MethodImplAttributes::default(),
        );
        for (index, (name, _)) in params.into_iter().enumerate() {
            file.Param(name, (index + 1) as u16, ParamAttributes::Out);
        }
    }
    let peer = file.TypeDef(
        "Tests.Callbacks",
        "sameWinrtObject",
        writer::TypeDefOrRef::default(),
        TypeAttributes::Public
            | TypeAttributes::Interface
            | TypeAttributes::Abstract
            | TypeAttributes::WindowsRuntime,
    );
    let mut values = vec![Value::U32(0x5d51690a), Value::U16(2), Value::U16(3)];
    values.extend((4..12).map(Value::U8));
    guid(&mut file, peer, values);
    file.MethodDef(
        "Read",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::I32,
            types: vec![],
        },
        MethodAttributes::Public
            | MethodAttributes::Virtual
            | MethodAttributes::Abstract
            | MethodAttributes::NewSlot,
        MethodImplAttributes::default(),
    );
    let host = file.TypeDef(
        "Tests.Callbacks",
        "IHost",
        writer::TypeDefOrRef::default(),
        TypeAttributes::Public
            | TypeAttributes::Interface
            | TypeAttributes::Abstract
            | TypeAttributes::WindowsRuntime,
    );
    let mut values = vec![Value::U32(0x5d5168f3), Value::U16(2), Value::U16(3)];
    values.extend((4..12).map(Value::U8));
    guid(&mut file, host, values);
    for (name, return_type, argument) in [
        (
            "UseValue",
            Type::I32,
            Some(Type::named("Tests.Callbacks", "ValueHandler")),
        ),
        (
            "GetValue",
            Type::named("Tests.Callbacks", "ValueHandler"),
            None,
        ),
        (
            "UseArrays",
            Type::Bool,
            Some(Type::named("Tests.Callbacks", "ArrayHandler")),
        ),
        (
            "UseBytes",
            Type::Void,
            Some(Type::named("Tests.Callbacks", "VoidBytes")),
        ),
        (
            "UseNested",
            Type::Void,
            Some(Type::named("Tests.Callbacks", "VoidNested")),
        ),
        (
            "UseBatch",
            Type::Void,
            Some(Type::named("Tests.Callbacks", "VoidBatch")),
        ),
        (
            "GetBatch",
            Type::Array(Box::new(Type::named("Tests.Callbacks", "ValueHandler"))),
            None,
        ),
    ] {
        file.MethodDef(
            name,
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type,
                types: argument.iter().cloned().collect(),
            },
            MethodAttributes::Public
                | MethodAttributes::Virtual
                | MethodAttributes::Abstract
                | MethodAttributes::NewSlot,
            MethodImplAttributes::default(),
        );
        if argument.is_some() {
            file.Param("handler", 1, ParamAttributes::In);
        }
    }
    file.into_stream()
}

#[test]
fn delegate_runtime_import_preserves_same_named_callback_type_in_cjs_and_esm() {
    let runtime = std::env::var_os("DYNWINRT_TEST_JS_RUNTIME")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo().join("bindings").join("js"));
    if !runtime.join("dist/winrt.js").is_file() {
        assert!(
            std::env::var("DYNWINRT_REQUIRE_JS_RUNTIME").as_deref() != Ok("1"),
            "DYNWINRT_REQUIRE_JS_RUNTIME=1 requires a built JS runtime at {}",
            runtime.display()
        );
        eprintln!("Skipping native JS delegate checks: matching production binding is not built");
        return;
    }
    let fixture = Fixture::new();
    let metadata = fixture.0.join("Signatures.winmd");
    fs::write(&metadata, full_signature_fixture()).unwrap();
    let node = std::env::var_os("DYNWINRT_TEST_NODE").unwrap_or_else(|| "node".into());
    for format in ["cjs", "esm"] {
        let output = fixture.0.join(format);
        let result = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
            .args(["generate", "--winmd"])
            .arg(&metadata)
            .args([
                "--class-name",
                "Tests.Callbacks.Visit,Tests.Callbacks.sameWinrtObject",
                "--module-format",
                format,
                "--output",
            ])
            .arg(&output)
            .output()
            .unwrap();
        assert!(result.status.success(), "{}", diagnostics(&result));
        let script = r#"
import assert from 'node:assert/strict';
import { mkdirSync, symlinkSync } from 'node:fs';
import { createRequire } from 'node:module';
mkdirSync('node_modules/@microsoft', { recursive: true });
symlinkSync(process.argv[2], 'node_modules/@microsoft/dynwinrt', 'junction');
const require = createRequire(import.meta.url);
const g = process.argv[1] === 'esm' ? await import('./index.js') : require('./index.js');
const owner = g.sameWinrtObject.implement({ read: () => 42 });
let callbacks = 0;
const raw = g.VisitCreate(peer => {
    callbacks++;
    assert.ok(peer instanceof g.sameWinrtObject);
    try { return peer.read(); } finally { g.releaseProjected(peer); }
});
const visit = g.VisitFromValue(raw);
try {
    assert.equal(visit(owner.value), 42);
    assert.equal(callbacks, 1);
    raw.release();
    assert.throws(() => g.VisitCreate(raw), /released/);
    assert.throws(() => g.VisitFromValue(raw), /released/);
} finally {
    g.releaseProjected(visit);
    raw.release();
    owner.dispose();
    owner.release();
}
console.log(JSON.stringify({ callbacks }));
"#;
        bounded_native(
            Command::new(&node)
                .current_dir(&output)
                .args(["--input-type=module", "-e", script, format])
                .arg(&runtime),
        );
    }
}

#[test]
fn leading_only_fill_rejects_stale_native_bindings() {
    let Some(sdk) = windows_winmd() else { return };
    let fixture = Fixture::new();
    let metadata = fixture.0.join("Leading.winmd");
    fs::write(&metadata, full_signature_fixture()).unwrap();
    let runtime = std::env::var_os("DYNWINRT_TEST_JS_RUNTIME")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo().join("bindings/js"));
    for language in ["js", "py"] {
        let output = fixture.0.join(language);
        let result = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
            .args(["generate", "--winmd"])
            .arg(format!("{};{}", metadata.display(), sdk.display()))
            .args([
                "--class-name",
                "Tests.Callbacks.ILeading",
                "--lang",
                language,
                "--output",
            ])
            .arg(&output)
            .output()
            .unwrap();
        assert!(result.status.success(), "{}", diagnostics(&result));
        if language == "js" {
            assert!(
                fs::read_to_string(output.join("lifetime.js"))
                    .unwrap()
                    .contains("\"uncounted-fill\"")
            );
            if !runtime.join("dist/winrt.js").is_file() {
                assert_ne!(
                    std::env::var("DYNWINRT_REQUIRE_JS_RUNTIME").as_deref(),
                    Ok("1")
                );
                continue;
            }
            js_runtime_package(&fixture.0, &runtime);
            let child = Command::new("node").current_dir(&fixture.0).args(["-e", r#"
const assert = require('node:assert/strict');
const runtime = require('@microsoft/dynwinrt');
class Stale extends runtime.DynWinRtMethodSig {}
Object.defineProperty(Stale.prototype, 'withoutFillCount', { value: undefined });
require.cache[require.resolve('@microsoft/dynwinrt')].exports = { ...runtime, DynWinRtMethodSig: Stale };
assert.throws(() => require('./js/index.js').ILeading, /lacks DynWinRtMethodSig.prototype.withoutFillCount/);
"#]).output().unwrap();
            assert!(child.status.success(), "{}", diagnostics(&child));
        } else if has_python_delegate_runtime() {
            let child = Command::new(python())
                .env("PYTHONPATH", output.join("src"))
                .args([
                    "-B",
                    "-c",
                    r#"
import dynwinrt
from importlib import reload
del dynwinrt.DynWinRTMethodSig.without_fill_count
reload(dynwinrt._contract)
reload(dynwinrt)
try:
    from py.tests.callbacks import ILeading
except RuntimeError as error:
    assert "uncounted-fill" in str(error), error
else:
    raise AssertionError("leading stamp accepted a stale wheel")
"#,
                ])
                .output()
                .unwrap();
            assert!(child.status.success(), "{}", diagnostics(&child));
        }
    }
}

#[test]
fn python_forward_order_round_trips_through_generated_implementation() {
    let Some(sdk) = windows_winmd() else { return };
    let fixture = Fixture::new();
    let metadata = fixture.0.join("Order.winmd");
    fs::write(&metadata, full_signature_fixture()).unwrap();
    let output = fixture.0.join("generated");
    let result = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(format!("{};{}", metadata.display(), sdk.display()))
        .args([
            "--class-name",
            "Tests.Callbacks.IOrder,Windows.Foundation.IStringable,Windows.Networking.XboxLive.XboxLiveDeviceAddress",
            "--lang",
            "py",
            "--output",
        ])
        .arg(&output)
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", diagnostics(&result));
    let consumer = fixture.0.join("consumer.py");
    fs::write(
        &consumer,
        r#"# pyright: strict, reportUnnecessaryTypeIgnoreComment=true
from typing import assert_type
from dynwinrt import DynWinRTMethodSig
from generated.tests.callbacks import IOrder

def consume(view: IOrder) -> None:
    assert_type(DynWinRTMethodSig().without_fill_count(), DynWinRTMethodSig)
    DynWinRTMethodSig().without_fill_count(1)  # type: ignore[call-arg]
    assert_type(view.mixed(-17, [3, 5]), tuple[str, list[int], bool])
    assert_type(view.fill([0, 0, 0], 41), tuple[int, list[int]])
    assert_type(view.flagged([0, 0, 0], 1), tuple[int, list[int]])
    assert_type(view.trailing([0, 0, 0], 1), tuple[list[int], int])
    view.fill(41, [0, 0, 0])  # type: ignore[arg-type]
"#,
    )
    .unwrap();
    if common::resolve_mypy().is_some() {
        let paths = std::env::split_paths(&common::python_fixture_mypy_path(&fixture.0, true))
            .collect::<Vec<_>>();
        let checked = mypy_consumer(&fixture, &paths);
        assert!(checked.status.success(), "{}", diagnostics(&checked));
    }
    if let Some(pyright) = common::resolve_pyright() {
        common::python_fixture_pyright_config_with_runtime(&fixture.0, true);
        let checked = Command::new(pyright)
            .current_dir(&fixture.0)
            .arg(&consumer)
            .output()
            .unwrap();
        assert!(checked.status.success(), "{}", diagnostics(&checked));
    }
    if has_python_delegate_runtime() {
        for mode in ["0", "1"] {
            let child = Command::new(python())
                .env("PYTHONPATH", output.join("src"))
                .args([
                    "-B",
                    "-c",
                    r#"
import sys
from dynwinrt import (RoApartment, projected_lifetime_scope, release_projected,
    DynWinRTType as T, DynWinRTMethodSig as Sig, DynWinRTValue as V, DynWinRTArray, WinGUID,
    DynWinRTImplementation, DynWinRTInterfacePlan, DynWinRTImplementationMethod)
from generated.tests.callbacks import IOrder
from generated.windows.foundation import IStringable
from generated.windows.networking.xbox_live import XboxLiveDeviceAddress

snapshot = b'ABC' + bytes(5)

def snapshot_host():
    address = T.interface(WinGUID.parse('f5bbd279-3c86-4b57-a31a-b9462408fd01'))
    device = T.runtime_class('Windows.Networking.XboxLive.XboxLiveDeviceAddress', address)
    token = T.struct_type('Windows.Foundation.EventRegistrationToken', [T.i64_type()])
    event = T.parameterized(WinGUID.parse('9de1c534-6ae1-11e0-84e1-18a905bcc53f'), [device, T.object()])
    access = T.enum_type('Windows.Networking.XboxLive.XboxLiveNetworkAccessKind', ['Open', 'Moderate', 'Strict'], [0, 1, 2])
    methods = [
        ('add_SnapshotChanged', Sig().add_in(event).add_out(token)),
        ('remove_SnapshotChanged', Sig().add_in(token)),
        ('GetSnapshotAsBase64', Sig().add_out(T.hstring())),
        ('GetSnapshotAsBuffer', Sig().add_out(T.interface(WinGUID.parse('905a0fe0-bc53-11df-8c49-001e4fc686da')))),
        ('GetSnapshotAsBytes', Sig().add_out_fill(T.array_type(T.u8_type())).add_out(T.u32_type())),
        ('Compare', Sig().add_in(device).add_out(T.i32_type())),
        ('get_IsValid', Sig().add_out(T.bool_type())),
        ('get_IsLocal', Sig().add_out(T.bool_type())),
        ('get_NetworkAccessKind', Sig().add_out(access)),
    ]
    plan = DynWinRTInterfacePlan.create('Windows.Networking.XboxLive.IXboxLiveDeviceAddress', address,
        [DynWinRTImplementationMethod(name, slot, sig) for slot, (name, sig) in enumerate(methods, 6)])
    def dispatch(index, slot, args):
        assert slot == 10 and args[0].to_u32() == 8
        return [DynWinRTArray.from_bytes(snapshot).to_value(), V.from_u32(written)]
    return DynWinRTImplementation.create([plan], dispatch)

class Text:
    def to_string(self):
        return "item"

class Handlers:
    def mixed(self, seq, values):
        assert (seq, values) == (-17, [3, 5])
        return {"label": "first", "items": [5, 3], "result": True}

    def fill(self, items_capacity, seq):
        assert (items_capacity, seq) == (3, 41)
        return {"stamp": 79, "items": [41, 42, 99], "result": 2}

    def flagged(self, items_capacity, seq):
        assert items_capacity == 3
        return {"stamp": seq, "items": [7, 8, 9]}

    trailing = flagged

    def get_snapshot_as_bytes(self, buffer_capacity):
        assert buffer_capacity == 8
        return {"buffer": snapshot, "bytes_written": written}

    def actual(self, items_capacity, seq):
        assert items_capacity == 3
        return {"items": inputs, "result": seq}

with RoApartment(int(sys.argv[1])), projected_lifetime_scope():
    with IOrder.implement(Handlers()) as owner:
        view = owner.value
        raw = view._obj
        host = snapshot_host()
        sdk = XboxLiveDeviceAddress._from_native(host.to_value())
        try:
            for written in (3, 0):
                assert sdk.get_snapshot_as_bytes(bytes(8)) == (snapshot[:written], written)
                assert view.get_snapshot_as_bytes(bytes(8)) == (snapshot, written)
        finally:
            release_projected(sdk)
            host.release()
        assert host.is_closed
        assert view.mixed(-17, [3, 5]) == ("first", [5, 3], True)
        assert view.fill([0, 0, 0], 41) == (79, [41, 42])
        for count in (0, 1):
            assert view.flagged([0] * 3, count) == (count, [7, 8, 9])
            assert view.trailing([0] * 3, count) == ([7, 8, 9], count)
            children = [IStringable.implement(Text()) for _ in range(3)]
            inputs = [child.to_value() for child in children]
            try:
                visible = view.actual([None] * 3, count)
                assert len(visible) == count
                for i, item in enumerate(visible):
                    assert item.identity_raw() == inputs[i].identity_raw()
                    item.release()
            finally:
                for value in inputs:
                    value.release()
                for child in children:
                    child.release()
            assert [child.is_closed for child in children] == [True] * 3
    assert owner.is_closed and raw.is_released()
"#,
                    mode,
                ])
                .output()
                .unwrap();
            assert!(child.status.success(), "{}", diagnostics(&child));
        }
    } else {
        eprintln!(
            "Skipping native forward order checks: set DYNWINRT_TEST_PYTHON to the matching wheel"
        );
    }
}

#[test]
fn complete_delegate_contracts_round_trip_through_generated_native_callers() {
    let fixture = Fixture::new();
    let metadata = fixture.0.join("Signatures.winmd");
    fs::write(&metadata, full_signature_fixture()).unwrap();
    let host = meta::parse_public_interface(metadata.to_str().unwrap(), "Tests.Callbacks", "IHost")
        .unwrap()
        .unwrap();
    assert!(matches!(
        host.methods[0].params[0].typ,
        TypeMeta::Delegate { .. }
    ));
    let scripts = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures");
    for language in ["py", "js"] {
        let output = fixture.0.join(language).join("generated");
        let result = generate(
            &metadata,
            &output,
            "Tests.Callbacks",
            Some(
                "IHost,IOrder,ValueHandler,ArrayHandler,VoidBytes,VoidNested,ReadBatch,ThenOutput,Units,EchoHosts,ExchangeNotices,VoidDelegateHolder",
            ),
            language,
            false,
        );
        assert!(result.status.success(), "{}", diagnostics(&result));
        if language == "js" {
            let shim = fs::read_to_string(output.join("lifetime.js")).unwrap();
            assert!(
                shim.contains(
                    r#"["delegate-arrays","delegate-structs","delegates","implementations","uncounted-fill"]"#
                ),
                "{shim}"
            );
        }
        if language == "py" {
            let has_runtime = has_python_delegate_runtime();
            if has_runtime {
                bounded_native(
                    Command::new(python())
                        .arg("-B")
                        .arg(scripts.join("delegate_signatures_native.py"))
                        .arg(&output),
                );
            } else {
                eprintln!(
                    "Skipping native Python delegate signatures: set DYNWINRT_TEST_PYTHON to the matching wheel"
                );
            }
            let consumer = output.parent().unwrap().join("consumer.py");
            fs::write(&consumer, r#"
from dynwinrt import DynWinRTValue, release_projected
from generated.tests.callbacks import IHost, ValueHandlerCallable, ValueHandlerCreate, ValueHandlerFromValue, ArrayHandlerCreate, VoidBytesCreate, VoidNestedCreate, VoidBatchCreate, ReadBatchCreate, ReadBatchFromValue, EchoHostsCreate, EchoHostsFromValue

def on_bytes(data: bytes) -> str:
    return data.hex()

def on_nested(inner: DynWinRTValue | None) -> None:
    if inner is not None:
        inner.release()

def on_batch(items: list[DynWinRTValue | None]) -> None:
    for item in items:
        on_nested(item)

def forward_arrays(handle: DynWinRTValue, wrappers: list[IHost], raw: list[DynWinRTValue]) -> None:
    echo = EchoHostsFromValue(handle)
    assert echo is not None
    received: list[IHost | None] = echo(wrappers)
    echo(received)
    echo(raw)
    EchoHostsCreate(lambda _: wrappers).release()
    EchoHostsCreate(lambda _: raw).release()
    EchoHostsCreate(lambda _: received).release()

def consume(host: IHost, raw_host: DynWinRTValue) -> int:
    native = ValueHandlerCreate(lambda a, b, c: {"text": "sum", "result": a + b + c})
    callback = ValueHandlerFromValue(native)
    assert callback is not None
    result: int = callback(1, 2, 3)["result"]
    host.use_value(callback)
    release_projected(callback)
    received: ValueHandlerCallable | None = host.get_value()
    if received is not None:
        result += received(4, 5, 6)["result"]
        host.use_value(received)
        release_projected(received)
    for item in host.get_batch():
        if item is not None:
            result += item(1, 2, 3)["result"]
            release_projected(item)
    host.use_value(lambda a, b, c: {"text": "sum", "result": a + b + c})
    host.use_arrays(lambda values, capacity: {"filled": [0] * capacity, "received": values, "result": True})
    host.use_bytes(on_bytes)
    host.use_bytes(VoidBytesCreate(on_bytes))
    host.use_nested(on_nested)
    host.use_nested(VoidNestedCreate(on_nested))
    host.use_batch(on_batch)
    host.use_batch(VoidBatchCreate(on_batch))
    batch = ReadBatchCreate(lambda: {"data": b"ab", "source": raw_host, "result": [native, None]})
    read = ReadBatchFromValue(batch)
    assert read is not None
    fields = read()
    ReadBatchCreate(read).release()
    ReadBatchCreate(lambda: fields).release()
    data: list[int] = fields["data"]
    source: IHost | None = fields["source"]
    for inner in fields["result"]:
        if inner is not None:
            result += inner(1, 2, 3)["result"]
    batch.release()
    array = ArrayHandlerCreate(lambda values, capacity: {"filled": [0] * capacity, "received": values, "result": True})
    array.release()
    native.release()
    return result
"#).unwrap();
            if let Some(mypy_python) = common::resolve_mypy() {
                let checked = Command::new(&mypy_python)
                    .args(["-m", "mypy", "--strict"])
                    .arg("--cache-dir")
                    .arg(fixture.0.join("mypy-cache"))
                    .env(
                        "MYPYPATH",
                        common::python_fixture_mypy_path(output.parent().unwrap(), !has_runtime),
                    )
                    .arg(&consumer)
                    .output()
                    .unwrap();
                assert!(checked.status.success(), "{}", diagnostics(&checked));
            }
        } else {
            let runtime = std::env::var_os("DYNWINRT_TEST_JS_RUNTIME")
                .map(PathBuf::from)
                .unwrap_or_else(|| repo().join("bindings").join("js"));
            let has_built_runtime = runtime.join("dist").join("winrt.js").is_file();
            if has_built_runtime {
                js_runtime_package(&fixture.0, &runtime);
                let node = std::env::var_os("DYNWINRT_TEST_NODE").unwrap_or_else(|| "node".into());
                bounded_native(
                    Command::new(&node)
                        .arg("--expose-gc")
                        .arg("--unhandled-rejections=strict")
                        .arg(scripts.join("delegate_signatures_native.mjs"))
                        .arg(&runtime)
                        .arg(&output),
                );
                // A referenced notification keeps Node alive. No forced GC or
                // process.exit(): a leaked call-local reference times out this child.
                bounded_native(
                    Command::new(node)
                        .arg(scripts.join("delegate_array_handoff.mjs"))
                        .arg(&runtime)
                        .arg(&output),
                );
            } else {
                eprintln!(
                    "Skipping native JS delegate signatures: production binding is not built"
                );
                support::write_winrt_runtime_stub(&fixture.0);
            }
            let consumer = output.parent().unwrap().join("consumer.ts");
            fs::write(&consumer, r#"
import { DynWinRtMethodSig, DynWinRtValue } from '@microsoft/dynwinrt';
import { IHost, IHostHandlers, ValueHandlerCallable, ValueHandlerCreate, ValueHandlerFromValue, ArrayHandlerCreate, VoidBytesCallable, VoidBytesCreate, VoidBytesFromValue, VoidBatchCreate, ReadBatchCreate, ReadBatchFromValue, ThenOutputCreate, ThenOutputFromValue, VoidDelegateHolderCreate, releaseProjected } from './generated/index.js';
const uncounted: DynWinRtMethodSig = new DynWinRtMethodSig().withoutFillCount();
// @ts-expect-error The count policy is not an output index.
uncounted.withoutFillCount(1);
declare const host: IHost;
declare const order: import('./generated/index.js').IOrder;
const mixed: [string, number[], boolean] = order.mixed(-17, [3, 5]);
const filled: [number, number[]] = order.fill([0, 0, 0], 41);
const flagged: [number, number[]] = order.flagged([0, 0, 0], 1);
const trailing: [number[], number] = order.trailing([0, 0, 0], 1);
// @ts-expect-error The capacity buffer precedes the scalar input.
order.fill(41, [0, 0, 0]);
declare const rawHost: DynWinRtValue;
const native = ValueHandlerCreate((a, b, c) => ({ text: 'sum', result: a + b + c }));
const callback = ValueHandlerFromValue(native)!;
const result: number = callback(1, 2, 3).result;
releaseProjected(callback);
host.useValue(native);
const received: ValueHandlerCallable | null = host.getValue();
if (received !== null) {
    const direct: number = received(4, 5, 6).result;
    void direct;
    host.useValue(received);
    releaseProjected(received);
}
for (const item of host.getBatch()) {
    if (item !== null) {
        item(1, 2, 3);
        releaseProjected(item);
    }
}
VoidDelegateHolderCreate(({ handler }) => {
    handler?.(1, 2, 3);
}).release();
host.useValue((a, b, c) => ({ text: 'sum', result: a + b + c }));
host.useArrays((values, capacity) => ({ filled: Array<number>(capacity).fill(0), received: values, result: true }));
host.useBytes(data => data.readUInt8(0));
const voidBytesRaw = VoidBytesCreate(data => { const buffer: Buffer = data; buffer.readUInt8(0); });
const voidBytesCallable: VoidBytesCallable = VoidBytesFromValue(voidBytesRaw)!;
host.useBytes(voidBytesCallable);
VoidBytesCreate(voidBytesCallable).release();
releaseProjected(voidBytesCallable);
voidBytesRaw.release();
// @ts-expect-error A ValueHandlerCallable must not be accepted as a VoidBytes delegate.
host.useBytes(callback);
// @ts-expect-error A ValueHandlerCallable must not be accepted by VoidBytesCreate.
VoidBytesCreate(callback);
// @ts-expect-error A plain unbranded { _obj } object must not satisfy Omit<Callable, never>.
host.useBytes({ _obj: rawHost });
// @ts-expect-error A plain unbranded { _obj } object must not satisfy ValueHandlerCreate.
ValueHandlerCreate({ _obj: rawHost });
declare const reverseValue: NonNullable<Parameters<IHostHandlers['useValue']>[0]>;
declare const reverseBytes: NonNullable<Parameters<IHostHandlers['useBytes']>[0]>;
// @ts-expect-error Unbranded reverse-interface delegate view rejected by host.useBytes.
host.useBytes(reverseValue);
// @ts-expect-error Unbranded reverse-interface delegate view rejected by VoidBytesCreate.
VoidBytesCreate(reverseValue);
// @ts-expect-error Unbranded reverse-interface delegate view rejected by host.useValue.
host.useValue(reverseBytes);
declare class OverloadedDelegateCtor {
    constructor(handler: import('./generated/tests/callbacks/VoidBytes.js').VoidBytes | Omit<VoidBytesCallable, never>);
    constructor(count: number);
}
new OverloadedDelegateCtor(data => { const buffer: Buffer = data; buffer.readUInt8(0); });
new OverloadedDelegateCtor(voidBytesCallable);
new OverloadedDelegateCtor(42);
// @ts-expect-error Raw DynWinRtValue must not match overloaded delegate constructor.
new OverloadedDelegateCtor(rawHost);
// @ts-expect-error Unbranded { _obj } object must not match overloaded delegate constructor.
new OverloadedDelegateCtor({ _obj: rawHost });
// @ts-expect-error Wrong branded delegate must not match overloaded delegate constructor.
new OverloadedDelegateCtor(callback);
// @ts-expect-error Unbranded reverse-interface callable must not match overloaded delegate constructor.
new OverloadedDelegateCtor(reverseValue);
VoidBatchCreate(items => {
    // @ts-expect-error Null elements are delivered as null, not as native handles.
    const nonNull: DynWinRtValue[] = items;
    for (const item of items) item?.isNull();
}).release();
const batch = ReadBatchCreate(() => ({ data: new Uint8Array([1]), source: rawHost, result: [native, null] }));
const fields = ReadBatchFromValue(batch)!();
const data: number[] = fields.data;
const source: IHost | null = fields.source;
for (const inner of fields.result) inner?.(1, 2, 3);
const thenOutput = ThenOutputCreate(input => ({then__: input, then_: 5, result: true}));
const named = ThenOutputFromValue(thenOutput)!(native);
named.then__?.(1, 2, 3);
const scalarThen: number = named.then_;
// @ts-expect-error A named result must not promise a callable `then` property.
named.then;
ArrayHandlerCreate((values, capacity) => ({ filled: Array<number>(capacity).fill(0), received: values, result: true })).release();
// @ts-expect-error The native result requires a named text output and an integer return.
ValueHandlerCreate(() => false);
void [result, data, source, scalarThen];
"#).unwrap();
            check_typescript(&runtime, &fixture.0, has_built_runtime);
        }
    }
}

fn check_typescript(runtime: &Path, dir: &Path, has_built_runtime: bool) {
    let Some(tsc) = support::resolve_tsc() else {
        return;
    };
    let mut options = support::StrictTscOptions::default();
    if has_built_runtime {
        support::configure_node_types(&mut options, dir, runtime);
    }
    support::run_strict_tsc_with_options(&tsc, dir, &options);
}

#[test]
fn nested_delegate_result_and_struct_exports_work_after_incremental_generation() {
    let Some(winmd) = windows_winmd() else { return };
    let fixture = Fixture::new();
    let metadata = fixture.0.join("Signatures.winmd");
    fs::write(&metadata, full_signature_fixture()).unwrap();
    let phased = fixture.0.join("phased");
    let fresh = fixture.0.join("fresh");
    let inputs = format!("{};{}", metadata.display(), stock_metadata_paths(&winmd));
    for (out, roots) in [
        (&phased, "PairHandler"),
        (
            &phased,
            "ViewConsumer,ViewItems,HolderItems,EchoHolder,ObjectViewFactory,TwoViews,EchoDeferral,VoidBytes,BoxedNotice,ObjectNotice,Windows.Foundation.Deferral,Windows.Storage.Streams.Buffer",
        ),
        (
            &fresh,
            "PairHandler,ViewConsumer,ViewItems,HolderItems,EchoHolder,ObjectViewFactory,TwoViews,EchoDeferral,VoidBytes,BoxedNotice,ObjectNotice,Windows.Foundation.Deferral,Windows.Storage.Streams.Buffer",
        ),
    ] {
        let run = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
            .args(["generate", "--winmd"])
            .arg(&inputs)
            .args([
                "--namespace",
                "Tests.Callbacks",
                "--class-name",
                roots,
                "--lang",
                "js",
                "--output",
            ])
            .arg(out)
            .output()
            .unwrap();
        assert!(run.status.success(), "{}", diagnostics(&run));
    }
    for name in ["index.js", "index.mjs", "index.d.ts"] {
        assert_eq!(
            fs::read_to_string(phased.join(name)).unwrap(),
            fs::read_to_string(fresh.join(name)).unwrap(),
            "{name}"
        );
    }
    let runtime = std::env::var_os("DYNWINRT_TEST_JS_RUNTIME")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo().join("bindings").join("js"));
    let has_built_runtime = runtime.join("dist").join("winrt.js").is_file();
    if has_built_runtime {
        js_runtime_package(&fixture.0, &runtime);
    } else {
        support::write_winrt_runtime_stub(&fixture.0);
    }
    let consumer = fixture.0.join("consumer.ts");
    fs::write(&consumer, r#"
import { DynWinRtType, DynWinRtValue } from '@microsoft/dynwinrt';
import { BoxedNoticeCreate, BoxedNoticeFromValue, VoidBytesCreate, ViewFactoryCreate, ViewFactoryFromValue } from './phased/index.js';
const boxed = BoxedNoticeCreate((value: number | null, values: (number | null)[]) => { values.push(value); });
BoxedNoticeCreate(BoxedNoticeFromValue(boxed)!).release();
VoidBytesCreate(data => data.readUInt8(0)).release();
const vector = DynWinRtValue.createVector([DynWinRtValue.hstring('nested')], DynWinRtType.hstring());
const factory = ViewFactoryCreate(() => vector);
const view = ViewFactoryFromValue(factory)!();
const first: string | undefined = view?.getAt(0);
void first;
"#).unwrap();
    check_typescript(&runtime, &fixture.0, has_built_runtime);
    if !has_built_runtime {
        return;
    }
    for mode in ["0", "1"] {
        bounded_native(Command::new("node").arg("-e").arg(r#"
const assert = require('node:assert/strict');
const r = require(process.argv[1]), g = require(process.argv[2]);
const apt = r.enterRoApartment(Number(process.argv[3]));
assert.equal(typeof g.packPair, 'function');
assert.equal(typeof g.unpackPair, 'function');
const seen = [];
const notice = g.BoxedNoticeCreate((v, items) => seen.push([v, items]));
const callNotice = g.BoxedNoticeFromValue(notice);
const same = g.BoxedNoticeCreate(callNotice);
try {
    assert.equal(same.asRaw(), notice.asRaw());
    callNotice(7, [8, null]); callNotice(null, []);
    assert.deepEqual(seen, [[7, [8, null]], [null, []]]);
    const payload = r.DynWinRtValue.i32(9);
    const box = r.DynWinRtValue.boxReference(payload, r.DynWinRtType.i32());
    payload.release();
    try {
        assert.throws(() => callNotice(1, [2, box, 'invalid']), /invalid implementation result/);
        callNotice(box, [box]);
        assert.deepEqual(seen.at(-1), [9, [9]]);
        assert.ok(!box.isNull());
    } finally { box.release(); }
} finally { same.release(); g.releaseProjected(callNotice); notice.release(); }
const vector = r.DynWinRtValue.createVector([r.DynWinRtValue.hstring('nested')], r.DynWinRtType.hstring());
let retained;
const objectsNotice = g.ObjectNoticeCreate((item, items) => { retained = [item, ...items]; });
const callObjects = g.ObjectNoticeFromValue(objectsNotice);
try { callObjects(vector, [vector, null]); }
finally { g.releaseProjected(callObjects); objectsNotice.release(); }
assert.equal(retained[2], null);
for (const raw of retained.slice(0, 2)) {
    assert.ok(raw instanceof r.DynWinRtValue && r.sameWinrtObject(raw, vector));
    g.releaseProjected(raw);
}
const inner = g.ViewFactoryCreate(() => vector);
const wrongInterface = g.ViewFactoryCreate(() => inner);
const invokeWrong = g.ViewFactoryFromValue(wrongInterface);
try { assert.throws(() => invokeWrong()); }
finally { g.releaseProjected(invokeWrong); wrongInterface.release(); }
const outer = g.ViewConsumerCreate(getView => {
    const view = getView();
    try { assert.equal(view.getAt(0), 'nested'); return view.size; }
    finally { g.releaseProjected(view, getView); }
});
const invoke = g.ViewConsumerFromValue(outer);
try { assert.equal(invoke(inner), 1); }
finally { g.releaseProjected(invoke); outer.release(); inner.release(); vector.release(); }
// The generic wrapper queries a new interface reference. Disposing it must
// also be sufficient when a live notification is retained inside the vector.
const completion = g.DeferralCompletedHandlerCreate(() => {});
const deferral = new g.Deferral(completion);
completion.release();
const objects = r.DynWinRtValue.createVector([deferral._obj], r.DynWinRtType.object());
g.releaseProjected(deferral);
const count = g.ViewItemsCreate(([view]) => {
    try { return view.size; } finally { g.releaseProjected(view); }
});
const countView = g.ViewItemsFromValue(count);
try {
    assert.equal(countView([objects]), 1);
    const arrayValues = r.DynWinRtValue.prototype.arrayValues;
    let acquired, source;
    try {
        r.DynWinRtValue.prototype.arrayValues = function () {
            source = this;
            const items = arrayValues.call(this);
            const cast = items[0].cast;
            items[0].cast = function (iid) { acquired = cast.call(this, iid); return acquired; };
            items[1].cast = () => { throw new Error('second view failed'); };
            return items;
        };
        assert.throws(() => countView([objects, objects]), /second view failed/);
    } finally { r.DynWinRtValue.prototype.arrayValues = arrayValues; }
    assert.ok(acquired.isNull() && source.isNull());
    assert.equal(countView([objects]), 1);
}
finally { g.releaseProjected(countView); count.release(); objects.release(); }
// Struct[] carrying reference fields: no-GC exit and rollback on partial conversion failure.
const hComp = g.DeferralCompletedHandlerCreate(() => {});
const hDef = new g.Deferral(hComp);
hComp.release();
const hObjs = r.DynWinRtValue.createVector([hDef._obj], r.DynWinRtType.object());
g.releaseProjected(hDef);
const holderCount = g.HolderItemsCreate(([item]) => {
    try { return item.view.size; } finally { g.releaseProjected(item.view); }
});
const holderView = g.HolderItemsFromValue(holderCount);
try {
    assert.equal(holderView([{ view: hObjs }]), 1);
    const getObject = r.DynWinRtStruct.prototype.getObject;
    let firstAcquired, callIndex = 0;
    try {
        r.DynWinRtStruct.prototype.getObject = function (i) {
            const raw = getObject.call(this, i);
            const idx = callIndex++;
            const cast = raw.cast;
            if (idx === 0) {
                raw.cast = function (iid) { firstAcquired = cast.call(this, iid); return firstAcquired; };
            } else {
                raw.cast = () => { throw new Error('second holder view failed'); };
            }
            return raw;
        };
        assert.throws(() => holderView([{ view: hObjs }, { view: hObjs }]), /second holder view failed/);
    } finally { r.DynWinRtStruct.prototype.getObject = getObject; }
    assert.ok(firstAcquired.isNull());
    assert.equal(holderView([{ view: hObjs }]), 1);
} finally { g.releaseProjected(holderView); holderCount.release(); hObjs.release(); }
// Scalar generic interface return + multi-arg scalar failure rollback + struct output round-trip (no GC exit).
const sViewComp = g.DeferralCompletedHandlerCreate(() => {});
const sViewDef = new g.Deferral(sViewComp);
sViewComp.release();
const sViewVec = r.DynWinRtValue.createVector([sViewDef._obj], r.DynWinRtType.object());
g.releaseProjected(sViewDef);
const objFactory = g.ObjectViewFactoryCreate(() => sViewVec);
const objFactoryView = g.ObjectViewFactoryFromValue(objFactory);
try {
    const view = objFactoryView();
    try { assert.equal(view.size, 1); } finally { g.releaseProjected(view); }
} finally { g.releaseProjected(objFactoryView); objFactory.release(); }
const twoViews = g.TwoViewsCreate((a, b) => {
    try { return a.size + b.size; }
    finally { g.releaseProjected(a); g.releaseProjected(b); }
});
const twoViewsCall = g.TwoViewsFromValue(twoViews);
try {
    assert.equal(twoViewsCall(sViewVec, sViewVec), 2);
    const protoCast = r.DynWinRtValue.prototype.cast;
    let firstCast, secondRaw, casts = 0;
    try {
        r.DynWinRtValue.prototype.cast = function (iid) {
            const idx = casts++;
            if (idx === 0) { firstCast = protoCast.call(this, iid); return firstCast; }
            secondRaw = this;
            throw new Error('second scalar view failed');
        };
        assert.throws(() => twoViewsCall(sViewVec, sViewVec), /second scalar view failed/);
    } finally { r.DynWinRtValue.prototype.cast = protoCast; }
    assert.ok(firstCast.isNull() && secondRaw.isNull());
    assert.equal(twoViewsCall(sViewVec, sViewVec), 2);
} finally { g.releaseProjected(twoViewsCall); twoViews.release(); }
const echoHolder = g.EchoHolderCreate(holder => {
    try { assert.equal(holder.view.size, 1); return { view: sViewVec }; }
    finally { g.releaseProjected(holder.view); }
});
const echoHolderView = g.EchoHolderFromValue(echoHolder);
try {
    const cap = Object.getOwnPropertyDescriptor(r.DynWinRtStruct.prototype, 'release');
    try {
        delete r.DynWinRtStruct.prototype.release;
        assert.throws(() => g.EchoHolderCreate(h => h), /matching dynwinrt runtime/);
        assert.throws(() => echoHolderView({ view: sViewVec }), /matching dynwinrt runtime/);
    } finally { Object.defineProperty(r.DynWinRtStruct.prototype, 'release', cap); }
    const out = echoHolderView({ view: sViewVec });
    try { assert.equal(out.view.size, 1); } finally { g.releaseProjected(out.view); }
} finally { g.releaseProjected(echoHolderView); echoHolder.release(); sViewVec.release(); }
// Synchronous callback receiving a RuntimeClass inside an active scope must not bind the incoming argument to the caller's scope.
const sComp = g.DeferralCompletedHandlerCreate(() => {});
const sDef = new g.Deferral(sComp);
const sRet = new g.Deferral(sComp);
sComp.release();
let capturedDef;
const echoDef = g.EchoDeferralCreate(input => { capturedDef = input; return sRet; });
const outerScope = g.createProjectedLifetimeScope();
const echoView = g.EchoDeferralFromValue(echoDef);
const returnedDef = echoView(sDef);
echoDef.release();
g.releaseProjected(sDef);
g.releaseProjected(sRet);
assert.ok(!returnedDef._obj.isNull());
outerScope.dispose();
assert.ok(returnedDef._obj.isNull());
assert.ok(!capturedDef._obj.isNull());
g.releaseProjected(capturedDef);
apt.dispose();
console.log(JSON.stringify({callbacks: 2}));
"#).arg(&runtime).arg(&phased).arg(mode));
    }
}

#[test]
fn python_boxed_array_elements_keep_their_notification_and_result_contracts() {
    let Some(winmd) = windows_winmd() else { return };
    if !has_python_delegate_runtime() {
        eprintln!(
            "Skipping native Python boxed array checks: set DYNWINRT_TEST_PYTHON to the matching wheel"
        );
        return;
    }
    let fixture = Fixture::new();
    let metadata = fixture.0.join("Signatures.winmd");
    fs::write(&metadata, full_signature_fixture()).unwrap();
    let inputs = format!("{};{}", metadata.display(), stock_metadata_paths(&winmd));
    let output = fixture.0.join("generated");
    let run = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args([
            "generate",
            "--winmd",
            &inputs,
            "--namespace",
            "Tests.Callbacks",
            "--class-name",
            "BoxedNotice,BoxedCheck",
            "--lang",
            "py",
            "--output",
        ])
        .arg(&output)
        .output()
        .unwrap();
    assert!(run.status.success(), "{}", diagnostics(&run));
    let boxed_py = fs::read_to_string(
        output
            .join("src")
            .join("generated")
            .join("tests__callbacks__boxed_notice.py"),
    )
    .unwrap();
    assert!(
        boxed_py.contains("if TYPE_CHECKING:") && boxed_py.contains("IReference_Int32"),
        "delegate .py must import parameterized types under TYPE_CHECKING:\n{boxed_py}"
    );
    bounded_native(Command::new(python()).args(["-B", "-c", r#"
from dynwinrt import RoApartment, projected_lifetime_scope
from generated.tests.callbacks import BoxedNoticeCreate, BoxedNoticeFromValue, BoxedCheckCreate, BoxedCheckFromValue
from generated.windows.foundation import IReference_Int32
with RoApartment(), projected_lifetime_scope():
    seen = []
    def notify(scalar, items):
        assert isinstance(items[0], IReference_Int32) and items[1] is None
        seen.append((scalar, items[0].value))
    notice = BoxedNoticeFromValue(BoxedNoticeCreate(notify))
    notice(1, (2, None))
    assert seen == [(1, 2)]
    check = BoxedCheckFromValue(BoxedCheckCreate(lambda scalar, items: scalar is None and items == [2, None]))
    assert check(None, (2, None))
print('{"callbacks": 2}')
"#]).env("PYTHONPATH", output.join("src")));
}

#[test]
fn explicitly_selected_js_delegate_runs_a_real_thread_pool_callback_cjs_and_esm() {
    let Some(winmd) = windows_winmd() else {
        return;
    };
    let runtime = std::env::var_os("DYNWINRT_TEST_JS_RUNTIME")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo().join("bindings").join("js"));
    if !runtime.join("dist").join("winrt.js").is_file() {
        eprintln!("Skipping native JS delegate checks: matching production binding is not built");
        return;
    }
    let node = std::env::var_os("DYNWINRT_TEST_NODE").unwrap_or_else(|| "node".into());
    for module in ["cjs", "esm"] {
        let fixture = Fixture::new();
        js_runtime_package(&fixture.0, &runtime);
        let output = fixture.0.join("generated");
        generate_ok(
            &winmd,
            &output,
            Some(
                "ThreadPool,WorkItemHandler,Windows.Foundation.IAsyncAction,Windows.Foundation.IAsyncInfo,Windows.System.Threading.Core.PreallocatedWorkItem,Windows.Foundation.Collections.StringMap",
            ),
            "js",
            false,
        );
        bounded_native(
            Command::new(&node)
                .arg("--expose-gc")
                .arg(
                    Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("tests")
                        .join("fixtures")
                        .join("delegate_root_native.mjs"),
                )
                .arg(&runtime)
                .arg(&output)
                .arg(module),
        );
    }
}

#[test]
fn explicitly_selected_python_delegate_runs_a_real_thread_pool_callback_with_and_without_stubs() {
    let Some(winmd) = windows_winmd() else {
        return;
    };
    if !has_python_delegate_runtime() {
        eprintln!(
            "Skipping native Python delegate checks: set DYNWINRT_TEST_PYTHON to the matching wheel"
        );
        return;
    }
    for no_pyi in [false, true] {
        let fixture = Fixture::new();
        let output = fixture.0.join("generated");
        generate_ok(
            &winmd,
            &output,
            Some("ThreadPool,WorkItemHandler"),
            "py",
            no_pyi,
        );
        bounded_native(
            Command::new(python())
                .arg("-B")
                .arg(
                    Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("tests")
                        .join("fixtures")
                        .join("delegate_root_native.py"),
                )
                .arg(&output),
        );
    }
}

#[test]
fn python_package_defers_the_extended_runtime_requirement_until_callback_creation() {
    let Some(winmd) = windows_winmd() else {
        return;
    };
    if std::env::var_os("DYNWINRT_TEST_LEGACY_PYTHONPATH").is_none()
        && !has_python_delegate_runtime()
    {
        eprintln!(
            "Skipping extended runtime deferral probe: set DYNWINRT_TEST_PYTHON to the matching wheel"
        );
        return;
    }
    let interpreter = python();
    let fixture = Fixture::new();
    let output = fixture.0.join("generated");
    generate_ok(
        &winmd,
        &output,
        Some("Windows.Foundation.Uri,Windows.UI.Xaml.CreateDefaultValueCallback"),
        "py",
        false,
    );
    let mut command = Command::new(interpreter);
    if let Some(old_wheel) = std::env::var_os("DYNWINRT_TEST_LEGACY_PYTHONPATH") {
        command.env("PYTHONPATH", old_wheel);
    }
    let result = command
        .args([
            "-B",
            "-c",
            r#"
import os, sys, dynwinrt
sys.path.insert(0, sys.argv[1])
if 'DYNWINRT_TEST_LEGACY_PYTHONPATH' in os.environ:
    assert not hasattr(dynwinrt.DynWinRtDelegate, 'create_with_signature')
else:
    # Model the two missing exports in an isolated process on current-wheel CI.
    del dynwinrt.dynwinrt._dynwinrt_require_sync_delegate_callable
    class NotificationOnly:
        create = dynwinrt.DynWinRtDelegate.create
    dynwinrt.DynWinRtDelegate = NotificationOnly
from generated.windows.foundation import Uri
from generated.windows.ui.xaml import CreateDefaultValueCallbackCreate
with dynwinrt.RoApartment(), dynwinrt.projected_lifetime_scope():
    assert Uri('https://example.org/').host == 'example.org'
    try:
        CreateDefaultValueCallbackCreate(lambda: None)
    except RuntimeError as err:
        assert 'create_with_signature' in str(err), err
    else:
        raise AssertionError('must not fall back to a notification for a result delegate')
"#,
        ])
        .arg(output.join("src"))
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", diagnostics(&result));
}

#[test]
fn explicitly_selected_delegate_callables_pass_strict_typescript() {
    let Some(winmd) = windows_winmd() else {
        return;
    };
    let Some(tsc) = support::resolve_tsc() else {
        return;
    };
    let fixture = Fixture::new();
    let output = fixture.0.join("generated");
    generate_ok(
        &winmd,
        &output,
        Some(
            "ThreadPool,WorkItemHandler,Windows.System.Threading.Core.PreallocatedWorkItem,Windows.Foundation.IAsyncAction,Windows.Foundation.Collections.StringMap",
        ),
        "js",
        false,
    );
    support::write_winrt_runtime_stub(&fixture.0);
    fs::write(fixture.0.join("consumer.ts"), r#"
import { ThreadPool } from './generated/windows/system/threading/ThreadPool.js';
import { PreallocatedWorkItem } from './generated/windows/system/threading/core/PreallocatedWorkItem.js';
import { WorkItemHandler, WorkItemHandlerCallable, IID_WorkItemHandler, WorkItemHandler_PARAM_TYPES, WorkItemHandlerCreate, WorkItemHandlerFromValue } from './generated/windows/system/threading/WorkItemHandler.js';
import { IAsyncAction } from './generated/windows/foundation/IAsyncAction.js';
import { AsyncActionCompletedHandlerCallable } from './generated/windows/foundation/AsyncActionCompletedHandler.js';
import { StringMap } from './generated/windows/foundation/collections/StringMap.js';
import { MapChangedEventHandler_String_StringCallable } from './generated/windows/foundation/collections/MapChangedEventHandler_String_String.js';
import { DynWinRtValue, DynWinRtType, WinGuid } from '@microsoft/dynwinrt';
const handler: WorkItemHandler = (operation: DynWinRtValue): void => { operation.release(); };
const operation: Promise<void> = ThreadPool.runAsync(handler);
const native = WorkItemHandlerCreate(handler);
const callable: WorkItemHandlerCallable = WorkItemHandlerFromValue(native)!;
ThreadPool.runAsync(native);
ThreadPool.runAsync(callable);
ThreadPool.runAsync(op => { op.release(); });
new PreallocatedWorkItem(native);
PreallocatedWorkItem.createWorkItem(native);
PreallocatedWorkItem.createWorkItem(callable);
native.release();
declare const action: IAsyncAction;
const completed: AsyncActionCompletedHandlerCallable | null = action.completed;
action.completed = completed;
action.completed = (info, status) => { void info; void status; };
declare const map: StringMap;
declare const mapChanged: MapChangedEventHandler_String_StringCallable;
// @ts-expect-error A MapChangedEventHandlerCallable must not be assigned to AsyncActionCompletedHandler setter.
action.completed = mapChanged;
map.onMapChanged(mapChanged);
map.onMapChanged((sender, args) => { void sender; void args; });
// @ts-expect-error A WorkItemHandlerCallable must not be accepted by onMapChanged.
map.onMapChanged(callable);
const iid: WinGuid = IID_WorkItemHandler;
const parameters: DynWinRtType[] = WorkItemHandler_PARAM_TYPES;
// @ts-expect-error A delegate input must be a callback or a native delegate.
ThreadPool.runAsync(42);
// @ts-expect-error The callback receives one argument, not two required arguments.
ThreadPool.runAsync((first: DynWinRtValue, second: DynWinRtValue) => {});
// @ts-expect-error A delegate is a callback type, not a runtime class constructor.
new WorkItemHandler();
void [operation, iid, parameters];
"#).unwrap();
    support::run_strict_tsc(&tsc, &fixture.0);
}

#[test]
fn explicitly_selected_delegate_callables_pass_strict_mypy_and_pyright() {
    let Some(winmd) = windows_winmd() else {
        return;
    };
    let Some(_mypy_python) = common::resolve_mypy() else {
        return;
    };
    let pyright = common::resolve_pyright();
    let installed_runtime = Command::new(python())
        .args([
            "-I",
            "-c",
            "from dynwinrt import DynWinRTValue, WinRTCoroutine",
        ])
        .output()
        .is_ok_and(|output| output.status.success());
    assert!(
        installed_runtime
            || (std::env::var("DYNWINRT_TEST_INSTALLED_RUNTIME").as_deref() != Ok("1")
                && std::env::var("DYNWINRT_REQUIRE_IMPLEMENTATION_RUNTIME").as_deref() != Ok("1")),
        "The requested installed-runtime typing lane requires the matching wheel"
    );
    let source_stubs = repo().join("bindings").join("py");
    assert!(source_stubs.join("dynwinrt.pyi").is_file());
    let inherited_paths = std::env::var_os("MYPYPATH")
        .map(|value| std::env::split_paths(&value).collect::<Vec<_>>())
        .unwrap_or_default();
    let run_variant = |no_pyi: bool| {
        let fixture = Fixture::new();
        let incomplete_source = fixture.0.join("binding-source");
        let source_package = incomplete_source.join("dynwinrt");
        fs::create_dir_all(&source_package).unwrap();
        for name in ["__init__.py", "py.typed"] {
            fs::copy(
                source_stubs.join("python").join("dynwinrt").join(name),
                source_package.join(name),
            )
            .unwrap();
        }
        assert!(!source_package.join("__init__.pyi").exists());
        let extra_stubs = fixture.0.join("extra-stubs");
        fs::create_dir_all(&extra_stubs).unwrap();
        fs::write(
            extra_stubs.join("delegate_fixture_extra.pyi"),
            "marker: str\n",
        )
        .unwrap();
        let mut paths = vec![incomplete_source.clone(), extra_stubs.clone()];
        paths.extend(inherited_paths.iter().cloned());
        let output = fixture.0.join("generated");
        generate_ok(
            &winmd,
            &output,
            Some("ThreadPool,WorkItemHandler"),
            "py",
            no_pyi,
        );
        let consumer_header = "# pyright: strict\n\
             from typing import assert_type\n\
             from dynwinrt import DynWinRTValue, WinRTCoroutine\n\
             from delegate_fixture_extra import marker\n\
             from generated.windows__system__threading__thread_pool import ThreadPool\n\
             def handler(operation: DynWinRTValue) -> None:\n    operation.release()\n\
             assert_type(marker, str)\n\
             assert_type(ThreadPool.run_async(handler), WinRTCoroutine[None])\n";
        fs::write(fixture.0.join("consumer.py"), consumer_header).unwrap();
        fs::write(
            fixture.0.join("consumer_negative.py"),
            format!("{consumer_header}ThreadPool.run_async(42)\n"),
        )
        .unwrap();

        let stub_sets: Vec<(bool, Vec<PathBuf>)> = (if installed_runtime {
            &[true, false][..]
        } else {
            &[true][..]
        })
        .iter()
        .map(|use_source| {
            let source_runtime = use_source.then(|| common::python_source_runtime(&fixture.0));
            let mut stub_paths = consumer_stub_paths(source_runtime.as_deref(), &paths);
            stub_paths.push(output.join("src"));
            assert!(stub_paths.contains(&extra_stubs));
            assert!(!stub_paths.contains(&incomplete_source));
            (*use_source, stub_paths)
        })
        .collect();

        let legacy = mypy_consumer(
            &fixture,
            &[
                incomplete_source.clone(),
                extra_stubs.clone(),
                output.join("src"),
            ],
        );
        let text = diagnostics(&legacy);
        assert_eq!(legacy.status.code(), Some(1), "{text}");
        assert!(
            text.contains("Module \"dynwinrt\" has no attribute"),
            "{text}"
        );
        for (idx, (use_source, stub_paths)) in stub_sets.iter().enumerate() {
            eprintln!(
                "Strict delegate consumer: {}, no_pyi={no_pyi}",
                if *use_source {
                    "tracked dynwinrt.pyi"
                } else {
                    "installed wheel"
                }
            );
            let result = mypy_consumers(
                &fixture,
                stub_paths,
                &["consumer.py", "consumer_negative.py"],
            );
            let text = diagnostics(&result);
            assert_eq!(result.status.code(), Some(1), "{text}");
            let errors = text
                .lines()
                .filter(|line| line.contains(": error:"))
                .collect::<Vec<_>>();
            assert_eq!(errors.len(), 1, "{text}");
            assert!(
                errors[0].starts_with("consumer_negative.py:") && errors[0].ends_with("[arg-type]"),
                "{text}"
            );
            if let Some(pyright) = &pyright {
                let cfg = fixture.0.join(format!("pyrightconfig_{idx}.json"));
                fs::write(
                    &cfg,
                    serde_json::to_vec(&serde_json::json!({ "extraPaths": stub_paths })).unwrap(),
                )
                .unwrap();
                let result = Command::new(pyright)
                    .arg("-p")
                    .arg(&cfg)
                    .arg("--outputjson")
                    .arg("--pythonpath")
                    .arg(python())
                    .args(["consumer.py", "consumer_negative.py"])
                    .env_remove("PYTHONPATH")
                    .current_dir(&fixture.0)
                    .output()
                    .unwrap();
                let text = diagnostics(&result);
                assert_eq!(result.status.code(), Some(1), "{text}");
                let report: serde_json::Value = serde_json::from_slice(&result.stdout)
                    .unwrap_or_else(|err| {
                        panic!("failed to parse pyright JSON ({err}):\n{text}");
                    });
                let errors: Vec<&serde_json::Value> = report["generalDiagnostics"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|d| d["severity"].as_str() == Some("error"))
                    .collect();
                assert_eq!(errors.len(), 1, "{text}");
                assert!(
                    Path::new(errors[0]["file"].as_str().unwrap_or(""))
                        .ends_with("consumer_negative.py"),
                    "{text}"
                );
                assert_eq!(errors[0]["rule"], "reportArgumentType", "{text}");
            }
        }
    };
    for no_pyi in [false, true] {
        run_variant(no_pyi);
    }
}

fn consumer_stub_paths(source_stubs: Option<&Path>, inherited: &[PathBuf]) -> Vec<PathBuf> {
    let mut paths = source_stubs
        .map(Path::to_path_buf)
        .into_iter()
        .collect::<Vec<_>>();
    let cwd = std::env::current_dir().unwrap();
    for path in inherited {
        let path = if path.is_absolute() {
            path.clone()
        } else {
            cwd.join(path)
        };
        // Retain other stub roots, but never let a source package mask wheel typing.
        if !path.join("dynwinrt").is_dir()
            && !path.join("dynwinrt.pyi").is_file()
            && !path.join("dynwinrt.py").is_file()
        {
            paths.push(path);
        }
    }
    paths
}

fn mypy_consumer(fixture: &Fixture, stub_paths: &[PathBuf]) -> Output {
    mypy_consumers(fixture, stub_paths, &["consumer.py"])
}

fn mypy_consumers(fixture: &Fixture, stub_paths: &[PathBuf], files: &[&str]) -> Output {
    let mut command = Command::new(python());
    command
        .args([
            "-B",
            "-m",
            "mypy",
            "--strict",
            "--no-incremental",
            "--follow-imports=silent",
            "--no-pretty",
            "--show-error-codes",
        ])
        .args(files)
        .env_remove("PYTHONPATH")
        .env_remove("MYPYPATH")
        .current_dir(&fixture.0);
    if !stub_paths.is_empty() {
        command.env("MYPYPATH", std::env::join_paths(stub_paths).unwrap());
    }
    command.output().unwrap()
}
