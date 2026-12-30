#![allow(dead_code)]

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use dynwinrt_codegen::codegen::python::{self, PythonProjectionContext};
use dynwinrt_codegen::codegen::python_stub;
use dynwinrt_codegen::meta::{
    ClassMeta, ImplementationDelegateMeta, InterfaceMeta, MethodMeta, ParamDirection, ParamMeta,
};
use dynwinrt_codegen::types::{TypeIdentity, TypeIdentityKind, TypeMeta};

pub const DEFAULT_WINDOWS_WINMD: &str =
    r"C:\Program Files (x86)\Windows Kits\10\UnionMetadata\10.0.26100.0\Windows.winmd";

pub fn python_binding_stubs_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("bindings")
        .join("py")
}

/// Let fake native bindings load the real wheel-side projection without installing a wheel.
pub fn with_projection_stub(script: &str) -> String {
    let path = python_binding_stubs_dir().join("python").join("dynwinrt");
    format!(
        r#"def enable_projection(binding):
    binding.__path__ = [r"{}"]
    binding.DynWinRTMethodHandle = object
    binding.DynWinRTDelegateMethod = object
    class Handle:
        _create = NotImplemented
    binding.DynWinRTImplementationHandle = Handle
    binding.to_winrt_object = binding.unbox_object = NotImplemented

{script}"#,
        path.display()
    )
}

pub fn require_mypy() -> bool {
    std::env::var("DYNWINRT_REQUIRE_MYPY").as_deref() == Ok("1")
}

pub fn require_pyright() -> bool {
    std::env::var("DYNWINRT_REQUIRE_PYRIGHT").as_deref() == Ok("1")
}

pub fn resolve_windows_winmd() -> Option<PathBuf> {
    if let Some(configured) = std::env::var_os("DYNWINRT_WINDOWS_WINMD") {
        let path = PathBuf::from(configured);
        assert!(
            path.is_file(),
            "Configured DYNWINRT_WINDOWS_WINMD does not exist: {}",
            path.display()
        );
        return Some(path);
    }
    let default = PathBuf::from(DEFAULT_WINDOWS_WINMD);
    if default.is_file() {
        return Some(default);
    }
    let required = require_mypy()
        || require_pyright()
        || std::env::var("DYNWINRT_REQUIRE_TSC").as_deref() == Ok("1")
        || std::env::var("DYNWINRT_REQUIRE_IMPLEMENTATION_RUNTIME").as_deref() == Ok("1");
    assert!(
        !required,
        "Strict declaration/runtime checking requires Windows.winmd, but it is missing at {}",
        default.display()
    );
    eprintln!("Skipping: Windows.winmd not found at {}", default.display());
    None
}

pub fn resolve_python() -> PathBuf {
    if let Some(configured) = std::env::var_os("DYNWINRT_TEST_PYTHON") {
        let path = PathBuf::from(configured);
        if path.components().count() > 1 {
            assert!(
                path.is_file(),
                "Configured DYNWINRT_TEST_PYTHON does not exist: {}",
                path.display()
            );
        }
        return path;
    }
    let venv = python_binding_stubs_dir()
        .join(".venv")
        .join("Scripts")
        .join("python.exe");
    if venv.is_file() {
        venv
    } else {
        PathBuf::from("python")
    }
}

pub fn resolve_mypy() -> Option<PathBuf> {
    resolve_mypy_with_requirement(require_mypy(), "DYNWINRT_REQUIRE_MYPY=1")
}

pub fn resolve_mypy_with_requirement(required: bool, reason: &str) -> Option<PathBuf> {
    static MYPY_PROBE: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    let probe = MYPY_PROBE.get_or_init(|| {
        let python = resolve_python();
        match Command::new(&python)
            .args(["-m", "mypy", "--version"])
            .output()
        {
            Ok(output) if output.status.success() => Ok(python),
            result => Err(format!(
                "mypy under {} failed `-m mypy --version`: {result:?}",
                python.display()
            )),
        }
    });
    match probe {
        Ok(python) => Some(python.clone()),
        Err(detail) => {
            assert!(!required, "{reason} requires {detail}");
            eprintln!("Skipping: {detail}; set DYNWINRT_TEST_PYTHON.");
            None
        }
    }
}

pub fn resolve_pyright() -> Option<PathBuf> {
    resolve_pyright_with_requirement(require_pyright(), "DYNWINRT_REQUIRE_PYRIGHT=1")
}

pub fn resolve_pyright_with_requirement(required: bool, reason: &str) -> Option<PathBuf> {
    static PYRIGHT_PROBE: OnceLock<Result<PathBuf, (bool, String)>> = OnceLock::new();
    let probe = PYRIGHT_PROBE.get_or_init(|| {
        if let Some(configured) = std::env::var_os("DYNWINRT_PYRIGHT") {
            let path = PathBuf::from(configured);
            if path.components().count() > 1 && !path.is_file() {
                return Err((
                    true,
                    format!(
                        "Configured DYNWINRT_PYRIGHT does not exist: {}",
                        path.display()
                    ),
                ));
            }
            let check = Command::new(&path).arg("--version").output();
            if matches!(&check, Ok(output) if output.status.success()) {
                return Ok(path);
            }
            return Err((
                true,
                format!(
                    "Configured DYNWINRT_PYRIGHT could not run {}: {check:?}",
                    path.display()
                ),
            ));
        }
        for candidate in [PathBuf::from("pyright.cmd"), PathBuf::from("pyright")] {
            if Command::new(&candidate)
                .arg("--version")
                .output()
                .is_ok_and(|output| output.status.success())
            {
                return Ok(candidate);
            }
        }
        Err((
            false,
            "pyright unavailable; set DYNWINRT_PYRIGHT or install pyright on PATH".to_string(),
        ))
    });
    match probe {
        Ok(path) => Some(path.clone()),
        Err((explicit, detail)) => {
            assert!(!explicit, "{detail}");
            assert!(!required, "{reason} requires pyright: {detail}");
            eprintln!("Skipping: {detail}");
            None
        }
    }
}

pub fn python_package_dir(project: &std::path::Path) -> std::path::PathBuf {
    let metadata: serde_json::Value =
        serde_json::from_slice(&std::fs::read(project.join(".dynwinrt-generator.json")).unwrap())
            .unwrap();
    assert_eq!(metadata["layout"]["version"], 2);
    project
        .join("src")
        .join(metadata["layout"]["import_name"].as_str().unwrap())
}

// Renderer tests also construct standalone packages without CLI project metadata.
pub fn python_fixture_package(path: &std::path::Path) -> std::path::PathBuf {
    if path.join(".dynwinrt-generator.json").is_file() {
        python_package_dir(path)
    } else {
        path.to_path_buf()
    }
}

pub fn python_fixture_search_path(root: &std::path::Path) -> std::ffi::OsString {
    let mut paths = vec![root.to_path_buf()];
    if root.join(".dynwinrt-generator.json").is_file() {
        paths.push(root.join("src"));
    }
    for entry in std::fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.join(".dynwinrt-generator.json").is_file() {
            paths.push(path.join("src"));
        }
    }
    std::env::join_paths(paths).unwrap()
}

// Mirror build.rs without requiring a native build or modifying the source tree.
pub fn python_source_runtime(root: &Path) -> PathBuf {
    let bindings = python_binding_stubs_dir();
    let staged = root.join(".source-runtime");
    let package = staged.join("dynwinrt");
    if !package.join("__init__.pyi").is_file() {
        std::fs::create_dir_all(&package).unwrap();
        for entry in std::fs::read_dir(bindings.join("python").join("dynwinrt")).unwrap() {
            let source = entry.unwrap().path();
            if source
                .extension()
                .is_some_and(|ext| ext == "py" || ext == "typed")
            {
                std::fs::copy(&source, package.join(source.file_name().unwrap())).unwrap();
            }
        }
        std::fs::copy(bindings.join("dynwinrt.pyi"), package.join("__init__.pyi")).unwrap();
    }
    staged
}

pub fn python_fixture_mypy_path(
    root: &std::path::Path,
    source_runtime: bool,
) -> std::ffi::OsString {
    let mut paths = std::env::split_paths(&python_fixture_search_path(root)).collect::<Vec<_>>();
    if source_runtime {
        paths.push(python_source_runtime(root));
    }
    std::env::join_paths(paths).unwrap()
}

pub fn python_fixture_pyright_config(root: &std::path::Path) {
    let installed = std::env::var("DYNWINRT_TEST_INSTALLED_RUNTIME").as_deref() == Ok("1");
    python_fixture_pyright_config_with_runtime(root, !installed);
}

pub fn python_fixture_pyright_config_with_runtime(root: &std::path::Path, source_runtime: bool) {
    let mut paths = std::env::split_paths(&python_fixture_search_path(root)).collect::<Vec<_>>();
    if source_runtime {
        paths.push(python_source_runtime(root));
    }
    std::fs::write(
        root.join("pyrightconfig.json"),
        serde_json::json!({"extraPaths": paths}).to_string(),
    )
    .unwrap();
}

pub fn python_module(identity: TypeIdentity) -> String {
    PythonProjectionContext::packaged([identity.clone()])
        .unwrap()
        .implementation_module(&identity)
}

pub fn python_module_file(package: &Path, module: &str, extension: &str) -> PathBuf {
    python_fixture_package(package)
        .join(module.split('.').collect::<PathBuf>())
        .with_extension(extension)
}

pub fn python_files(directory: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn visit(root: &Path, directory: &Path, files: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(root, &path, files);
            } else if matches!(
                path.extension().and_then(|extension| extension.to_str()),
                Some("py" | "pyi")
            ) {
                files.insert(
                    path.strip_prefix(root).unwrap().to_path_buf(),
                    std::fs::read(path).unwrap(),
                );
            }
        }
    }
    let mut files = BTreeMap::new();
    let directory = python_fixture_package(directory);
    visit(&directory, &directory, &mut files);
    files
}

pub fn write_python_module_file(package: &Path, module: &str, extension: &str, source: &str) {
    let path = python_module_file(package, module, extension);
    let parent = path.parent().unwrap();
    std::fs::create_dir_all(parent).unwrap();
    for directory in parent.ancestors().take(module.matches('.').count()) {
        let init = directory.join("__init__.py");
        if !init.exists() {
            std::fs::write(init, "").unwrap();
        }
    }
    std::fs::write(path, source).unwrap();
}

/// Generated `on_`, `subscribe_` and `once_` signatures for an event. `on_` and
/// `subscribe_` also accept native delegates.
pub fn event_signatures(event: &str, _callback: &str) -> [String; 3] {
    [
        format!(
            "def on_{event}(self, callback: Callable[..., object] | DynWinRTValue | DynWinRtDelegate):"
        ),
        format!(
            "def subscribe_{event}(self, callback: Callable[..., object] | DynWinRTValue | DynWinRtDelegate):"
        ),
        format!("def once_{event}(self, callback: Callable[..., object]):"),
    ]
}

/// Stub declarations matching [`event_signatures`].
pub fn event_stub_signatures(event: &str, callback: &str) -> [String; 3] {
    event_stub_signatures_with_callable(event, callback, None)
}

pub fn event_stub_signatures_with_callable(
    event: &str,
    callback: &str,
    callable: Option<&str>,
) -> [String; 3] {
    let accepted = match callable {
        Some(view) => format!("{callback} | {view}"),
        None => callback.to_string(),
    };
    [
        format!(
            "def on_{event}(self, callback: {accepted} | 'DynWinRTValue | DynWinRtDelegate') -> 'DynWinRTValue'"
        ),
        format!(
            "def subscribe_{event}(self, callback: {accepted} | 'DynWinRTValue | DynWinRtDelegate') -> Callable[[], None]: ..."
        ),
        format!("def once_{event}(self, callback: {callback}) -> Callable[[], None]: ..."),
    ]
}

/// Metadata for a delegate type and its `Invoke(inputs...)` signature, as
/// recorded on the interfaces that reference it.
pub fn delegate_invoke(typ: TypeMeta, inputs: &[(&str, TypeMeta)]) -> ImplementationDelegateMeta {
    ImplementationDelegateMeta {
        typ,
        invoke: MethodMeta {
            name: "Invoke".into(),
            raw_name: "Invoke".into(),
            vtable_index: 3,
            params: inputs
                .iter()
                .map(|(name, typ)| ParamMeta {
                    name: (*name).into(),
                    typ: typ.clone(),
                    direction: ParamDirection::In,
                })
                .collect(),
            ..Default::default()
        },
    }
}

fn compatibility_name(typ: &TypeMeta) -> String {
    match typ {
        TypeMeta::RuntimeClass { name, .. }
        | TypeMeta::Interface { name, .. }
        | TypeMeta::Delegate { name, .. }
        | TypeMeta::Struct { name, .. }
        | TypeMeta::Enum { name, .. } => name.clone(),
        TypeMeta::Parameterized { name, args, .. } => {
            dynwinrt_codegen::meta::make_parameterized_name(name, args)
        }
        _ => String::new(),
    }
}

fn collect_type(
    typ: &TypeMeta,
    known: &HashSet<String>,
    delegates: &HashSet<String>,
    identities: &mut HashSet<TypeIdentity>,
) {
    let compatibility_name = compatibility_name(typ);
    let raw_identity = typ.type_identity();
    let full_name = raw_identity
        .namespace()
        .zip(raw_identity.definition_name())
        .map(|(namespace, name)| format!("{namespace}.{name}"));
    if known.contains(&compatibility_name)
        || full_name.as_ref().is_some_and(|name| known.contains(name))
        || delegates.contains(&compatibility_name)
        || matches!(typ, TypeMeta::Delegate { .. })
    {
        let identity = if delegates.contains(&compatibility_name) {
            raw_identity.with_kind(TypeIdentityKind::Delegate)
        } else {
            raw_identity
        };
        identities.insert(identity);
    }

    match typ {
        TypeMeta::Parameterized { args, .. } => {
            for argument in args {
                collect_type(argument, known, delegates, identities);
            }
        }
        TypeMeta::Array(inner)
        | TypeMeta::AsyncActionWithProgress(inner)
        | TypeMeta::AsyncOperation(inner) => collect_type(inner, known, delegates, identities),
        TypeMeta::AsyncOperationWithProgress(result, progress) => {
            collect_type(result, known, delegates, identities);
            collect_type(progress, known, delegates, identities);
        }
        TypeMeta::RuntimeClass {
            default_interface: Some(interface),
            ..
        } => collect_type(interface, known, delegates, identities),
        TypeMeta::Struct { fields, .. } => {
            for field in fields {
                collect_type(&field.typ, known, delegates, identities);
            }
        }
        _ => {}
    }
}

fn collect_methods(
    methods: &[MethodMeta],
    known: &HashSet<String>,
    delegates: &HashSet<String>,
    identities: &mut HashSet<TypeIdentity>,
) {
    for method in methods {
        for parameter in &method.params {
            collect_type(&parameter.typ, known, delegates, identities);
        }
        if let Some(return_type) = &method.return_type {
            collect_type(return_type, known, delegates, identities);
        }
    }
}

/// Generation also emits the types named by delegate `Invoke` signatures.
fn collect_delegate_invokes(
    interface: &InterfaceMeta,
    known: &HashSet<String>,
    delegates: &HashSet<String>,
    identities: &mut HashSet<TypeIdentity>,
) {
    for delegate in &interface.implementation_metadata.delegates {
        collect_methods(
            std::slice::from_ref(&delegate.invoke),
            known,
            delegates,
            identities,
        );
    }
}

fn context(
    classes: &[&ClassMeta],
    interfaces: &[&InterfaceMeta],
    known: &HashSet<String>,
    delegates: &HashSet<String>,
    packaged: bool,
) -> PythonProjectionContext {
    let mut identities = HashSet::new();
    for full_name in known.iter().filter(|name| name.contains('.')) {
        if let Some((namespace, name)) = full_name.rsplit_once('.') {
            identities.insert(TypeIdentity::named(
                TypeIdentityKind::Class,
                namespace,
                name,
            ));
        }
    }
    for class in classes {
        identities.insert(TypeIdentity::named(
            TypeIdentityKind::Class,
            class.namespace.clone(),
            class.name.clone(),
        ));
        for interface in class
            .all_interfaces()
            .chain(class.overridable_interfaces.iter())
        {
            identities.insert(interface.type_identity());
            collect_methods(&interface.methods, known, delegates, &mut identities);
            collect_delegate_invokes(interface, known, delegates, &mut identities);
        }
    }
    for interface in interfaces {
        identities.insert(interface.type_identity());
        collect_methods(&interface.methods, known, delegates, &mut identities);
        collect_delegate_invokes(interface, known, delegates, &mut identities);
    }
    let mut context = PythonProjectionContext::new(identities.clone(), packaged).unwrap();
    context.register_delegate_invokes(
        classes
            .iter()
            .flat_map(|class| class.all_interfaces())
            .chain(interfaces.iter().copied()),
    );
    context.register_callable_delegates(interfaces.iter().copied());
    let explicit_delegates = interfaces
        .iter()
        .filter(|interface| interface.is_delegate())
        .map(|interface| context.normalize_identity(&interface.type_identity()))
        .collect::<HashSet<_>>();
    let synthetic_delegates = identities
        .into_iter()
        .filter(|identity| {
            identity.kind() == Some(TypeIdentityKind::Delegate)
                && !explicit_delegates.contains(&context.normalize_identity(identity))
        })
        .collect::<Vec<_>>();
    context.register_callable_delegate_identities(synthetic_delegates);
    context
}

pub fn projection_context(
    classes: &[ClassMeta],
    interfaces: &[InterfaceMeta],
    known: &HashSet<String>,
    delegates: &HashSet<String>,
) -> PythonProjectionContext {
    context(
        &classes.iter().collect::<Vec<_>>(),
        &interfaces.iter().collect::<Vec<_>>(),
        known,
        delegates,
        false,
    )
}

pub fn packaged_projection_context(
    classes: &[ClassMeta],
    interfaces: &[InterfaceMeta],
    known: &HashSet<String>,
    delegates: &HashSet<String>,
) -> PythonProjectionContext {
    context(
        &classes.iter().collect::<Vec<_>>(),
        &interfaces.iter().collect::<Vec<_>>(),
        known,
        delegates,
        true,
    )
}

pub fn generate_class(
    class: &ClassMeta,
    known: &HashSet<String>,
    delegates: &HashSet<String>,
    shared_iids: &HashSet<String>,
) -> String {
    let context = context(&[class], &[], known, delegates, false);
    python::generate_class(&context, class, shared_iids)
}

pub fn generate_class_stub(
    class: &ClassMeta,
    known: &HashSet<String>,
    delegates: &HashSet<String>,
    shared_iids: &HashSet<String>,
) -> String {
    let context = context(&[class], &[], known, delegates, false);
    python_stub::generate_class_stub(&context, class, shared_iids)
}

pub fn generate_interface(
    interface: &InterfaceMeta,
    known: &HashSet<String>,
    delegates: &HashSet<String>,
) -> String {
    let context = context(&[], &[interface], known, delegates, false);
    python::generate_interface(&context, interface)
}

pub fn generate_interface_stub(
    interface: &InterfaceMeta,
    known: &HashSet<String>,
    delegates: &HashSet<String>,
) -> String {
    let context = context(&[], &[interface], known, delegates, false);
    python_stub::generate_interface_stub(&context, interface)
}
