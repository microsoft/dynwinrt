// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::common;

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use dynwinrt_codegen::codegen::python::{self, PythonProjectionContext};
use dynwinrt_codegen::codegen::python_stub;
use dynwinrt_codegen::meta::{
    self, ClassMeta, InterfaceMeta, MethodMeta, ParamDirection, ParamMeta,
};
use dynwinrt_codegen::types::{EnumMember, TypeIdentity, TypeIdentityKind, TypeMeta};
use dynwinrt_codegen::xml_doc::DocTable;

static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new(prefix: &str) -> Self {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("target")
            .join(format!(
                "{prefix}-{}-{}",
                std::process::id(),
                NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
            ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn diagnostics(output: &std::process::Output) -> String {
    format!(
        "status: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn stage_runtime_stubs(fixture: &Fixture) -> PathBuf {
    let stub_root = fixture.0.join("_dynwinrt_stubs");
    let pkg_dir = stub_root.join("dynwinrt");
    fs::create_dir_all(&pkg_dir).unwrap();
    let py_dir = common::python_binding_stubs_dir();
    let py_pkg = py_dir.join("python").join("dynwinrt");
    for entry in fs::read_dir(&py_pkg).unwrap() {
        let entry = entry.unwrap();
        let src = entry.path();
        if !src.is_file() {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == "py.typed" || name_str.ends_with(".py") || name_str.ends_with(".pyi") {
            fs::copy(&src, pkg_dir.join(&name)).unwrap();
        }
    }
    fs::copy(py_dir.join("dynwinrt.pyi"), pkg_dir.join("__init__.pyi")).unwrap();
    fs::copy(py_dir.join("dynwinrt.pyi"), pkg_dir.join("dynwinrt.pyi")).unwrap();
    stub_root
}

fn fixture_stub_paths(fixture: &Fixture) -> Vec<PathBuf> {
    let mut paths =
        std::env::split_paths(&common::python_fixture_search_path(&fixture.0)).collect::<Vec<_>>();
    paths.push(stage_runtime_stubs(fixture));
    paths
}

fn run_mypy_and_pyright(
    fixture: &Fixture,
    packages: &[&str],
    consumer: &str,
    expected_errors: usize,
) {
    assert_eq!(expected_errors, 0);
    run_mypy_and_pyright_pair(fixture, packages, consumer, None);
}

fn run_mypy_and_pyright_pair(
    fixture: &Fixture,
    packages: &[&str],
    positive_consumer: &str,
    negative: Option<(&str, usize)>,
) {
    let consumer_path = fixture.0.join("consumer.py");
    fs::write(&consumer_path, positive_consumer).unwrap();
    let negative_path = negative.map(|(source, _)| {
        let path = fixture.0.join("consumer_negative.py");
        fs::write(&path, source).unwrap();
        path
    });
    let search_paths = fixture_stub_paths(fixture);
    let mypy_path = std::env::join_paths(&search_paths).unwrap();
    let cache = fixture.0.join(".mypy_cache");

    if let Some(python) = common::resolve_mypy() {
        let mut cmd = Command::new(&python);
        cmd.args([
            "-m",
            "mypy",
            "--strict",
            "--no-incremental",
            "--no-pretty",
            "--cache-dir",
        ])
        .arg(&cache)
        .env("MYPYPATH", &mypy_path)
        .env_remove("PYTHONPATH");
        for pkg in packages {
            cmd.arg(common::python_fixture_package(&fixture.0.join(pkg)));
        }
        cmd.arg(&consumer_path);
        if let Some(neg) = negative_path.as_deref() {
            cmd.arg(neg);
        }
        let output = cmd.output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        if let Some((_, expected_errors)) = negative {
            assert!(
                !output.status.success(),
                "mypy unexpectedly passed:\n{}",
                diagnostics(&output)
            );
            let mut negative_errors = 0usize;
            let mut unexpected = Vec::new();
            for line in stdout.lines().filter(|l| l.contains(": error:")) {
                if line.contains("consumer_negative.py:") {
                    negative_errors += 1;
                } else {
                    unexpected.push(line);
                }
            }
            assert!(
                unexpected.is_empty(),
                "mypy reported errors outside consumer_negative.py:\n{}\nfull output:\n{}",
                unexpected.join("\n"),
                diagnostics(&output)
            );
            assert!(
                negative_errors >= expected_errors,
                "expected at least {expected_errors} mypy errors in consumer_negative.py, got {negative_errors}:\n{stdout}"
            );
        } else {
            assert!(
                output.status.success(),
                "mypy failed:\n{}",
                diagnostics(&output)
            );
        }
    }

    if let Some(pyright) = common::resolve_pyright() {
        let mut include = vec!["consumer.py".to_string()];
        if negative.is_some() {
            include.push("consumer_negative.py".to_string());
        }
        for pkg in packages {
            let pkg_dir = common::python_fixture_package(&fixture.0.join(pkg));
            let rel = pkg_dir
                .strip_prefix(&fixture.0)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            include.push(format!("{rel}/**/*.pyi"));
        }
        let cfg = fixture.0.join("pyrightconfig.json");
        fs::write(
            &cfg,
            serde_json::json!({
                "include": include,
                "extraPaths": search_paths,
                "reportIncompatibleMethodOverride": "error",
            })
            .to_string(),
        )
        .unwrap();
        let mut cmd = Command::new(&pyright);
        cmd.arg("--project").arg(&cfg).env_remove("PYTHONPATH");
        if negative.is_some() {
            cmd.arg("--outputjson");
        }
        let output = cmd.output().unwrap();
        if negative.is_some() {
            assert!(
                !output.status.success(),
                "pyright unexpectedly passed:\n{}",
                diagnostics(&output)
            );
            let parsed: serde_json::Value =
                serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
                    panic!(
                        "failed to parse pyright JSON output ({err}):\n{}",
                        diagnostics(&output)
                    )
                });
            let mut negative_errors = 0usize;
            let mut unexpected = Vec::new();
            for diag in parsed["generalDiagnostics"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|d| d["severity"].as_str() == Some("error"))
            {
                let file = diag["file"].as_str().unwrap_or("");
                if Path::new(file).file_name().and_then(|n| n.to_str())
                    == Some("consumer_negative.py")
                {
                    negative_errors += 1;
                } else {
                    unexpected.push(diag.to_string());
                }
            }
            assert!(
                unexpected.is_empty(),
                "pyright reported errors outside consumer_negative.py:\n{}",
                unexpected.join("\n")
            );
            assert!(
                negative_errors > 0,
                "pyright reported zero errors in consumer_negative.py:\n{}",
                diagnostics(&output)
            );
        } else {
            assert!(
                output.status.success(),
                "pyright failed:\n{}",
                diagnostics(&output)
            );
        }
    }
}

fn run_python_script(fixture: &Fixture, script: &str) {
    let python = common::resolve_python();
    let probe = Command::new(&python)
        .args(["-c", "from dynwinrt import AsyncStatus"])
        .output()
        .unwrap();
    if !probe.status.success() {
        eprintln!(
            "Skipping runtime Python execution: matching dynwinrt wheel not installed in {}",
            python.display()
        );
        return;
    }
    let script_path = fixture.0.join("run_check.py");
    fs::write(&script_path, script).unwrap();
    let output = Command::new(&python)
        .arg(&script_path)
        .env("PYTHONPATH", common::python_fixture_search_path(&fixture.0))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "Python runtime check failed:\n{}",
        diagnostics(&output)
    );
}

#[test]
fn c13_ipropertyset_projects_mutable_mapping_and_works_at_runtime() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        return;
    };
    let fixture = Fixture::new("w32-c13");
    let pkg = fixture.0.join("sdk");
    let output = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--class-name",
            "Windows.Foundation.Collections.IPropertySet,Windows.Foundation.Collections.PropertySet,Windows.Foundation.Collections.ValueSet,Windows.Storage.ApplicationData,Windows.Foundation.Uri",
            "--lang",
            "py",
            "--output",
        ])
        .arg(&pkg)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", diagnostics(&output));

    let pkg_dir = common::python_package_dir(&pkg);
    let ips_py =
        fs::read_to_string(pkg_dir.join("windows__foundation__collections__i_property_set.py"))
            .unwrap();
    let ips_pyi =
        fs::read_to_string(pkg_dir.join("windows__foundation__collections__i_property_set.pyi"))
            .unwrap();
    assert!(ips_py.contains("IObservableMap_String_Object"), "{ips_py}");
    assert!(ips_py.contains("_dynwinrt_map_dispatch"), "{ips_py}");
    assert!(
        ips_py.contains("_property_set_obj = obj.cast(IID_IPropertySet)"),
        "{ips_py}"
    );
    assert!(
        ips_pyi.contains("class IPropertySetLike(_IPropertySetIdentity, Protocol):"),
        "{ips_pyi}"
    );
    assert!(
        ips_pyi
            .contains("class IPropertySet(_IPropertySetIdentity, IObservableMap_String_Object):"),
        "{ips_pyi}"
    );

    // Confirm JS IPropertySet generation still succeeds cleanly alongside Python C13.
    let js_ips_dir = fixture.0.join("ips_js");
    let js_ips_out = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--class-name",
            "Windows.Foundation.Collections.IPropertySet",
            "--lang",
            "js",
            "--output",
        ])
        .arg(&js_ips_dir)
        .output()
        .unwrap();
    assert!(js_ips_out.status.success(), "{}", diagnostics(&js_ips_out));
    let js_collections = js_ips_dir
        .join("windows")
        .join("foundation")
        .join("collections");
    assert!(js_collections.join("IPropertySet.js").is_file());

    run_mypy_and_pyright_pair(
        &fixture,
        &["sdk"],
        r#"from collections.abc import Mapping, MutableMapping
from typing import assert_type
from dynwinrt import DynWinRTValue
from dynwinrt.values import MutableObjectValueView, object_value_view
from sdk._typing import _DynWinRTObjectReturn
from sdk.windows.foundation import Uri
from sdk.windows.foundation.collections import IPropertySet, PropertySet, ValueSet
from sdk.windows__foundation__collections__i_property_set import IPropertySetLike
from sdk.windows.storage import ApplicationData

def accept_like(props: IPropertySetLike) -> int:
    return len(props)

def check_valid(ps: IPropertySet, concrete: PropertySet, valueset: ValueSet, uri: Uri, raw: DynWinRTValue) -> None:
    mm: MutableMapping[str, _DynWinRTObjectReturn] = ps
    m: Mapping[str, _DynWinRTObjectReturn] = ps
    assert_type(ps["k"], _DynWinRTObjectReturn)
    ps["k"] = uri
    ps["r"] = raw
    ps["s"] = "auto-boxed"
    ps["n"] = None
    del ps["k"]
    _ = len(ps)
    _ = "k" in ps
    _ = list(ps.keys())
    _ = list(ps.values())
    _ = list(ps.items())
    _ = ps.get("k")
    ps.update({"a": uri}, b=raw)
    ps.clear()
    _ = ps.lookup("k")
    _ = ps.insert("k", uri)
    _ = ps.size
    _ = ps.has_key("k")
    ps.remove("k")
    unsub = ps.subscribe_map_changed(lambda sender, args: None)
    unsub()
    view: MutableObjectValueView[str] = object_value_view(ps)
    _ = view
    _ = accept_like(ps)
    _ = accept_like(concrete)
    _ = accept_like(valueset)
    _ = mm
    _ = m
    _ = ApplicationData
"#,
        Some((
            r#"from sdk.windows.foundation import Uri
from sdk.windows.foundation.collections import IPropertySet
from sdk.windows__foundation__collections__i_property_set import IPropertySetLike

def accept_like(props: IPropertySetLike) -> None:
    pass

def check_invalid(ps: IPropertySet, uri: Uri) -> None:
    ps[42] = uri
    ps["k"] = 42
    accept_like(uri)
    accept_like({})
"#,
            4,
        )),
    );

    run_python_script(
        &fixture,
        r#"from collections.abc import MutableMapping
from dynwinrt import to_winrt_object, unbox_object
from dynwinrt.values import object_value_view
from sdk.windows.foundation import Uri
from sdk.windows.foundation.collections import IPropertySet, PropertySet, ValueSet

for factory in (PropertySet, ValueSet):
    concrete = factory()
    iface = concrete.as_interface(IPropertySet)
    assert isinstance(iface, IPropertySet)
    assert isinstance(iface, MutableMapping)
    events = []
    unsub = iface.subscribe_map_changed(lambda sender, args: events.append(args.key))
    iface["greeting"] = to_winrt_object("hello")
    assert len(iface) == 1
    assert "greeting" in iface
    assert unbox_object(iface["greeting"]) == "hello"
    assert list(iface) == ["greeting"]
    assert list(iface.keys()) == ["greeting"]
    assert len(list(iface.values())) == 1
    assert len(list(iface.items())) == 1
    assert unbox_object(iface.get("greeting")) == "hello"
    assert iface.get("missing") is None
    iface.update({"count": to_winrt_object(7)})
    assert unbox_object(iface["count"]) == 7
    view = object_value_view(iface)
    assert view["greeting"] == "hello"
    view["nested"] = 42
    assert unbox_object(iface["nested"]) == 42
    del iface["count"]
    assert "count" not in iface
    iface.clear()
    assert len(iface) == 0
    unsub()
    assert "greeting" in events

# Passing an object that does not implement IPropertySet fails closed with E_NOINTERFACE.
uri = Uri("https://example.com")
try:
    IPropertySet(uri._obj)
except OSError:
    pass
else:
    raise AssertionError("expected OSError when wrapping non-IPropertySet")
"#,
    );
}

#[test]
fn b04_intflag_uses_boundary_keep_and_preserves_unknown_bits() {
    let flags = TypeMeta::Enum {
        namespace: "Synthetic".into(),
        name: "AccessFlags".into(),
        underlying: Box::new(TypeMeta::U32),
        members: vec![
            EnumMember {
                name: "None".into(),
                value: 0,
                doc: None,
            },
            EnumMember {
                name: "Read".into(),
                value: 1,
                doc: None,
            },
            EnumMember {
                name: "Write".into(),
                value: 2,
                doc: None,
            },
        ],
        is_flags: true,
        doc: None,
        deprecated: None,
    };
    let plain = TypeMeta::Enum {
        namespace: "Synthetic".into(),
        name: "Mode".into(),
        underlying: Box::new(TypeMeta::I32),
        members: vec![EnumMember {
            name: "Default".into(),
            value: 0,
            doc: None,
        }],
        is_flags: false,
        doc: None,
        deprecated: None,
    };
    let ctx = PythonProjectionContext::standalone([flags.type_identity(), plain.type_identity()])
        .unwrap();
    let flags_py = python::generate_enum(&ctx, &flags).unwrap();
    let flags_pyi = python_stub::generate_enum_stub(&ctx, &flags).unwrap();
    let plain_py = python::generate_enum(&ctx, &plain).unwrap();
    let plain_pyi = python_stub::generate_enum_stub(&ctx, &plain).unwrap();

    assert!(flags_py.contains("from enum import IntFlag, KEEP"));
    assert!(flags_py.contains("class AccessFlags(IntFlag, boundary=KEEP):"));
    assert!(flags_pyi.contains("from enum import IntFlag, KEEP"));
    assert!(flags_pyi.contains("class AccessFlags(IntFlag, boundary=KEEP):"));
    assert!(!plain_py.contains("KEEP") && plain_py.contains("class Mode(IntEnum):"));
    assert!(!plain_pyi.contains("KEEP") && plain_pyi.contains("class Mode(IntEnum):"));

    let fixture = Fixture::new("w32-b04");
    let pkg = fixture.0.join("enums");
    fs::create_dir_all(&pkg).unwrap();
    fs::write(
        pkg.join("__init__.py"),
        "from .access_flags import AccessFlags\n",
    )
    .unwrap();
    fs::write(
        pkg.join("__init__.pyi"),
        "from .access_flags import AccessFlags as AccessFlags\n",
    )
    .unwrap();
    fs::write(pkg.join("access_flags.py"), &flags_py).unwrap();
    fs::write(pkg.join("access_flags.pyi"), &flags_pyi).unwrap();

    run_mypy_and_pyright(
        &fixture,
        &["enums"],
        r#"from typing import assert_type
from enums import AccessFlags

combined: AccessFlags = AccessFlags.Read | AccessFlags.Write
unknown: AccessFlags = AccessFlags(int(AccessFlags.Read) | 0x40000000)
assert_type(combined, AccessFlags)
assert_type(unknown, AccessFlags)
"#,
        0,
    );

    run_python_script(
        &fixture,
        r#"from enums import AccessFlags

val = AccessFlags(int(AccessFlags.Read) | 0x40000000)
assert int(val) == (1 | 0x40000000)
assert AccessFlags.Read in val
assert AccessFlags.Write not in val
assert (val & 0x40000000) == 0x40000000
"#,
    );
}

#[test]
fn b07_and_a13_pure_struct_namespace_numerics_and_ergonomics() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        return;
    };
    let winmd_str = winmd.to_str().unwrap();

    // 1. Verify parse_structs excludes API contract markers and HResult
    let foundation_structs = meta::parse_structs(winmd_str, "Windows.Foundation").unwrap();
    let foundation_names: HashSet<String> = foundation_structs
        .iter()
        .filter_map(|t| match t {
            TypeMeta::Struct { name, .. } => Some(name.clone()),
            _ => None,
        })
        .collect();
    assert!(foundation_names.contains("Point"));
    assert!(foundation_names.contains("Size"));
    assert!(foundation_names.contains("Rect"));
    assert!(!foundation_names.contains("HResult"));
    assert!(!foundation_names.contains("FoundationContract"));
    assert!(!foundation_names.contains("UniversalApiContract"));

    let numeric_structs = meta::parse_structs(winmd_str, "Windows.Foundation.Numerics").unwrap();
    let numeric_names: HashSet<String> = numeric_structs
        .iter()
        .filter_map(|t| match t {
            TypeMeta::Struct { name, .. } => Some(name.clone()),
            _ => None,
        })
        .collect();
    for expected in [
        "Vector2",
        "Vector3",
        "Vector4",
        "Matrix3x2",
        "Matrix4x4",
        "Quaternion",
        "Plane",
        "Rational",
    ] {
        assert!(
            numeric_names.contains(expected),
            "missing {expected} in {numeric_names:?}"
        );
    }

    // 2. Generate pure-struct namespace Windows.Foundation.Numerics via CLI (--lang py + --emit-wheel)
    let fixture = Fixture::new("w32-a13");
    let pkg = fixture.0.join("numerics");
    let output = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args([
            "generate",
            "--winmd",
            winmd_str,
            "--namespace",
            "Windows.Foundation.Numerics",
            "--lang",
            "py",
            "--emit-wheel",
            "--output",
        ])
        .arg(&pkg)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", diagnostics(&output));
    assert!(pkg.join("dist").is_dir());

    // Also verify --class-name for a standalone struct works for Python
    let single = fixture.0.join("single_struct");
    let single_out = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args([
            "generate",
            "--winmd",
            winmd_str,
            "--class-name",
            "Windows.Foundation.Numerics.Plane",
            "--lang",
            "py",
            "--output",
        ])
        .arg(&single)
        .output()
        .unwrap();
    assert!(single_out.status.success(), "{}", diagnostics(&single_out));

    // Verify JS stays safe/non-breaking on pure-struct namespace
    let js_out = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args([
            "generate",
            "--winmd",
            winmd_str,
            "--namespace",
            "Windows.Foundation.Numerics",
            "--lang",
            "js",
            "--output",
        ])
        .arg(fixture.0.join("numerics_js"))
        .output()
        .unwrap();
    assert!(js_out.status.success(), "{}", diagnostics(&js_out));

    run_mypy_and_pyright_pair(
        &fixture,
        &["numerics"],
        r#"import copy
import sys
from typing import assert_type
from numerics.windows.foundation.numerics import (
    Matrix3x2,
    Matrix4x4,
    Plane,
    Quaternion,
    Rational,
    Vector2,
    Vector3,
    Vector4,
)

v = Vector3(1.0, 2.0, 3.0)
match v:
    case Vector3(x, y, z):
        assert_type(x, float)
        assert_type(y, float)
        assert_type(z, float)

v2 = v.__replace__(y=9.0)
assert_type(v2, Vector3)
if sys.version_info >= (3, 13):
    v3 = copy.replace(v, z=10.0)
    assert_type(v3, Vector3)

p = Plane(normal=v, d=4.0)
match p:
    case Plane(normal, d):
        assert_type(normal, Vector3)
        assert_type(d, float)
p2 = p.__replace__(d=5.0)
assert_type(p2, Plane)
if sys.version_info >= (3, 13):
    p3 = copy.replace(p, d=6.0)
    assert_type(p3, Plane)

_ = (Vector2(), Vector4(), Matrix3x2(), Matrix4x4(), Quaternion(), Rational(3, 4))
"#,
        Some((
            r#"from numerics.windows.foundation.numerics import Vector3

v = Vector3(1.0, 2.0, 3.0)
_ = v.__replace__(missing=1.0)
_ = v.__replace__(x="bad")
_ = v.__replace__(1.0)
"#,
            3,
        )),
    );

    run_python_script(
        &fixture,
        r#"import copy
import sys
from numerics import Vector2, Vector3, Vector4, Matrix3x2, Matrix4x4, Quaternion, Plane, Rational
from numerics.windows.foundation.numerics.vector3 import pack_vector3, unpack_vector3
from numerics.windows.foundation.numerics.plane import pack_plane, unpack_plane

v = Vector3(1.0, 2.0, 3.0)
assert Vector3.__match_args__ == ("x", "y", "z")
match v:
    case Vector3(x, y, z):
        assert (x, y, z) == (1.0, 2.0, 3.0)
    case _:
        raise AssertionError("pattern match failed")

v2 = v.__replace__(y=9.0)
assert v2 == Vector3(1.0, 9.0, 3.0)
assert v == Vector3(1.0, 2.0, 3.0)
if sys.version_info >= (3, 13):
    assert copy.replace(v, y=9.0) == v2

try:
    v.__replace__(nope=1.0)
except TypeError as exc:
    assert "nope" in str(exc)
else:
    raise AssertionError("expected TypeError for unknown field")

packed = pack_vector3(v2)
assert unpack_vector3(packed.to_value()) == v2

plane = Plane(normal=v2, d=7.5)
plane2 = plane.__replace__(d=-2.0)
assert plane2 == Plane(normal=v2, d=-2.0)
if sys.version_info >= (3, 13):
    assert copy.replace(plane, d=-2.0) == plane2
assert unpack_plane(pack_plane(plane2).to_value()) == plane2

r = Rational(numerator=60000, denominator=1001)
assert r.__replace__(numerator=30000) == Rational(30000, 1001)
if sys.version_info >= (3, 13):
    assert copy.replace(r, numerator=30000) == Rational(30000, 1001)
_ = (Vector2(), Vector4(), Matrix3x2(), Matrix4x4(), Quaternion())
"#,
    );
}

#[test]
fn b20_nullable_reference_arrays_round_trip_and_typecheck() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        return;
    };
    let fixture = Fixture::new("w32-b20");
    let pkg = fixture.0.join("sdk");
    let output = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--class-name",
            "Windows.Foundation.Uri,Windows.Foundation.WwwFormUrlDecoder",
            "--lang",
            "py",
            "--output",
        ])
        .arg(&pkg)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", diagnostics(&output));

    // Also test synthetic interface with RuntimeClass[], Interface[], Object[], IReference<i32>[], unknown ref[]
    let uri = TypeMeta::RuntimeClass {
        namespace: "Windows.Foundation".into(),
        name: "Uri".into(),
        default_interface: Some(Box::new(TypeMeta::Interface {
            namespace: "Windows.Foundation".into(),
            name: "IUriRuntimeClass".into(),
            iid: "9e365e57-48b2-4160-956f-c7385120bbfc".into(),
        })),
    };
    let unknown_iface = TypeMeta::Interface {
        namespace: "Unknown".into(),
        name: "IMissing".into(),
        iid: "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".into(),
    };
    let iface = InterfaceMeta {
        namespace: "Synthetic".into(),
        name: "IArrayOps".into(),
        iid: "12345678-1234-1234-1234-123456789abc".into(),
        methods: vec![
            MethodMeta {
                name: "AcceptUris".into(),
                raw_name: "AcceptUris".into(),
                vtable_index: 6,
                params: vec![ParamMeta {
                    name: "uris".into(),
                    typ: TypeMeta::Array(Box::new(uri.clone())),
                    direction: ParamDirection::In,
                }],
                ..Default::default()
            },
            MethodMeta {
                name: "ReturnUnknowns".into(),
                raw_name: "ReturnUnknowns".into(),
                vtable_index: 7,
                return_type: Some(TypeMeta::Array(Box::new(unknown_iface))),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let ctx =
        PythonProjectionContext::standalone([iface.type_identity(), uri.type_identity()]).unwrap();
    let py = python::generate_interface(&ctx, &iface);
    let pyi = python_stub::generate_interface_stub(&ctx, &iface);
    assert!(
        py.contains(
            "_dynwinrt_collection_item(item, lambda item: getattr(item, '_obj', item), True, 'array element')"
        ),
        "{py}"
    );
    assert!(
        py.contains("[None if v.is_null() else v for v in (_s_IArrayOps[7] or _m_IArrayOps(7)).invoke(self._obj, []).as_array().to_values()]"),
        "{py}"
    );
    assert!(
        pyi.contains(
            "def accept_uris(self, uris: DynWinRTArray | Sequence[UriLike | None]) -> None: ..."
        ),
        "{pyi}"
    );
    assert!(
        pyi.contains("def return_unknowns(self) -> list[DynWinRTValue | None]: ..."),
        "{pyi}"
    );

    run_mypy_and_pyright(
        &fixture,
        &["sdk"],
        r#"from typing import assert_type
from sdk.windows.foundation import IWwwFormUrlDecoderEntry, WwwFormUrlDecoder

decoder = WwwFormUrlDecoder("a=1&b=2")
entries = decoder.get_many(0, [None, None])
assert_type(entries, list[IWwwFormUrlDecoderEntry | None])
"#,
        0,
    );

    run_python_script(
        &fixture,
        r#"from dynwinrt import DynWinRTType, WinGUID
from dynwinrt.dynwinrt import _dynwinrt_array
from sdk.windows.foundation import Uri, WwwFormUrlDecoder
from sdk._runtime import _dynwinrt_collection_item

decoder = WwwFormUrlDecoder("a=1&b=2")
entries = decoder.get_many(0, [None, None])
assert [(e.name, e.value) for e in entries if e is not None] == [("a", "1"), ("b", "2")]

uri = Uri("https://example.com")
iid_uri = WinGUID.parse("9e365e57-48b2-4160-956f-c7385120bbfc")
elem_ty = DynWinRTType.runtime_class("Windows.Foundation.Uri", DynWinRTType.interface(iid_uri))
arr_val = _dynwinrt_array(
    [uri, None],
    lambda item: _dynwinrt_collection_item(
        item, lambda item: getattr(item, "_obj", item).cast(iid_uri), True, "array element"
    ),
    elem_ty,
    False,
)
vals = arr_val.as_array().to_values()
assert len(vals) == 2
assert not vals[0].is_null()
assert vals[1].is_null()
"#,
    );
}

#[test]
fn b25_deprecated_emits_pep702_in_stubs_and_runtime_for_311_to_315() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        return;
    };
    let winmd_str = winmd.to_str().unwrap();

    // 1. Verify WinMD [DeprecatedAttribute] extraction directly from Windows.winmd
    let user = meta::parse_class(winmd_str, "Windows.System", "User")
        .unwrap()
        .expect("User metadata");
    let has_dep = user
        .all_interfaces()
        .flat_map(|i| i.methods.iter())
        .any(|m| m.deprecated.is_some());
    assert!(
        has_dep,
        "expected at least one WinMD DeprecatedAttribute member on Windows.System.User"
    );

    // Verify xml_doc does not erase WinMD deprecation when XML has summary only
    let mut class_with_winmd_dep = ClassMeta {
        namespace: "Synthetic".into(),
        name: "LegacyWidget".into(),
        full_name: "Synthetic.LegacyWidget".into(),
        deprecated: Some("Use ModernWidget instead.".into()),
        default_interface: Some(InterfaceMeta {
            namespace: "Synthetic".into(),
            name: "ILegacyWidget".into(),
            iid: "11111111-2222-3333-4444-555555555555".into(),
            methods: vec![
                MethodMeta {
                    name: "get_OldProp".into(),
                    raw_name: "get_OldProp".into(),
                    vtable_index: 6,
                    return_type: Some(TypeMeta::I32),
                    is_property_getter: true,
                    deprecated: Some("Use new_prop instead.".into()),
                    ..Default::default()
                },
                MethodMeta {
                    name: "DoOld".into(),
                    raw_name: "Do".into(),
                    vtable_index: 7,
                    params: vec![ParamMeta {
                        name: "x".into(),
                        typ: TypeMeta::I32,
                        direction: ParamDirection::In,
                    }],
                    deprecated: Some("Pass str instead.".into()),
                    ..Default::default()
                },
                MethodMeta {
                    name: "DoNew".into(),
                    raw_name: "Do".into(),
                    vtable_index: 8,
                    params: vec![ParamMeta {
                        name: "x".into(),
                        typ: TypeMeta::String,
                        direction: ParamDirection::In,
                    }],
                    ..Default::default()
                },
                MethodMeta {
                    name: "AllOldOne".into(),
                    raw_name: "AllOld".into(),
                    vtable_index: 9,
                    params: vec![ParamMeta {
                        name: "x".into(),
                        typ: TypeMeta::I32,
                        direction: ParamDirection::In,
                    }],
                    deprecated: Some("AllOld is deprecated.".into()),
                    ..Default::default()
                },
                MethodMeta {
                    name: "AllOldTwo".into(),
                    raw_name: "AllOld".into(),
                    vtable_index: 10,
                    params: vec![ParamMeta {
                        name: "x".into(),
                        typ: TypeMeta::String,
                        direction: ParamDirection::In,
                    }],
                    deprecated: Some("AllOld is deprecated.".into()),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }),
        ..Default::default()
    };
    let xml_fixture = Fixture::new("w32-b25-xml");
    let fake_winmd = xml_fixture.0.join("Synthetic.winmd");
    fs::write(
        xml_fixture.0.join("Synthetic.xml"),
        r#"<doc><members><member name="T:Synthetic.LegacyWidget"><summary>Widget summary</summary></member></members></doc>"#,
    )
    .unwrap();
    let xml = DocTable::load_from_winmd_paths(&[fake_winmd.to_string_lossy().into_owned()]);
    xml.apply_to_class(&mut class_with_winmd_dep);
    assert_eq!(class_with_winmd_dep.doc.as_deref(), Some("Widget summary"));
    assert_eq!(
        class_with_winmd_dep.deprecated.as_deref(),
        Some("Use ModernWidget instead.")
    );

    let dep_enum = TypeMeta::Enum {
        namespace: "Synthetic".into(),
        name: "OldMode".into(),
        underlying: Box::new(TypeMeta::I32),
        members: vec![EnumMember {
            name: "A".into(),
            value: 1,
            doc: None,
        }],
        is_flags: false,
        doc: None,
        deprecated: Some("Use NewMode.".into()),
    };
    let dep_flags = TypeMeta::Enum {
        namespace: "Synthetic".into(),
        name: "OldFlags".into(),
        underlying: Box::new(TypeMeta::U32),
        members: vec![EnumMember {
            name: "Read".into(),
            value: 1,
            doc: None,
        }],
        is_flags: true,
        doc: None,
        deprecated: Some("Use NewFlags.".into()),
    };
    let dep_iface = InterfaceMeta {
        namespace: "Synthetic".into(),
        name: "IOldService".into(),
        iid: "99999999-8888-7777-6666-555555555555".into(),
        deprecated: Some("Use INewService.".into()),
        ..Default::default()
    };
    let dep_iface_type = TypeMeta::Interface {
        namespace: "Synthetic".into(),
        name: "IOldService".into(),
        iid: "99999999-8888-7777-6666-555555555555".into(),
    };
    let live_provider = InterfaceMeta {
        namespace: "Synthetic".into(),
        name: "ILiveProvider".into(),
        iid: "aaaaaaaa-bbbb-cccc-dddd-111111111111".into(),
        methods: vec![
            MethodMeta {
                name: "GetMode".into(),
                raw_name: "GetMode".into(),
                vtable_index: 6,
                return_type: Some(dep_enum.clone()),
                ..Default::default()
            },
            MethodMeta {
                name: "GetModes".into(),
                raw_name: "GetModes".into(),
                vtable_index: 7,
                return_type: Some(TypeMeta::Array(Box::new(dep_enum.clone()))),
                ..Default::default()
            },
            MethodMeta {
                name: "GetFlags".into(),
                raw_name: "GetFlags".into(),
                vtable_index: 8,
                return_type: Some(dep_flags.clone()),
                ..Default::default()
            },
            MethodMeta {
                name: "GetService".into(),
                raw_name: "GetService".into(),
                vtable_index: 9,
                return_type: Some(dep_iface_type.clone()),
                ..Default::default()
            },
            MethodMeta {
                name: "GetServices".into(),
                raw_name: "GetServices".into(),
                vtable_index: 10,
                return_type: Some(TypeMeta::Array(Box::new(dep_iface_type))),
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    let ctx = PythonProjectionContext::packaged([
        TypeIdentity::named(TypeIdentityKind::Class, "Synthetic", "LegacyWidget"),
        dep_enum.type_identity(),
        dep_flags.type_identity(),
        dep_iface.type_identity(),
        live_provider.type_identity(),
    ])
    .unwrap();
    let cls_py = python::generate_class(&ctx, &class_with_winmd_dep, &HashSet::new());
    let cls_pyi = python_stub::generate_class_stub(&ctx, &class_with_winmd_dep, &HashSet::new());
    let enum_py = python::generate_enum(&ctx, &dep_enum).unwrap();
    let enum_pyi = python_stub::generate_enum_stub(&ctx, &dep_enum).unwrap();
    let flags_py = python::generate_enum(&ctx, &dep_flags).unwrap();
    let flags_pyi = python_stub::generate_enum_stub(&ctx, &dep_flags).unwrap();
    let dep_iface_py = python::generate_interface(&ctx, &dep_iface);
    let dep_iface_pyi = python_stub::generate_interface_stub(&ctx, &dep_iface);
    let provider_py = python::generate_interface(&ctx, &live_provider);
    let provider_pyi = python_stub::generate_interface_stub(&ctx, &live_provider);

    assert!(
        provider_py.contains(
            "_dynwinrt_resolve_24_synthetic__i_old_service_IOldService()._from_native(_value)"
        ),
        "{provider_py}"
    );

    assert!(
        cls_py
            .contains("@_dynwinrt_deprecated(\"Use ModernWidget instead.\")\nclass LegacyWidget("),
        "{cls_py}"
    );
    assert!(
        cls_py.contains(
            "@_property\n    @_dynwinrt_deprecated(\"Use new_prop instead.\")\n    def old_prop("
        ),
        "{cls_py}"
    );
    assert!(
        cls_py
            .contains("@_dynwinrt_deprecated(\"Pass str instead.\", stacklevel=2)\n    def _do_7("),
        "{cls_py}"
    );
    assert!(
        cls_py.contains("@_dynwinrt_deprecated(\"AllOld is deprecated.\")\n    def all_old("),
        "{cls_py}"
    );
    assert!(
        cls_py
            .contains("all_old_one = _dynwinrt_deprecated(\"AllOld is deprecated.\")(_all_old_9)"),
        "{cls_py}"
    );
    assert!(
        cls_py
            .contains("all_old_two = _dynwinrt_deprecated(\"AllOld is deprecated.\")(_all_old_10)"),
        "{cls_py}"
    );
    assert!(
        cls_pyi
            .contains("@_dynwinrt_deprecated(\"Use ModernWidget instead.\")\nclass LegacyWidget("),
        "{cls_pyi}"
    );
    assert!(cls_pyi.contains("@builtins.property\n    @_dynwinrt_deprecated(\"Use new_prop instead.\")\n    def old_prop("), "{cls_pyi}");
    assert!(
        cls_pyi.contains(
            "@overload\n    @_dynwinrt_deprecated(\"Pass str instead.\")\n    def do(self, x: int)"
        ),
        "{cls_pyi}"
    );
    assert!(
        enum_py.contains("@_dynwinrt_deprecated(\"Use NewMode.\")\nclass OldMode(IntEnum):"),
        "{enum_py}"
    );
    assert!(
        enum_pyi.contains("@_dynwinrt_deprecated(\"Use NewMode.\")\nclass OldMode(IntEnum):"),
        "{enum_pyi}"
    );

    // 2. Write packaged module and verify mypy --strict on BOTH --python-version 3.11 and 3.13 + pyright + runtime warnings
    let fixture = Fixture::new("w32-b25");
    let pkg = fixture.0.join("dep_pkg");
    fs::create_dir_all(&pkg).unwrap();
    fs::write(pkg.join("__init__.py"), "").unwrap();
    fs::write(pkg.join("__init__.pyi"), "").unwrap();
    fs::write(
        pkg.join("_runtime.py"),
        python::generate_runtime_support_module(),
    )
    .unwrap();
    fs::write(
        pkg.join("_runtime.pyi"),
        python_stub::generate_runtime_support_stub(),
    )
    .unwrap();
    fs::write(
        pkg.join("_typing.pyi"),
        python_stub::generate_typing_support_module(),
    )
    .unwrap();
    fs::write(
        pkg.join("_implementation_types.pyi"),
        python_stub::generate_implementation_pair_types(&[]),
    )
    .unwrap();
    fs::write(pkg.join("synthetic__legacy_widget.py"), &cls_py).unwrap();
    fs::write(pkg.join("synthetic__legacy_widget.pyi"), &cls_pyi).unwrap();
    fs::write(pkg.join("synthetic__old_mode.py"), &enum_py).unwrap();
    fs::write(pkg.join("synthetic__old_mode.pyi"), &enum_pyi).unwrap();
    fs::write(pkg.join("synthetic__old_flags.py"), &flags_py).unwrap();
    fs::write(pkg.join("synthetic__old_flags.pyi"), &flags_pyi).unwrap();
    fs::write(pkg.join("synthetic__i_old_service.py"), &dep_iface_py).unwrap();
    fs::write(pkg.join("synthetic__i_old_service.pyi"), &dep_iface_pyi).unwrap();
    fs::write(pkg.join("synthetic__i_live_provider.py"), &provider_py).unwrap();
    fs::write(pkg.join("synthetic__i_live_provider.pyi"), &provider_pyi).unwrap();

    run_mypy_and_pyright(
        &fixture,
        &["dep_pkg"],
        r#"from dep_pkg.synthetic__legacy_widget import LegacyWidget
from dep_pkg.synthetic__old_mode import OldMode

def use(w: LegacyWidget) -> tuple[int, OldMode]:
    w.do("new")
    return (w.old_prop, OldMode.A)
"#,
        0,
    );

    // Also explicitly verify mypy --strict --python-version 3.11 accepts _typing.pyi
    if let Some(python) = common::resolve_mypy() {
        let mypy_path = std::env::join_paths(fixture_stub_paths(&fixture)).unwrap();
        let output = Command::new(&python)
            .args([
                "-m",
                "mypy",
                "--strict",
                "--python-version",
                "3.11",
                "--no-incremental",
                "--cache-dir",
            ])
            .arg(fixture.0.join(".mypy_311"))
            .env("MYPYPATH", &mypy_path)
            .env_remove("PYTHONPATH")
            .arg(&pkg)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "mypy --python-version 3.11 failed:\n{}",
            diagnostics(&output)
        );
    }

    // Verify runtime warnings AND exercise the Python 3.11/3.12 fallback path directly
    run_python_script(
        &fixture,
        r#"import sys
import warnings
from dep_pkg.synthetic__old_mode import OldMode
from dep_pkg.synthetic__legacy_widget import LegacyWidget

assert OldMode.__deprecated__ == "Use NewMode."
assert LegacyWidget.__deprecated__ == "Use ModernWidget instead."
assert LegacyWidget.all_old.__deprecated__ == "AllOld is deprecated."
assert LegacyWidget.all_old_one.__deprecated__ == "AllOld is deprecated."
assert LegacyWidget.all_old_two.__deprecated__ == "AllOld is deprecated."
with warnings.catch_warnings(record=True) as caught:
    warnings.simplefilter("always")
    assert OldMode(1) is OldMode.A
assert any(issubclass(w.category, DeprecationWarning) and "Use NewMode." in str(w.message) for w in caught)

# Non-deprecated internal decoding of deprecated enums (scalar, array, unknown-bit IntFlag)
# and deprecated interfaces (scalar, array) must NOT emit DeprecationWarning even under -W error.
from dep_pkg.synthetic__old_flags import OldFlags
from dep_pkg.synthetic__i_old_service import IOldService
from dep_pkg.synthetic__i_live_provider import ILiveProvider
import dep_pkg.synthetic__i_live_provider as live_mod
from dep_pkg._runtime import _dynwinrt_enum, _dynwinrt_wrap_values
from dynwinrt import DynWinRTArray, DynWinRTValue

class _FakeMethod:
    def __init__(self, result):
        self._result = result
    def invoke(self, _obj, _args):
        return self._result

class _FakeIfaceReg:
    def __init__(self, results):
        self._results = results
    def method(self, slot):
        return _FakeMethod(self._results[slot])

class _DummyObj:
    def __init__(self):
        self._released = False
    def is_null(self):
        return False
    def cast(self, _iid):
        return self
    def release(self):
        self._released = True

fake_native = _DummyObj()
fake_arr_objs = _DummyObj()
class _FakeObjArrayVal:
    def as_array(self):
        class _Arr:
            def to_values(self):
                return [fake_arr_objs, DynWinRTValue.null_value()]
        return _Arr()

live_mod._c_ILiveProvider = _FakeIfaceReg({
    6: DynWinRTValue.from_i32(1),
    7: DynWinRTArray.from_i32_values([1, 99]).to_value(),
    8: DynWinRTValue.from_u32(1 | 0x40000000),
    9: fake_native,
    10: _FakeObjArrayVal(),
})
provider = object.__new__(ILiveProvider)
provider._obj = DynWinRTValue.null_value()

with warnings.catch_warnings():
    warnings.simplefilter("error", DeprecationWarning)
    assert provider.get_mode() is OldMode.A
    assert provider.get_modes() == [OldMode.A, 99]
    decoded_flags = provider.get_flags()
    assert isinstance(decoded_flags, OldFlags)
    assert int(decoded_flags) == (1 | 0x40000000)
    assert OldFlags.Read in decoded_flags
    svc = provider.get_service()
    assert isinstance(svc, IOldService)
    svcs = provider.get_services()
    assert len(svcs) == 2 and isinstance(svcs[0], IOldService) and svcs[1] is None
    assert _dynwinrt_enum("synthetic__old_mode", "OldMode", 1) is OldMode.A
    assert _dynwinrt_wrap_values("synthetic__i_old_service", "IOldService", [DynWinRTValue.null_value()]) == [None]

# Public direct construction of deprecated enum/flags/interface still emits DeprecationWarning.
with warnings.catch_warnings(record=True) as direct_caught:
    warnings.simplefilter("always")
    assert OldFlags(1 | 0x40000000) == decoded_flags
    _ = IOldService(fake_native)
direct_msgs = [str(w.message) for w in direct_caught if issubclass(w.category, DeprecationWarning)]
assert "Use NewFlags." in direct_msgs and "Use INewService." in direct_msgs, direct_msgs

# Verify deprecated constructible class emits a single warning (not duplicated by _from_native)
from dep_pkg._runtime import _ProjectedBase, _dynwinrt_deprecated
from dynwinrt import DynWinRTValue

@_dynwinrt_deprecated("Deprecated constructible")
class DepConstructible(_ProjectedBase):
    def __new__(cls, *args, **kwargs):
        if len(args) == 1 and not kwargs and isinstance(args[0], DynWinRTValue):
            return super().__new__(cls, args[0])
        if cls is DepConstructible and not args and not kwargs:
            return cls._from_native(DynWinRTValue.from_i32(1))
        return super().__new__(cls)

with warnings.catch_warnings(record=True) as ctor_caught:
    warnings.simplefilter("always")
    inst = DepConstructible()
assert isinstance(inst, DepConstructible)
dep_msgs = [str(w.message) for w in ctor_caught if issubclass(w.category, DeprecationWarning)]
assert dep_msgs == ["Deprecated constructible"], f"expected single warning, got {dep_msgs!r}"

# Directly exercise the <3.13 stdlib-free fallback class from the wheel.
import pathlib
runtime_src = pathlib.Path(sys.modules["dynwinrt._projection_v1"].__file__).read_text(encoding="utf-8")
ns = {}
# Force the else branch by disabling the >=3.13 guard
patched = runtime_src.replace(
    "elif sys.version_info >= (3, 13):",
    "elif False:",
)
exec(compile(patched, "_runtime_311_sim.py", "exec"), ns)
fallback_dep = ns["_dynwinrt_deprecated"]

@fallback_dep("fallback class")
class FClass:
    def __init__(self, x):
        self.x = x

@fallback_dep("fallback fn")
def ffn(x):
    return x + 1

assert FClass.__deprecated__ == "fallback class"
assert ffn.__deprecated__ == "fallback fn"
with warnings.catch_warnings(record=True) as caught_fb:
    warnings.simplefilter("always")
    inst = FClass(5)
    assert inst.x == 5
    assert ffn(2) == 3
msgs = [str(w.message) for w in caught_fb if issubclass(w.category, DeprecationWarning)]
assert "fallback class" in msgs and "fallback fn" in msgs
"#,
    );
}

#[test]
fn e06_async_info_properties_typecheck_strictly() {
    let fixture = Fixture::new("w32-e06");
    run_mypy_and_pyright_pair(
        &fixture,
        &[],
        r#"from typing import assert_type
from dynwinrt import AsyncStatus, WinRTAsync, WinRTCoroutine, WinRTCoroutineWithProgress

def inspect_ops(
    a: WinRTAsync[int],
    b: WinRTCoroutine[str],
    c: WinRTCoroutineWithProgress[bytes, int],
) -> tuple[int, AsyncStatus, int]:
    assert_type(a.id, int)
    assert_type(a.status, AsyncStatus)
    assert_type(a.error_code, int)
    assert_type(b.id, int)
    assert_type(b.status, AsyncStatus)
    assert_type(b.error_code, int)
    assert_type(c.id, int)
    assert_type(c.status, AsyncStatus)
    assert_type(c.error_code, int)
    status_as_int: int = b.status
    _ = status_as_int
    return (a.id, a.status, a.error_code)
"#,
        Some((
            r#"from dynwinrt import AsyncStatus, WinRTCoroutine

def mutate_invalid(op: WinRTCoroutine[str]) -> None:
    op.id = 1
    op.status = AsyncStatus.Completed
    op.error_code = 0
"#,
            3,
        )),
    );
}
