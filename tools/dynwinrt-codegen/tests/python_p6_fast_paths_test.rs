// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg(windows)]

mod common;

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use dynwinrt_codegen::codegen::python::{self, PythonProjectionContext};
use dynwinrt_codegen::meta::{ClassMeta, InterfaceMeta, MethodMeta};
use dynwinrt_codegen::types::{TypeIdentity, TypeIdentityKind, TypeMeta};

static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "dynwinrt-p6-{tag}-{}-{}",
            std::process::id(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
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

fn run_python(python: &Path, script: &str, pythonpath: Option<&Path>) {
    let mut cmd = Command::new(python);
    cmd.arg("-B").arg("-c").arg(script);
    if let Some(path) = pythonpath {
        cmd.env("PYTHONPATH", path);
    }
    let output = cmd.output().expect("spawn python");
    assert!(
        output.status.success(),
        "python failed (exit {:?}):\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

#[test]
fn lazy_registration_and_slot_cache_avoid_ifoo_ifoom_collisions() {
    let ifoo = InterfaceMeta {
        name: "IFoo".into(),
        namespace: "Contoso".into(),
        iid: "11111111-1111-1111-1111-111111111111".into(),
        methods: vec![MethodMeta {
            name: "get_Alpha".into(),
            raw_name: "get_Alpha".into(),
            vtable_index: 6,
            return_type: Some(TypeMeta::I32),
            is_property_getter: true,
            ..Default::default()
        }],
        ..Default::default()
    };
    let ifoom = InterfaceMeta {
        name: "IFooM".into(),
        namespace: "Contoso".into(),
        iid: "22222222-2222-2222-2222-222222222222".into(),
        methods: vec![MethodMeta {
            name: "get_Beta".into(),
            raw_name: "get_Beta".into(),
            vtable_index: 6,
            return_type: Some(TypeMeta::String),
            is_property_getter: true,
            ..Default::default()
        }],
        ..Default::default()
    };
    let class = ClassMeta {
        name: "Dual".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.Dual".into(),
        is_sealed: true,
        default_interface: Some(ifoo),
        required_interfaces: vec![ifoom],
        ..Default::default()
    };

    let py = common::generate_class(
        &class,
        &HashSet::from(["Dual".to_string()]),
        &HashSet::new(),
        &HashSet::new(),
    );

    // Pairwise-disjoint lazy registration symbols for IFoo vs IFooM.
    for expected in [
        "_c_IFoo = None",
        "_s_IFoo = [None] * 7",
        "def _get_IFoo():",
        "def _m_IFoo(slot):",
        "_c_IFooM = None",
        "_s_IFooM = [None] * 7",
        "def _get_IFooM():",
        "def _m_IFooM(slot):",
        "(_s_IFoo[6] or _m_IFoo(6)).get_i32(self._obj)",
        "(_s_IFooM[6] or _m_IFooM(6)).get_string_on_iid(self._obj, IID_IFooM)",
    ] {
        assert!(py.contains(expected), "missing `{expected}` in:\n{py}");
    }
    // Never eagerly register interfaces at module import time.
    assert!(
        !py.lines()
            .any(|line| line.starts_with("_IFoo = ") || line.starts_with("_IFooM = ")),
        "must not emit eager module-level interface registrations:\n{py}"
    );

    // Execute generated module against a counting stub runtime: import must perform
    // 0 registrations, calling alpha registers only IFoo and caches slot 6, and
    // calling beta registers IFooM independently.
    let fixture = Fixture::new("lazy-slots");
    let pkg = fixture.0.join("dualsdk");
    fs::create_dir_all(&pkg).unwrap();
    fs::write(pkg.join("__init__.py"), "").unwrap();
    fs::write(pkg.join("dual.py"), &py).unwrap();

    let script = format!(
        r#"
import sys, types
sys.path.insert(0, r"{root}")

reg_calls = []
method_calls = []

class FakeHandle:
    def __init__(self, iface_name, slot):
        self.iface_name = iface_name
        self.slot = slot
    def get_i32(self, obj):
        return 42
    def get_string_on_iid(self, obj, iid):
        return f"beta:{{iid}}"

class FakeReg:
    def __init__(self, name):
        self.name = name
    def add_method(self, name, sig):
        return self
    def method(self, slot):
        method_calls.append((self.name, slot))
        return FakeHandle(self.name, slot)

class FakeType:
    @staticmethod
    def register_interface(name, iid):
        reg_calls.append(name)
        return FakeReg(name)
    @staticmethod
    def i32_type(): return "i32"
    @staticmethod
    def hstring(): return "str"

class FakeSig:
    def add_out(self, t): return self

class FakeBase:
    pass

rt = types.ModuleType("dualsdk._runtime")
rt.TYPE_CHECKING = False
rt.WinGUID = types.SimpleNamespace(parse=lambda s: s)
rt.DynWinRTType = FakeType
rt.DynWinRTMethodSig = FakeSig
rt.DynWinRTValue = object
rt._RuntimeClassBase = FakeBase
rt._InterfaceBase = FakeBase
rt._dynwinrt_bind_method = lambda m: m
rt._property = property
sys.modules["dualsdk._runtime"] = rt

import dualsdk.dual as dual_mod
assert reg_calls == [], f"import must not register interfaces eagerly: {{reg_calls}}"
assert method_calls == [], f"import must not bind slots eagerly: {{method_calls}}"

inst = object.__new__(dual_mod.Dual)
inst._obj = object()

for _ in range(5):
    assert inst.alpha == 42
assert reg_calls == ["IFoo"], f"only IFoo should register lazily: {{reg_calls}}"
assert method_calls == [("IFoo", 6)], f"slot 6 must be cached after first call: {{method_calls}}"

for _ in range(5):
    assert inst.beta == "beta:22222222-2222-2222-2222-222222222222"
assert reg_calls == ["IFoo", "IFooM"], f"IFooM should register lazily on first use: {{reg_calls}}"
assert method_calls == [("IFoo", 6), ("IFooM", 6)], f"IFooM slot 6 must be cached: {{method_calls}}"
"#,
        root = fixture.0.display(),
    );
    run_python(&common::resolve_python(), &script, None);
}

#[test]
fn pre_p5_runtime_fallback_preserves_zero_overhead_on_p5_and_cleans_up_arg1_on_arg2_error() {
    let runtime_src = python::generate_runtime_support_module();
    let fixture = Fixture::new("pre-p5-fallback");
    let pkg = fixture.0.join("fbpkg");
    fs::create_dir_all(&pkg).unwrap();
    fs::write(pkg.join("__init__.py"), "").unwrap();
    fs::write(pkg.join("_runtime.py"), &runtime_src).unwrap();

    let script = format!(
        r#"
import sys, types
sys.path.insert(0, r"{root}")

releases = []

class FakeVal:
    def __init__(self, tag, payload=None):
        self.tag = tag
        self.payload = payload
        self.released = False
    def release(self):
        self.released = True
        releases.append(self.tag)
    def cast(self, iid):
        if iid == "FAIL_CAST":
            raise OSError("E_NOINTERFACE")
        return FakeVal(f"cast:{{self.tag}}:{{iid}}", self.payload)
    def to_string(self): return str(self.payload)
    def to_number(self): return int(self.payload)
    def to_u32(self): return int(self.payload)
    def to_i64(self): return int(self.payload)
    def to_u64(self): return int(self.payload)
    def to_f64(self): return float(self.payload)
    def to_bool(self): return bool(self.payload)
    @staticmethod
    def from_hstring(s):
        if s == "BOOM_ARG2":
            raise ValueError("bad arg2")
        return FakeVal(f"hstr:{{s}}", s)
    @staticmethod
    def from_i32(v): return FakeVal(f"i32:{{v}}", v)
    @staticmethod
    def from_u32(v): return FakeVal(f"u32:{{v}}", v)
    @staticmethod
    def from_i64(v): return FakeVal(f"i64:{{v}}", v)
    @staticmethod
    def from_u64(v): return FakeVal(f"u64:{{v}}", v)
    @staticmethod
    def from_f32(v): return FakeVal(f"f32:{{v}}", v)
    @staticmethod
    def from_f64(v): return FakeVal(f"f64:{{v}}", v)
    @staticmethod
    def from_bool(v): return FakeVal(f"bool:{{v}}", v)
    @staticmethod
    def activation_factory(name):
        return FakeVal(f"base_factory:{{name}}")

class PreP5Method:
    def __init__(self, fn):
        self.fn = fn
    def invoke(self, obj, args):
        return self.fn(obj, args)
    def invoke_all(self, obj, args):
        return [self.fn(obj, args)]

# Build a fake pre-P5 dynwinrt module (no _cached_activation_factory, no _dynwinrt_projected_from_native_exact)
stub = types.ModuleType("dynwinrt")
stub._require_runtime_contract = lambda *a, **kw: None
stub.DynWinRTType = object
stub.DynWinRTMethodSig = object
stub.DynWinRTValue = FakeVal
stub.DynWinRTArray = object
stub.DynWinRTStruct = object
stub.DynWinRtDelegate = object
stub.DynWinRTOverrideInterface = object
stub.WinGUID = types.SimpleNamespace(parse=lambda s: s)
stub.DynWinRTInterfacePlan = object
stub.DynWinRTImplementationMethod = object
stub.DynWinRTImplementation = object
stub.DynWinRTImplementationDescriptor = object
stub.DynWinRTImplementationHandle = object

inner = types.ModuleType("dynwinrt.dynwinrt")
for n in [
    "_dynwinrt_array", "_dynwinrt_bind_overload", "_dynwinrt_datetime_to_ticks", "_dynwinrt_guid",
    "_dynwinrt_map", "_dynwinrt_new_vector", "_dynwinrt_ticks_to_datetime", "_dynwinrt_ticks_to_timedelta",
    "_dynwinrt_timedelta_to_ticks", "_dynwinrt_cache_projected", "_dynwinrt_projected_from_native",
    "_dynwinrt_track_projected", "_dynwinrt_uuid", "_dynwinrt_vector",
    "_dynwinrt_wrap_delegate_callback", "_active_projected_lifetime_scope",
]:
    setattr(inner, n, lambda *a, **kw: None)
stub.dynwinrt = inner
sys.modules["dynwinrt"] = stub
sys.modules["dynwinrt.dynwinrt"] = inner

import fbpkg._runtime as rt

# 1. Pre-P5 invoke_2_hstring must deterministically release arg 1 if arg 2 conversion throws.
releases.clear()
called = []
m2 = rt._dynwinrt_bind_method(PreP5Method(lambda obj, args: (called.append(args), FakeVal("res"))[1]))
try:
    m2.invoke_2_hstring(FakeVal("recv"), "arg1_ok", "BOOM_ARG2")
    raise AssertionError("expected ValueError from arg2")
except ValueError as exc:
    assert "bad arg2" in str(exc)
assert called == [], "invoke must not be called when arg2 conversion fails"
assert "hstr:arg1_ok" in releases, f"arg1 was leaked on arg2 error: {{releases}}"

# 2. Pre-P5 invoke_2_hstring releases both temps on success.
releases.clear()
res = m2.invoke_2_hstring(FakeVal("recv"), "a", "b")
assert res.tag == "res" and not res.released
assert "hstr:a" in releases and "hstr:b" in releases, releases

# 3. Pre-P5 get_string_on_iid releases both temporary cast and temporary result.
releases.clear()
mg = rt._dynwinrt_bind_method(PreP5Method(lambda obj, args: FakeVal("str_res", "hello")))
assert mg.get_string_on_iid(FakeVal("obj"), "IID_X") == "hello"
assert "str_res" in releases and "cast:obj:IID_X" in releases, releases

# 4. Pre-P5 set_i32 / invoke_hstring_to_str / invoke_obj_to_bool clean up temps.
releases.clear()
ms = rt._dynwinrt_bind_method(PreP5Method(lambda obj, args: FakeVal("bool_res", True)))
ms.set_i32(FakeVal("obj"), 7)
assert "i32:7" in releases
releases.clear()
assert ms.invoke_obj_to_bool(FakeVal("obj"), FakeVal("caller_owned")) is True
assert "bool_res" in releases and "caller_owned" not in releases

# 5. Pre-P5 _dynwinrt_cached_factory fallback releases uncast base factory on both success and cast error.
releases.clear()
fac = rt._dynwinrt_cached_factory("Windows.Foundation.Uri", "IID_FAC")
assert fac.tag == "cast:base_factory:Windows.Foundation.Uri:IID_FAC"
assert "base_factory:Windows.Foundation.Uri" in releases
releases.clear()
try:
    rt._dynwinrt_cached_factory("Windows.Foundation.Uri", "FAIL_CAST")
    raise AssertionError("expected OSError")
except OSError:
    pass
assert "base_factory:Windows.Foundation.Uri" in releases

# 6. Full P5 handle is returned directly with zero wrapper overhead.
class FullP5Handle:
    pass
for attr in rt._REQUIRED_METHOD_HANDLE_ATTRS:
    setattr(FullP5Handle, attr, lambda self, *a, **kw: None)
native = FullP5Handle()
bound = rt._dynwinrt_bind_method(native)
assert bound is native, "P5 method handle must bypass fallback wrapper"
bound2 = rt._dynwinrt_bind_method(FullP5Handle())
assert type(bound2) is FullP5Handle
"#,
        root = fixture.0.display(),
    );
    run_python(&common::resolve_python(), &script, None);
}

#[test]
fn pep562_lazy_namespace_init_skips_siblings_supports_star_import_and_passes_strict_typecheck_both_modes()
 {
    let Some(winmd) = common::resolve_windows_winmd() else {
        return;
    };
    let python = common::resolve_python();
    let mypy_python = common::resolve_mypy();
    let pyright = common::resolve_pyright();

    for no_pyi in [false, true] {
        let fixture = Fixture::new(if no_pyi {
            "pep562-no-pyi"
        } else {
            "pep562-pyi"
        });
        let project = fixture.0.join("uri_lazy_pkg");

        let mut cmd = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"));
        cmd.args(["generate", "--winmd"])
            .arg(&winmd)
            .args([
                "--namespace",
                "Windows.Foundation",
                "--class-name",
                "Uri",
                "--lang",
                "py",
                "--output",
            ])
            .arg(&project);
        if no_pyi {
            cmd.arg("--no-pyi");
        }
        let output = cmd.output().expect("run codegen");
        assert!(
            output.status.success(),
            "codegen failed (no_pyi={no_pyi}):\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );

        let src_dir = project.join("src");
        let pkg_dir = src_dir.join("uri_lazy_pkg");

        // Verify guarded TYPE_CHECKING structure on both root and namespace __init__.py.
        for rel in ["__init__.py", "windows/foundation/__init__.py"] {
            let init_src = fs::read_to_string(pkg_dir.join(rel)).unwrap();
            assert!(
                init_src.contains("import typing as _typing")
                    && init_src.contains("if _typing.TYPE_CHECKING:")
                    && init_src.contains("else:\n    def __getattr__(name: str) -> object:")
                    && init_src.contains("def __dir__() -> list[str]:")
                    && init_src.contains("_EXPORTS: dict[str, tuple[str, str]] = {"),
                "unexpected PEP 562 layout in {rel} (no_pyi={no_pyi}):\n{init_src}"
            );
        }

        // 1. Runtime check: importing Uri MUST NOT import sibling WwwFormUrlDecoder,
        //    `from ... import *` works via __all__ + __getattr__, __dir__() lists exports,
        //    and missing attributes raise AttributeError.
        let lazy_script = r#"
import sys
from uri_lazy_pkg.windows.foundation import Uri
assert "uri_lazy_pkg.windows.foundation.www_form_url_decoder" not in sys.modules
assert "uri_lazy_pkg.windows__foundation__www_form_url_decoder" not in sys.modules

import uri_lazy_pkg.windows.foundation as wf
names = dir(wf)
assert "Uri" in names and "WwwFormUrlDecoder" in names, names
try:
    _ = wf.DoesNotExistAtAll
    raise AssertionError("expected AttributeError")
except AttributeError:
    pass

ns = {}
exec("from uri_lazy_pkg.windows.foundation import *", ns)
assert ns["Uri"] is Uri
assert "WwwFormUrlDecoder" in ns
assert ns["WwwFormUrlDecoder"].__name__ == "WwwFormUrlDecoder"
"#;
        run_python(&python, lazy_script, Some(&src_dir));

        // 2. Live WinRT execution + exact-IID ProjectedLifetimeScope identity (a is b).
        let live_script = r#"
import dynwinrt as dw
from uri_lazy_pkg.windows.foundation import Uri, WwwFormUrlDecoder

with dw.RoApartment(), dw.projected_lifetime_scope():
    u1 = Uri.create_uri("https://example.com:8080/path?q=hello#frag")
    assert u1.host == "example.com"
    assert u1.port == 8080
    assert u1.suspicious is False
    assert u1.absolute_canonical_uri == "https://example.com:8080/path?q=hello#frag"
    assert str(u1) == "https://example.com:8080/path?q=hello#frag"
    assert u1.equals(u1) is True

    u_rel = Uri.create_with_relative_uri("https://example.com/a/", "b")
    assert u_rel.absolute_uri == "https://example.com/a/b"
    assert Uri.escape_component("hello world") == "hello%20world"
    assert Uri.unescape_component("hello%20world") == "hello world"

    combined = u1.combine_uri("/sub")
    assert combined is not None and combined.path == "/sub"

    # Sealed class with non-default _collection_obj (WwwFormUrlDecoder) works via _from_native_exact.
    qp = u1.query_parsed
    assert isinstance(qp, WwwFormUrlDecoder)
    assert qp.size == 1
    assert qp.get_first_value_by_name("q") == "hello"

    # ProjectedLifetimeScope identity preservation (a is b) through _from_native_exact.
    dup_native = u1._obj.cast(Uri._dynwinrt_default_iid)
    u1_again = Uri._from_native_exact(dup_native)
    assert u1_again is u1, "exact-IID wrapper must preserve ProjectedLifetimeScope identity (a is b)"
    assert dup_native.is_released(), "redundant native handle must be released on cache hit"

assert u1._obj.is_released(), "exact-IID wrapper native must be released on scope exit"
assert qp._obj.is_released() and qp._collection_obj.is_released()
"#;
        run_python(&python, live_script, Some(&src_dir));

        // 3. Positive + Negative strict mypy & pyright checks in BOTH .pyi and --no-pyi modes!
        let pos_consumer = fixture.0.join("pos_consumer.py");
        fs::write(
            &pos_consumer,
            r#"from typing import assert_type
from uri_lazy_pkg import Uri as RootUri
from uri_lazy_pkg.windows.foundation import Uri, WwwFormUrlDecoder

def check() -> None:
    u = Uri.create_uri("https://example.com:8080/path?q=1")
    assert_type(u, Uri)
    assert_type(RootUri.create_uri("https://example.com"), Uri)
    host: str = u.host
    port: int = u.port
    suspicious: bool = u.suspicious
    canon: str = u.absolute_canonical_uri
    eq: bool = u.equals(u)
    qp: WwwFormUrlDecoder | None = u.query_parsed
    _ = (host, port, suspicious, canon, eq, qp)
"#,
        )
        .unwrap();

        let neg_consumer = fixture.0.join("neg_consumer.py");
        fs::write(
            &neg_consumer,
            r#"import uri_lazy_pkg
import uri_lazy_pkg.windows.foundation as wf
from uri_lazy_pkg.windows.foundation import DefinitelyNotExported  # type: ignore[attr-defined]

_bad_root = uri_lazy_pkg.DefinitelyNotOnRoot
_bad_ns = wf.DefinitelyNotInNamespace
_ = (DefinitelyNotExported, _bad_root, _bad_ns)
"#,
        )
        .unwrap();

        let mypy_path = common::python_fixture_mypy_path(&project, true);
        if let Some(ref mypy_py) = mypy_python {
            let pos = Command::new(mypy_py)
                .args(["-m", "mypy", "--strict", "--follow-imports=silent"])
                .arg(&pos_consumer)
                .env("MYPYPATH", &mypy_path)
                .output()
                .expect("run mypy positive");
            assert!(
                pos.status.success(),
                "mypy --strict positive failed (no_pyi={no_pyi}):\n{}\n{}",
                String::from_utf8_lossy(&pos.stdout),
                String::from_utf8_lossy(&pos.stderr),
            );

            // Also check __init__.py files directly under mypy --strict!
            let init_check = Command::new(mypy_py)
                .args(["-m", "mypy", "--strict", "--follow-imports=silent"])
                .arg(pkg_dir.join("__init__.py"))
                .arg(pkg_dir.join("windows/foundation/__init__.py"))
                .env("MYPYPATH", &mypy_path)
                .output()
                .expect("run mypy on __init__.py");
            assert!(
                init_check.status.success(),
                "mypy --strict failed on PEP 562 __init__.py (no_pyi={no_pyi}):\n{}\n{}",
                String::from_utf8_lossy(&init_check.stdout),
                String::from_utf8_lossy(&init_check.stderr),
            );

            let neg = Command::new(mypy_py)
                .args(["-m", "mypy", "--strict", "--follow-imports=silent"])
                .arg(&neg_consumer)
                .env("MYPYPATH", &mypy_path)
                .output()
                .expect("run mypy negative");
            let neg_out = format!(
                "{}\n{}",
                String::from_utf8_lossy(&neg.stdout),
                String::from_utf8_lossy(&neg.stderr)
            );
            assert!(
                !neg.status.success()
                    && neg_out.contains("DefinitelyNotOnRoot")
                    && neg_out.contains("DefinitelyNotInNamespace"),
                "mypy --strict MUST reject missing attributes on PEP 562 __init__.py (no_pyi={no_pyi}):\n{neg_out}"
            );
        }

        if let Some(ref pr) = pyright {
            let mut extra_paths = vec![src_dir.clone(), common::python_binding_stubs_dir()];
            extra_paths.sort();
            fs::write(
                fixture.0.join("pyrightconfig.json"),
                serde_json::json!({
                    "typeCheckingMode": "strict",
                    "extraPaths": extra_paths,
                })
                .to_string(),
            )
            .unwrap();

            let pos = Command::new(pr)
                .arg("--project")
                .arg(fixture.0.join("pyrightconfig.json"))
                .arg(&pos_consumer)
                .output()
                .expect("run pyright positive");
            assert!(
                pos.status.success(),
                "pyright strict positive failed (no_pyi={no_pyi}):\n{}\n{}",
                String::from_utf8_lossy(&pos.stdout),
                String::from_utf8_lossy(&pos.stderr),
            );

            let init_pr = Command::new(pr)
                .arg("--project")
                .arg(fixture.0.join("pyrightconfig.json"))
                .arg(pkg_dir.join("__init__.py"))
                .arg(pkg_dir.join("windows/foundation/__init__.py"))
                .output()
                .expect("run pyright on __init__.py");
            assert!(
                init_pr.status.success(),
                "pyright strict failed on PEP 562 __init__.py (no_pyi={no_pyi}):\n{}\n{}",
                String::from_utf8_lossy(&init_pr.stdout),
                String::from_utf8_lossy(&init_pr.stderr),
            );

            let neg = Command::new(pr)
                .arg("--project")
                .arg(fixture.0.join("pyrightconfig.json"))
                .arg(&neg_consumer)
                .output()
                .expect("run pyright negative");
            let neg_out = format!(
                "{}\n{}",
                String::from_utf8_lossy(&neg.stdout),
                String::from_utf8_lossy(&neg.stderr)
            );
            assert!(
                !neg.status.success()
                    && neg_out.contains("DefinitelyNotOnRoot")
                    && neg_out.contains("DefinitelyNotInNamespace"),
                "pyright strict MUST reject missing attributes on PEP 562 __init__.py (no_pyi={no_pyi}):\n{neg_out}"
            );
        }
    }
}

#[test]
fn sealed_returns_use_from_native_exact_while_unsealed_and_object_keep_dynamic_projection() {
    let sealed_iid = "aaaaaaaa-1111-1111-1111-111111111111";
    let unsealed_iid = "bbbbbbbb-2222-2222-2222-222222222222";
    let consumer_iid = "cccccccc-3333-3333-3333-333333333333";

    let sealed_class = ClassMeta {
        name: "SealedItem".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.SealedItem".into(),
        is_sealed: true,
        default_interface: Some(InterfaceMeta {
            name: "ISealedItem".into(),
            namespace: "Contoso".into(),
            iid: sealed_iid.into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let unsealed_class = ClassMeta {
        name: "BasePanel".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.BasePanel".into(),
        is_sealed: false,
        default_interface: Some(InterfaceMeta {
            name: "IBasePanel".into(),
            namespace: "Contoso".into(),
            iid: unsealed_iid.into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let sealed_ty = TypeMeta::RuntimeClass {
        namespace: "Contoso".into(),
        name: "SealedItem".into(),
        default_interface: Some(Box::new(TypeMeta::Interface {
            namespace: "Contoso".into(),
            name: "ISealedItem".into(),
            iid: sealed_iid.into(),
        })),
    };
    let unsealed_ty = TypeMeta::RuntimeClass {
        namespace: "Contoso".into(),
        name: "BasePanel".into(),
        default_interface: Some(Box::new(TypeMeta::Interface {
            namespace: "Contoso".into(),
            name: "IBasePanel".into(),
            iid: unsealed_iid.into(),
        })),
    };
    let consumer = ClassMeta {
        name: "Consumer".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.Consumer".into(),
        is_sealed: true,
        default_interface: Some(InterfaceMeta {
            name: "IConsumer".into(),
            namespace: "Contoso".into(),
            iid: consumer_iid.into(),
            methods: vec![
                MethodMeta {
                    name: "get_Sealed".into(),
                    raw_name: "get_Sealed".into(),
                    vtable_index: 6,
                    return_type: Some(sealed_ty),
                    is_property_getter: true,
                    ..Default::default()
                },
                MethodMeta {
                    name: "get_Panel".into(),
                    raw_name: "get_Panel".into(),
                    vtable_index: 7,
                    return_type: Some(unsealed_ty),
                    is_property_getter: true,
                    ..Default::default()
                },
                MethodMeta {
                    name: "get_AnyObj".into(),
                    raw_name: "get_AnyObj".into(),
                    vtable_index: 8,
                    return_type: Some(TypeMeta::Object),
                    is_property_getter: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        }),
        ..Default::default()
    };

    let classes = vec![sealed_class, unsealed_class, consumer.clone()];
    let identities = classes
        .iter()
        .map(|c| TypeIdentity::named(TypeIdentityKind::Class, c.namespace.clone(), c.name.clone()));
    let mut ctx = PythonProjectionContext::packaged(identities).unwrap();
    ctx.register_unsealed_classes(&classes);

    let py = python::generate_class(&ctx, &consumer, &HashSet::new());
    assert!(
        py.contains("'SealedItem')._from_native_exact(value))((_s_IConsumer[6] or _m_IConsumer(6)).get_obj(self._obj))"),
        "sealed return must use _from_native_exact + get_obj:\n{py}"
    );
    assert!(
        py.contains("_dynwinrt_project_class((_s_IConsumer[7] or _m_IConsumer(7)).get_obj(self._obj), 'contoso__base_panel', 'BasePanel')"),
        "unsealed return must stay on dynamic runtime-class projection:\n{py}"
    );
    assert!(
        py.contains(
            "_dynwinrt_project_object((_s_IConsumer[8] or _m_IConsumer(8)).get_obj(self._obj))"
        ),
        "Object return must stay on dynamic object projection:\n{py}"
    );
}
