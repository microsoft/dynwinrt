// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Deterministic Python `.py` + `.pyi` snapshot tests from stock Windows SDK
//! `Windows.winmd` covering:
//! - Parameterized generic interfaces + observable collection mixins + interface
//!   inheritance flattening (`Windows.Foundation.Collections.StringMap`)
//! - Event-heavy `TypedEventHandler` / `EventRegistrationToken` projection
//!   (`Windows.Devices.Enumeration.DeviceWatcher`)
//! - Multi-level ancestor-class inherited-interface flattening
//!   (`Windows.UI.Composition.CompositionColorBrush`)
//!
//! To refresh committed snapshots after an intentional codegen change, run:
//!   UPDATE_SNAPSHOTS=1 cargo test -p dynwinrt-codegen --test winrt_py python_snapshots

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use dynwinrt_codegen::codegen::common::to_snake_case_filename;
use dynwinrt_codegen::codegen::{python, python_stub};
use dynwinrt_codegen::meta::{self, ClassMeta, InterfaceMeta};
use dynwinrt_codegen::types::TypeMeta;

use crate::common;

struct ResolvedPythonClosure {
    classes: Vec<ClassMeta>,
    interfaces: Vec<InterfaceMeta>,
    enums: Vec<TypeMeta>,
    structs: Vec<TypeMeta>,
    known_types: HashSet<String>,
    delegate_type_names: HashSet<String>,
}

fn update_snapshots_enabled() -> bool {
    std::env::var_os("DYNWINRT_UPDATE_PY_SNAPSHOTS").is_some()
        || std::env::var_os("UPDATE_SNAPSHOTS").is_some()
}

fn resolve_closure(
    winmd: &str,
    namespace: &str,
    class_name: &str,
) -> Option<ResolvedPythonClosure> {
    let root = meta::parse_class(winmd, namespace, class_name).unwrap()?;
    let root_classes = vec![root];
    let deps = meta::resolve_python_dependencies(winmd, &root_classes, &[], &[]).unwrap();
    let mut classes = root_classes;
    classes.extend(deps.classes);
    let interfaces = deps.interfaces;
    let enums = deps.enums;
    let structs = python::package_structs(&classes, &interfaces);

    let mut known_types = HashSet::new();
    for class in &classes {
        known_types.insert(class.name.clone());
    }
    for interface in &interfaces {
        known_types.insert(interface.name.clone());
    }
    for typ in enums.iter().chain(structs.iter()) {
        if let TypeMeta::Enum { name, .. } | TypeMeta::Struct { name, .. } = typ {
            known_types.insert(name.clone());
        }
    }
    let delegate_type_names = interfaces
        .iter()
        .filter(|interface| interface.is_delegate())
        .map(|interface| interface.name.clone())
        .collect();

    Some(ResolvedPythonClosure {
        classes,
        interfaces,
        enums,
        structs,
        known_types,
        delegate_type_names,
    })
}

fn snapshot_context(closure: &ResolvedPythonClosure) -> python::PythonProjectionContext {
    let mut context = common::projection_context(
        &closure.classes,
        &closure.interfaces,
        &closure.known_types,
        &closure.delegate_type_names,
    );
    context.register_unsealed_classes(&closure.classes);
    context
}

fn packaged_snapshot_context(closure: &ResolvedPythonClosure) -> python::PythonProjectionContext {
    let mut context = common::packaged_projection_context(
        &closure.classes,
        &closure.interfaces,
        &closure.known_types,
        &closure.delegate_type_names,
    );
    context.register_unsealed_classes(&closure.classes);
    context
}

fn first_diff_summary(expected: &str, actual: &str) -> String {
    let expected_lines: Vec<&str> = expected.lines().collect();
    let actual_lines: Vec<&str> = actual.lines().collect();
    for (index, (left, right)) in expected_lines.iter().zip(actual_lines.iter()).enumerate() {
        if left != right {
            return format!("line {}: expected `{}` got `{}`", index + 1, left, right);
        }
    }
    format!(
        "line count differs: expected {} got {}",
        expected_lines.len(),
        actual_lines.len()
    )
}

fn assert_snapshot_dir(
    snapshot_dir: &Path,
    generated: &HashMap<String, String>,
    extensions: &[&str],
    label: &str,
) {
    if update_snapshots_enabled() {
        fs::create_dir_all(snapshot_dir).expect("create snapshot directory");
        if let Ok(entries) = fs::read_dir(snapshot_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if extensions.iter().any(|ext| name.ends_with(ext))
                    && !generated.contains_key(&name)
                {
                    fs::remove_file(entry.path()).expect("remove stale snapshot file");
                }
            }
        }
        for (filename, actual) in generated {
            fs::write(snapshot_dir.join(filename), actual)
                .unwrap_or_else(|error| panic!("failed to write snapshot {filename}: {error}"));
        }
    }

    assert!(
        snapshot_dir.exists(),
        "Snapshot directory not found: {}. Set UPDATE_SNAPSHOTS=1 to create it.",
        snapshot_dir.display()
    );

    let mut filenames: Vec<&String> = generated.keys().collect();
    filenames.sort();
    let mut mismatches = Vec::new();
    for filename in filenames {
        let actual = &generated[filename];
        let snapshot_path = snapshot_dir.join(filename);
        if !snapshot_path.exists() {
            mismatches.push(format!("  missing snapshot: {filename}"));
            continue;
        }
        let expected = fs::read_to_string(&snapshot_path).unwrap_or_else(|error| {
            panic!(
                "failed to read snapshot {}: {error}",
                snapshot_path.display()
            )
        });
        if *actual != expected {
            mismatches.push(format!(
                "  differs: {filename} ({})",
                first_diff_summary(&expected, actual)
            ));
        }
    }
    if let Ok(entries) = fs::read_dir(snapshot_dir) {
        let mut extras = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if extensions.iter().any(|ext| name.ends_with(ext)) && !generated.contains_key(&name) {
                extras.push(name);
            }
        }
        extras.sort();
        for name in extras {
            mismatches.push(format!("  extra snapshot not generated: {name}"));
        }
    }
    if !mismatches.is_empty() {
        panic!(
            "Snapshot mismatch for {label}!\n{}\n\n\
             To update, run:\n  \
             UPDATE_SNAPSHOTS=1 cargo test -p dynwinrt-codegen --test winrt_py python_snapshots",
            mismatches.join("\n")
        );
    }
}

#[test]
fn snapshot_string_map_py_and_pyi() {
    let Some(winmd_path) = common::resolve_windows_winmd() else {
        return;
    };
    let winmd = winmd_path.to_str().expect("Unicode Windows.winmd path");
    let closure = resolve_closure(winmd, "Windows.Foundation.Collections", "StringMap")
        .expect("Windows.Foundation.Collections.StringMap");
    let context = snapshot_context(&closure);
    let index_context = packaged_snapshot_context(&closure);
    let shared_iids = HashSet::new();

    let mut generated_py = HashMap::new();
    let mut generated_pyi = HashMap::new();
    for iface in &closure.interfaces {
        let stem = to_snake_case_filename(&iface.name);
        generated_py.insert(
            format!("{stem}.py"),
            python::generate_interface(&context, iface),
        );
        generated_pyi.insert(
            format!("{stem}.pyi"),
            python_stub::generate_interface_stub(&context, iface),
        );
    }
    for class in &closure.classes {
        let stem = to_snake_case_filename(&class.name);
        generated_py.insert(
            format!("{stem}.py"),
            python::generate_class(&context, class, &shared_iids),
        );
        generated_pyi.insert(
            format!("{stem}.pyi"),
            python_stub::generate_class_stub(&context, class, &shared_iids),
        );
    }
    for en in &closure.enums {
        if let TypeMeta::Enum { name, .. } = en {
            let stem = to_snake_case_filename(name);
            if let Some(code) = python::generate_enum(&context, en) {
                generated_py.insert(format!("{stem}.py"), code);
            }
            if let Some(stub) = python_stub::generate_enum_stub(&context, en) {
                generated_pyi.insert(format!("{stem}.pyi"), stub);
            }
        }
    }
    for st in &closure.structs {
        if let TypeMeta::Struct { name, .. } = st {
            let stem = to_snake_case_filename(name);
            if let Some(code) = python::generate_struct(&context, st) {
                generated_py.insert(format!("{stem}.py"), code);
            }
            if let Some(stub) = python_stub::generate_struct_stub(&context, st) {
                generated_pyi.insert(format!("{stem}.pyi"), stub);
            }
        }
    }
    generated_py.insert(
        "__init__.py".to_string(),
        python::generate_index(
            &index_context,
            &closure.classes,
            &closure.interfaces,
            &closure.enums,
        ),
    );
    generated_pyi.insert(
        "__init__.pyi".to_string(),
        python_stub::generate_index_stub(
            &index_context,
            &closure.classes,
            &closure.interfaces,
            &closure.enums,
        ),
    );

    let string_map_py = generated_py
        .get("string_map.py")
        .expect("generated string_map.py");
    assert!(string_map_py.contains("DynWinRTType.parameterized("));
    assert!(string_map_py.contains("IID_IMap_String_String"));
    assert!(string_map_py.contains("IID_IIterable_IKeyValuePair_String_String"));
    assert!(string_map_py.contains("IID_IObservableMap_String_String"));
    assert!(string_map_py.contains("def on_map_changed("));
    assert!(string_map_py.contains("def subscribe_map_changed("));
    assert!(string_map_py.contains("def once_map_changed("));
    assert!(string_map_py.contains("def off_map_changed("));

    let string_map_pyi = generated_pyi
        .get("string_map.pyi")
        .expect("generated string_map.pyi");
    assert!(string_map_pyi.contains("MutableMapping[str, str]"));
    assert!(string_map_pyi.contains("MapChangedEventHandler_String_StringCallable"));

    let snapshots_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots");
    assert_snapshot_dir(
        &snapshots_root.join("string_map_py"),
        &generated_py,
        &[".py"],
        "Windows.Foundation.Collections.StringMap .py",
    );
    assert_snapshot_dir(
        &snapshots_root.join("string_map_pyi"),
        &generated_pyi,
        &[".pyi"],
        "Windows.Foundation.Collections.StringMap .pyi",
    );
}

#[test]
fn snapshot_device_watcher_py_and_pyi() {
    let Some(winmd_path) = common::resolve_windows_winmd() else {
        return;
    };
    let winmd = winmd_path.to_str().expect("Unicode Windows.winmd path");
    let closure = resolve_closure(winmd, "Windows.Devices.Enumeration", "DeviceWatcher")
        .expect("Windows.Devices.Enumeration.DeviceWatcher");
    let context = snapshot_context(&closure);
    let shared_iids = HashSet::new();

    let class = closure
        .classes
        .iter()
        .find(|class| class.name == "DeviceWatcher")
        .expect("DeviceWatcher class");
    let py = python::generate_class(&context, class, &shared_iids);
    let pyi = python_stub::generate_class_stub(&context, class, &shared_iids);

    for event in [
        "added",
        "updated",
        "removed",
        "enumeration_completed",
        "stopped",
    ] {
        assert!(
            py.contains(&format!("def on_{event}(")),
            "missing on_{event} in device_watcher.py"
        );
        assert!(
            py.contains(&format!("def off_{event}(")),
            "missing off_{event} in device_watcher.py"
        );
        assert!(
            pyi.contains(&format!("def subscribe_{event}(")),
            "missing subscribe_{event} in device_watcher.pyi"
        );
    }
    assert!(py.contains("EventRegistrationToken"));
    assert!(py.contains("IID_IDeviceWatcher2"));
    assert!(pyi.contains("def get_background_trigger("));

    let generated = HashMap::from([
        ("device_watcher.py".to_string(), py),
        ("device_watcher.pyi".to_string(), pyi),
    ]);
    let snapshot_dir =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots/device_watcher_py");
    assert_snapshot_dir(
        &snapshot_dir,
        &generated,
        &[".py", ".pyi"],
        "Windows.Devices.Enumeration.DeviceWatcher .py/.pyi",
    );
}

#[test]
fn snapshot_composition_color_brush_py_and_pyi() {
    let Some(winmd_path) = common::resolve_windows_winmd() else {
        return;
    };
    let winmd = winmd_path.to_str().expect("Unicode Windows.winmd path");
    let closure = resolve_closure(winmd, "Windows.UI.Composition", "CompositionColorBrush")
        .expect("Windows.UI.Composition.CompositionColorBrush");
    let context = snapshot_context(&closure);
    let shared_iids = HashSet::new();

    let class = closure
        .classes
        .iter()
        .find(|class| class.name == "CompositionColorBrush")
        .expect("CompositionColorBrush class");
    let py = python::generate_class(&context, class, &shared_iids);
    let pyi = python_stub::generate_class_stub(&context, class, &shared_iids);

    // Multi-level ancestor flattening: CompositionColorBrush -> CompositionBrush -> CompositionObject
    assert!(py.contains("IID_ICompositionColorBrush"));
    assert!(py.contains("IID_ICompositionObject"));
    assert!(py.contains("IID_ICompositionObject5"));
    assert!(py.contains("IID_IAnimationObject"));
    assert!(py.contains("IID_IClosable"));
    assert!(
        pyi.contains("class _CompositionColorBrushIdentity(_CompositionBrushIdentity, Protocol):")
    );
    assert!(pyi.contains("def start_animation("));
    assert!(pyi.contains("def __enter__(self) -> Self: ..."));

    let generated = HashMap::from([
        ("composition_color_brush.py".to_string(), py),
        ("composition_color_brush.pyi".to_string(), pyi),
    ]);
    let snapshot_dir =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots/composition_color_brush_py");
    assert_snapshot_dir(
        &snapshot_dir,
        &generated,
        &[".py", ".pyi"],
        "Windows.UI.Composition.CompositionColorBrush .py/.pyi",
    );
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "{prefix}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("create dir");
    for entry in fs::read_dir(src).expect("read dir") {
        let entry = entry.expect("dir entry");
        let name = entry.file_name();
        if name == "__pycache__" || name == ".gitignore" {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst.join(&name);
        if entry.file_type().expect("file type").is_dir() {
            copy_dir_recursive(&src_path, &dst_path);
        } else {
            fs::copy(&src_path, &dst_path).expect("copy file");
        }
    }
}

/// Stage a self-contained copy of `bindings/py/python/dynwinrt` plus
/// `bindings/py/dynwinrt.pyi` (as `dynwinrt/__init__.pyi`) in `dest` so
/// `mypy --strict --no-site-packages` and `pyright` resolve the exact tracked
/// runtime stubs without requiring a prebuilt wheel in site-packages.
fn stage_python_runtime_stubs(dest: &Path) {
    let py_root = common::python_binding_stubs_dir();
    let src_pkg = py_root.join("python").join("dynwinrt");
    let dst_pkg = dest.join("dynwinrt");
    copy_dir_recursive(&src_pkg, &dst_pkg);
    fs::copy(py_root.join("dynwinrt.pyi"), dst_pkg.join("__init__.pyi"))
        .expect("copy dynwinrt.pyi as dynwinrt/__init__.pyi into staged runtime stub root");
}

#[test]
fn snapshot_targets_typecheck_with_mypy_strict_and_pyright_when_available() {
    let Some(winmd_path) = common::resolve_windows_winmd() else {
        return;
    };
    let mypy = common::resolve_mypy();
    let pyright = common::resolve_pyright();
    if mypy.is_none() && pyright.is_none() {
        return;
    }

    let temp = TempDir::new("dynwinrt-py-snapshot-typecheck");
    let targets = [
        (
            "string_map_pkg",
            "Windows.Foundation.Collections",
            "StringMap",
        ),
        (
            "device_watcher_pkg",
            "Windows.Devices.Enumeration",
            "DeviceWatcher",
        ),
        (
            "brush_pkg",
            "Windows.UI.Composition",
            "CompositionColorBrush",
        ),
    ];
    for (pkg, namespace, class_name) in targets {
        let out_dir = temp.0.join(pkg);
        let output = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
            .args([
                "generate",
                "--winmd",
                winmd_path.to_str().unwrap(),
                "--namespace",
                namespace,
                "--class-name",
                class_name,
                "--lang",
                "py",
                "--output",
            ])
            .arg(&out_dir)
            .output()
            .expect("invoke dynwinrt-codegen");
        assert!(
            output.status.success(),
            "failed to generate {namespace}.{class_name}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let consumer_path = temp.0.join("consumer.py");
    fs::write(
        &consumer_path,
        r#"from typing import assert_type
from dynwinrt import DynWinRTValue
from string_map_pkg.windows.foundation.collections import (
    IMapChangedEventArgs_String,
    IObservableMap_String_String,
    StringMap,
)
from device_watcher_pkg.windows.devices.enumeration import (
    DeviceInformation,
    DeviceWatcher,
    DeviceWatcherEventKind,
    DeviceWatcherStatus,
)
from brush_pkg.windows.ui.composition import (
    CompositionAnimation,
    CompositionColorBrush,
)

def use_string_map() -> None:
    m = StringMap()
    m["a"] = "b"
    assert_type(m["a"], str)
    assert_type(m.size, int)
    def on_changed(sender: IObservableMap_String_String, args: IMapChangedEventArgs_String) -> None:
        _ = (sender.size, args.key)
    token = m.on_map_changed(on_changed)
    assert_type(token, DynWinRTValue)
    m.off_map_changed(token)
    unsub = m.subscribe_map_changed(on_changed)
    unsub()

def use_device_watcher(watcher: DeviceWatcher) -> None:
    assert_type(watcher.status, DeviceWatcherStatus)
    def on_added(sender: DeviceWatcher, info: DeviceInformation) -> None:
        _ = (sender.status, info.id)
    token = watcher.on_added(on_added)
    watcher.off_added(token)
    _ = watcher.get_background_trigger([DeviceWatcherEventKind.Add])

def use_brush(brush: CompositionColorBrush, anim: CompositionAnimation) -> None:
    with brush as active:
        active.start_animation("Color", anim)
        active.stop_animation("Color")
        _ = active.compositor
"#,
    )
    .unwrap();

    let invalid_path = temp.0.join("invalid.py");
    fs::write(
        &invalid_path,
        r#"# pyright: strict
from string_map_pkg.windows.foundation.collections import StringMap
from device_watcher_pkg.windows.devices.enumeration import DeviceWatcher
from brush_pkg.windows.ui.composition import CompositionColorBrush

def bad(watcher: DeviceWatcher, brush: CompositionColorBrush) -> None:
    m = StringMap()
    m.insert("k", 123)
    watcher.off_added("not-a-token")
    brush.start_animation("Color", 456)
"#,
    )
    .unwrap();

    let packages: Vec<PathBuf> = targets
        .iter()
        .map(|(pkg, _, _)| common::python_package_dir(&temp.0.join(pkg)))
        .collect();
    let stubs_dir = temp.0.join("runtime_stubs");
    stage_python_runtime_stubs(&stubs_dir);

    let mut search_paths =
        std::env::split_paths(&common::python_fixture_search_path(&temp.0)).collect::<Vec<_>>();
    search_paths.push(stubs_dir.clone());
    let mypy_path = std::env::join_paths(&search_paths).unwrap();

    if let Some(python_exe) = mypy {
        let cache_dir = temp.0.join(".mypy_cache");
        let output = Command::new(&python_exe)
            .args([
                "-m",
                "mypy",
                "--strict",
                "--no-site-packages",
                "--no-incremental",
                "--no-pretty",
                "--show-error-codes",
                "--cache-dir",
            ])
            .arg(&cache_dir)
            .args(&packages)
            .arg(&consumer_path)
            .current_dir(&temp.0)
            .env_remove("PYTHONPATH")
            .env("MYPYPATH", &mypy_path)
            .output()
            .expect("run mypy --strict on Python snapshot targets");
        assert!(
            output.status.success(),
            "mypy --strict failed on snapshot targets:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );

        let neg_output = Command::new(&python_exe)
            .args([
                "-m",
                "mypy",
                "--strict",
                "--no-site-packages",
                "--no-incremental",
                "--no-pretty",
                "--show-error-codes",
                "--cache-dir",
            ])
            .arg(temp.0.join(".mypy_cache_neg"))
            .arg(&invalid_path)
            .current_dir(&temp.0)
            .env_remove("PYTHONPATH")
            .env("MYPYPATH", &mypy_path)
            .output()
            .expect("run mypy --strict negative check");
        let neg_diag = format!(
            "{}\n{}",
            String::from_utf8_lossy(&neg_output.stdout),
            String::from_utf8_lossy(&neg_output.stderr)
        );
        assert!(
            !neg_output.status.success(),
            "mypy --strict unexpectedly accepted invalid consumer:\n{neg_diag}"
        );
        for expected in [
            "invalid.py:8:",
            "invalid.py:9:",
            "invalid.py:10:",
            "[arg-type]",
            "DynWinRTValue",
            "[call-overload]",
        ] {
            assert!(
                neg_diag.contains(expected),
                "expected mypy diagnostic `{expected}` in:\n{neg_diag}"
            );
        }
    }

    if let Some(pyright_exe) = pyright {
        let mut include = vec!["consumer.py".to_string()];
        for pkg_dir in &packages {
            let rel = pkg_dir
                .strip_prefix(&temp.0)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            include.push(format!("{rel}/**/*.pyi"));
        }
        let stubs_config = temp.0.join("pyrightconfig.json");
        fs::write(
            &stubs_config,
            serde_json::json!({
                "typeCheckingMode": "strict",
                "reportUnusedImport": "none",
                "reportPrivateUsage": "none",
                "extraPaths": search_paths,
                "include": include,
            })
            .to_string(),
        )
        .unwrap();
        let output = Command::new(&pyright_exe)
            .args(["--project", stubs_config.to_str().unwrap()])
            .current_dir(&temp.0)
            .env_remove("PYTHONPATH")
            .output()
            .expect("run pyright strict on Python snapshot stubs");
        assert!(
            output.status.success(),
            "pyright strict failed on snapshot stubs:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );

        let neg_output = Command::new(&pyright_exe)
            .arg(&invalid_path)
            .current_dir(&temp.0)
            .env_remove("PYTHONPATH")
            .output()
            .expect("run pyright negative check");
        let neg_diag = format!(
            "{}\n{}",
            String::from_utf8_lossy(&neg_output.stdout),
            String::from_utf8_lossy(&neg_output.stderr)
        );
        assert!(
            !neg_output.status.success(),
            "pyright unexpectedly accepted invalid consumer:\n{neg_diag}"
        );
        for expected in [
            "invalid.py:8:",
            "invalid.py:9:",
            "invalid.py:10:",
            "reportArgumentType",
            "CompositionAnimationLike",
            "DynWinRTValue",
        ] {
            assert!(
                neg_diag.contains(expected),
                "expected pyright diagnostic `{expected}` in:\n{neg_diag}"
            );
        }
    }
}
