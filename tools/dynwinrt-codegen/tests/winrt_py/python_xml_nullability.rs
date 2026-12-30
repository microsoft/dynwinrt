// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::common;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, Once, OnceLock};

use dynwinrt_codegen::codegen::{python, python_stub};
use dynwinrt_codegen::meta::{self, InterfaceMeta, MethodMeta};
use dynwinrt_codegen::types::{TypeIdentity, TypeIdentityKind, TypeMeta};

const VALID: &str = include_str!("../fixtures/python_xml_nullability_valid.py");
const INVALID: &str = include_str!("../fixtures/python_xml_nullability_invalid.py");
const NATIVE: &str = include_str!("../fixtures/python_xml_nullability_native.py");
static NEXT: AtomicU64 = AtomicU64::new(0);
static SHARED_XML_PACKAGE: OnceLock<Option<PathBuf>> = OnceLock::new();
static SHARED_CLEANUP_DIRS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

unsafe extern "C" {
    fn atexit(cb: extern "C" fn()) -> std::ffi::c_int;
}

extern "C" fn cleanup_shared_xml_dirs() {
    if let Ok(dirs) = SHARED_CLEANUP_DIRS.lock() {
        for dir in dirs.iter() {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

fn register_cleanup_dir(dir: PathBuf) {
    static REGISTER: Once = Once::new();
    if let Ok(mut dirs) = SHARED_CLEANUP_DIRS.lock() {
        dirs.push(dir);
    }
    REGISTER.call_once(|| unsafe {
        atexit(cleanup_shared_xml_dirs);
    });
}

struct Fixture {
    work_dir: PathBuf,
    xml_generated: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.work_dir);
    }
}

#[test]
fn class_and_standalone_interface_stubs_use_exact_xml_null_facts() {
    let Some(fixture) = Fixture::new() else {
        return;
    };
    let stub = |name: &str| {
        fs::read_to_string(
            common::python_package_dir(&fixture.xml_generated)
                .join(format!("windows/data/xml/dom/{name}.pyi")),
        )
        .unwrap()
    };
    let contains = |text: &str, signature: &str| {
        assert!(text.contains(signature), "missing {signature}\n{text}");
    };
    for module in ["xml_document", "i_xml_document"] {
        let text = stub(module);
        for signature in [
            "def document_element(self) -> XmlElement | None: ...",
            "def doctype(self) -> XmlDocumentType | None: ...",
            "def get_element_by_id(self, element_id: str) -> XmlElement | None: ...",
            "def implementation(self) -> XmlDomImplementation: ...",
            "def create_element(self, tag_name: str) -> XmlElement: ...",
        ] {
            contains(&text, signature);
        }
    }
    for module in ["xml_document", "xml_element", "xml_text", "i_xml_node"] {
        let text = stub(module);
        for property in [
            "parent_node",
            "previous_sibling",
            "next_sibling",
            "first_child",
            "last_child",
        ] {
            contains(
                &text,
                &format!("def {property}(self) -> IXmlNode | None: ..."),
            );
        }
        contains(&text, "def owner_document(self) -> XmlDocument | None: ...");
        contains(&text, "def child_nodes(self) -> XmlNodeList: ...");
        contains(&text, "def clone_node(self, deep: bool) -> IXmlNode: ...");
    }
    for module in ["xml_element", "i_xml_element"] {
        let text = stub(module);
        for signature in [
            "def get_attribute_node(self, attribute_name: str) -> XmlAttribute | None: ...",
            "def get_attribute_node_ns(self, namespace_uri: _DynWinRTObjectInput, local_name: str) -> XmlAttribute | None: ...",
            "def set_attribute_node(self, new_attribute: 'XmlAttributeLike') -> XmlAttribute | None: ...",
            "def set_attribute_node_ns(self, new_attribute: 'XmlAttributeLike') -> XmlAttribute | None: ...",
            "def remove_attribute_node(self, attribute_node: 'XmlAttributeLike') -> XmlAttribute: ...",
        ] {
            contains(&text, signature);
        }
    }
    let runtime = fs::read_to_string(
        common::python_package_dir(&fixture.xml_generated)
            .join("windows/data/xml/dom/xml_document.py"),
    )
    .unwrap();
    contains(
        &runtime,
        "def implementation(self) -> XmlDomImplementation | None:",
    );
}

fn diagnostics(output: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    )
}

fn success(output: Output) {
    assert!(output.status.success(), "{}", diagnostics(&output));
}

fn python() -> PathBuf {
    common::resolve_python()
}

fn python_available(arguments: &[&str], required: &str) -> bool {
    let output = Command::new(python()).args(arguments).output().unwrap();
    assert!(
        output.status.success() || std::env::var(required).as_deref() != Ok("1"),
        "{required}=1: {}",
        diagnostics(&output),
    );
    if !output.status.success() {
        eprintln!("Skipping Python XML probe: {}", diagnostics(&output));
    }
    output.status.success()
}

impl Fixture {
    fn shared_xml_package() -> Option<PathBuf> {
        SHARED_XML_PACKAGE
            .get_or_init(|| {
                let winmd = match common::resolve_windows_winmd() {
                    Some(path) => path,
                    None => {
                        assert_ne!(
                            std::env::var("DYNWINRT_REQUIRE_XML_NULLABILITY").as_deref(),
                            Ok("1"),
                            "XML nullability tests require Windows.winmd",
                        );
                        return None;
                    }
                };
                let winmd_paths = meta::expand_winmd_paths(winmd.to_str().unwrap());
                let shared_root = Path::new(env!("CARGO_MANIFEST_DIR"))
                    .parent()
                    .unwrap()
                    .parent()
                    .unwrap()
                    .join("target")
                    .join(format!("px-shared-{}", std::process::id()));
                let _ = fs::remove_dir_all(&shared_root);
                fs::create_dir_all(&shared_root).unwrap();
                register_cleanup_dir(shared_root.clone());
                let package = shared_root.join("xml_generated");
                success(
                    Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
                        .args(["generate", "--winmd"])
                        .arg(&winmd_paths)
                        .args([
                            "--class-name",
                            "Windows.Data.Xml.Dom.XmlDocument,Windows.Data.Xml.Dom.XmlElement,\
                             Windows.Data.Xml.Dom.XmlText,Windows.Data.Xml.Dom.XmlLoadSettings,\
                             Windows.Data.Xml.Dom.IXmlNode",
                            "--lang",
                            "py",
                            "--output",
                        ])
                        .arg(&package)
                        .output()
                        .unwrap(),
                );

                let pkg_dir = common::python_package_dir(&package);
                // Exclusive interfaces are not public CLI roots. Resolve their actual
                // declarations independently, then exercise the standalone renderer.
                let declarations = ["XmlDocument", "XmlElement"].map(|name| {
                    meta::parse_class(&winmd_paths, "Windows.Data.Xml.Dom", name)
                        .unwrap()
                        .expect("XML class in native SDK metadata")
                        .default_interface
                        .expect("native XML default interface")
                });
                let seed = InterfaceMeta {
                    namespace: "Test".into(),
                    name: "IXmlDeclarations".into(),
                    methods: declarations
                        .iter()
                        .map(|interface| MethodMeta {
                            name: format!("Get{}", interface.name),
                            return_type: Some(TypeMeta::Interface {
                                namespace: interface.namespace.clone(),
                                name: interface.name.clone(),
                                iid: interface.iid.clone(),
                            }),
                            ..Default::default()
                        })
                        .collect(),
                    ..Default::default()
                };
                let resolved =
                    meta::resolve_python_dependencies(&winmd_paths, &[], &[seed], &[]).unwrap();
                let context = python::PythonProjectionContext::new(
                    resolved
                        .classes
                        .iter()
                        .map(|class| {
                            TypeIdentity::named(
                                TypeIdentityKind::Class,
                                &class.namespace,
                                &class.name,
                            )
                        })
                        .chain(resolved.interfaces.iter().map(InterfaceMeta::type_identity))
                        .chain(resolved.enums.iter().map(TypeMeta::type_identity)),
                    true,
                )
                .unwrap();
                for declaration in &declarations {
                    let interface = resolved
                        .interfaces
                        .iter()
                        .find(|interface| {
                            interface.namespace == declaration.namespace
                                && interface.name == declaration.name
                        })
                        .unwrap();
                    assert_eq!(interface.iid, declaration.iid);
                    let module = context.implementation_module(&interface.type_identity());
                    common::write_python_module_file(
                        &pkg_dir,
                        &module,
                        "py",
                        &python::generate_interface(&context, interface),
                    );
                    common::write_python_module_file(
                        &pkg_dir,
                        &module,
                        "pyi",
                        &python_stub::generate_interface_stub(&context, interface),
                    );
                }
                Some(package)
            })
            .clone()
    }

    fn new() -> Option<Self> {
        let xml_generated = Self::shared_xml_package()?;
        let work_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("target")
            .join(format!(
                "px{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
        fs::create_dir_all(&work_dir).unwrap();
        Some(Self {
            work_dir,
            xml_generated,
        })
    }
}

#[test]
fn guarded_xml_reads_pass_and_unguarded_reads_fail_strict_typechecking() {
    let Some(python_exe) = common::resolve_mypy() else {
        return;
    };
    let Some(fixture) = Fixture::new() else {
        return;
    };
    let installed_runtime = python_available(
        &["-c", "import dynwinrt"],
        "DYNWINRT_REQUIRE_IMPLEMENTATION_RUNTIME",
    );
    let source_stubs = common::python_binding_stubs_dir();
    assert!(source_stubs.join("dynwinrt.pyi").is_file());
    let source_path = fixture.xml_generated.join("src");
    let mut stub_paths = vec![source_stubs.clone(), source_path.clone()];
    if let Some(paths) = std::env::var_os("MYPYPATH") {
        stub_paths.extend(std::env::split_paths(&paths));
    }
    let source_stub_path = std::env::join_paths(stub_paths).unwrap();
    let expected_lines = INVALID
        .lines()
        .enumerate()
        .filter_map(|(index, line)| line.ends_with("# unsafe").then_some(index + 1))
        .collect::<BTreeSet<_>>();
    assert_eq!(expected_lines.len(), 20);
    let pyright = common::resolve_pyright();
    fs::write(fixture.work_dir.join("valid.py"), VALID).unwrap();
    fs::write(fixture.work_dir.join("invalid.py"), INVALID).unwrap();
    let modes: &[bool] = if installed_runtime {
        &[true, false]
    } else {
        &[true]
    };

    for (idx, use_source_stubs) in modes.iter().enumerate() {
        let mut command = Command::new(&python_exe);
        command
            .args([
                "-B",
                "-m",
                "mypy",
                "--strict",
                "--no-incremental",
                "--no-pretty",
                "--show-error-codes",
                "valid.py",
                "invalid.py",
            ])
            .current_dir(&fixture.work_dir)
            .env("MYPYPATH", &source_path);
        if *use_source_stubs {
            command.env("MYPYPATH", &source_stub_path);
        }
        let output = command.output().unwrap();
        let text = diagnostics(&output);
        assert_eq!(output.status.code(), Some(1), "{text}");
        let errors = text
            .lines()
            .filter(|line| line.contains(": error:"))
            .collect::<Vec<_>>();
        assert_eq!(errors.len(), expected_lines.len(), "{text}");
        let lines = errors
            .iter()
            .map(|line| {
                assert!(line.starts_with("invalid.py:"), "{text}");
                assert!(line.ends_with("[union-attr]"), "{text}");
                line.split(':').nth(1).unwrap().parse().unwrap()
            })
            .collect::<BTreeSet<usize>>();
        assert_eq!(lines, expected_lines, "{text}");

        if let Some(pyright) = &pyright {
            let extra_paths = if *use_source_stubs {
                vec![source_stubs.clone(), source_path.clone()]
            } else {
                vec![source_path.clone()]
            };
            let cfg = fixture.work_dir.join(format!("pyrightconfig_{idx}.json"));
            fs::write(
                &cfg,
                serde_json::json!({
                    "extraPaths": extra_paths,
                })
                .to_string(),
            )
            .unwrap();
            let output = Command::new(pyright)
                .args(["-p"])
                .arg(&cfg)
                .args(["--pythonpath"])
                .arg(&python_exe)
                .args(["--outputjson", "valid.py", "invalid.py"])
                .current_dir(&fixture.work_dir)
                .env_remove("PYTHONPATH")
                .output()
                .unwrap();
            let text = diagnostics(&output);
            let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            let errors = report["generalDiagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|diagnostic| diagnostic["severity"] == "error")
                .collect::<Vec<_>>();
            assert_eq!(output.status.code(), Some(1), "{text}");
            assert_eq!(errors.len(), expected_lines.len(), "{text}");
            let lines = errors
                .iter()
                .map(|error| {
                    assert_eq!(error["rule"], "reportOptionalMemberAccess", "{text}");
                    assert!(
                        Path::new(error["file"].as_str().unwrap()).ends_with("invalid.py"),
                        "{text}",
                    );
                    error["range"]["start"]["line"].as_u64().unwrap() as usize + 1
                })
                .collect::<BTreeSet<usize>>();
            assert_eq!(lines, expected_lines, "{text}");
        }
    }
}

#[test]
fn generated_xml_results_match_native_null_and_non_null_states() {
    if !python_available(
        &[
            "-c",
            "from dynwinrt import RoApartment, projected_lifetime_scope",
        ],
        "DYNWINRT_REQUIRE_IMPLEMENTATION_RUNTIME",
    ) {
        return;
    }
    let Some(fixture) = Fixture::new() else {
        return;
    };
    let src_dir = fixture.xml_generated.join("src");
    let output = Command::new(python())
        .args(["-B", "-c"])
        .arg(format!(
            "import sys; sys.path.insert(0, sys.argv[1])\n{NATIVE}"
        ))
        .arg(&src_dir)
        .current_dir(&fixture.work_dir)
        .output()
        .unwrap();
    println!("{}", diagnostics(&output));
    success(output);
}
