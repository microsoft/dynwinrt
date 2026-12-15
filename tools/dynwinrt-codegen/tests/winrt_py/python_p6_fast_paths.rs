// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg(windows)]

use crate::common;

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use dynwinrt_codegen::codegen::python::{self, PythonProjectionContext};
use dynwinrt_codegen::codegen::python_stub;
use dynwinrt_codegen::meta::{ClassMeta, InterfaceMeta, MethodMeta};
use dynwinrt_codegen::types::{TypeIdentity, TypeIdentityKind, TypeMeta};
use windows_metadata::{
    FieldAttributes, MethodAttributes, MethodCallAttributes, MethodImplAttributes, ParamAttributes,
    Signature, Type, TypeAttributes, Value, writer,
};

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

fn dynwinrt_wheel_installed(python: &Path) -> bool {
    Command::new(python)
        .args(["-B", "-c", "import dynwinrt"])
        .output()
        .is_ok_and(|output| output.status.success())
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

fn run_python(python: &Path, script: &str, pythonpath: Option<&Path>) {
    let mut cmd = Command::new(python);
    cmd.arg("-B")
        .arg("-c")
        .arg(common::with_projection_stub(script));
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

const FAKE_DYNWINRT_BOOTSTRAP: &str = r#"
import sys, types
if "dynwinrt" not in sys.modules:
    class _FakeTypeHandle:
        def iid(self): return "00000000-0000-0000-0000-000000000000"
        def add_method(self, *a, **kw): return self
        def method(self, slot): return object()
    class _FakeTypeMeta(type):
        def __getattr__(cls, name):
            return staticmethod(lambda *a, **kw: _FakeTypeHandle()).__get__(None, cls)
    class _FakeType(metaclass=_FakeTypeMeta):
        pass
    class _FakeMethodSig:
        def add_in(self, *a, **kw): return self
        def add_out(self, *a, **kw): return self
    _stub = types.ModuleType("dynwinrt")
    enable_projection(_stub)
    _stub._require_runtime_contract = lambda *a, **kw: None
    _stub.DynWinRTType = _FakeType
    _stub.DynWinRTMethodSig = _FakeMethodSig
    _stub.DynWinRTValue = object
    _stub.DynWinRTArray = object
    _stub.DynWinRTStruct = object
    _stub.DynWinRtDelegate = object
    _stub.DynWinRTOverrideInterface = object
    _stub.WinGUID = types.SimpleNamespace(parse=lambda s: s)
    _stub.DynWinRTInterfacePlan = object
    _stub.DynWinRTImplementationMethod = object
    _stub.DynWinRTImplementation = object
    _stub.DynWinRTImplementationDescriptor = object
    _inner = types.ModuleType("dynwinrt.dynwinrt")
    for _n in [
        "_dynwinrt_array", "_dynwinrt_bind_overload", "_dynwinrt_datetime_to_ticks", "_dynwinrt_guid",
        "_dynwinrt_map", "_dynwinrt_map_view", "_dynwinrt_new_map", "_dynwinrt_new_vector",
        "_dynwinrt_ticks_to_datetime", "_dynwinrt_ticks_to_timedelta", "_dynwinrt_timedelta_to_ticks",
        "_dynwinrt_cache_projected", "_dynwinrt_projected_from_native",
        "_dynwinrt_track_projected", "_dynwinrt_uuid", "_dynwinrt_vector", "_dynwinrt_vector_view",
        "_dynwinrt_wrap_delegate_callback", "_active_projected_lifetime_scope",
    ]:
        setattr(_inner, _n, lambda *a, **kw: None)
    _inner._WinRTIterableMixin = type("_WinRTIterableMixin", (), {})
    _inner._WinRTSequenceMixin = type("_WinRTSequenceMixin", (), {})
    _inner._WinRTMappingMixin = type("_WinRTMappingMixin", (), {})
    _inner._WinRTMutableSequenceMixin = type("_WinRTMutableSequenceMixin", (), {})
    _inner._WinRTMutableMappingMixin = type("_WinRTMutableMappingMixin", (), {})
    _stub.dynwinrt = _inner
    sys.modules["dynwinrt"] = _stub
    sys.modules["dynwinrt.dynwinrt"] = _inner
"#;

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
        "_m_IFoo = _dynwinrt_make_slot_getter(_s_IFoo, _get_IFoo)",
        "_c_IFooM = None",
        "_s_IFooM = [None] * 7",
        "def _get_IFooM():",
        "_m_IFooM = _dynwinrt_make_slot_getter(_s_IFooM, _get_IFooM)",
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
def _make_slot_getter(slots, getter):
    def _m(slot):
        h = slots[slot]
        if h is None:
            h = getter().method(slot)
            slots[slot] = h
        return h
    return _m
def _make_lazy_getattr(mod_name, attrs=None, regs=None):
    def __getattr__(name):
        if regs is not None and name in regs:
            val = regs[name]()
            mod = sys.modules.get(mod_name)
            if mod is not None:
                mod.__dict__[name] = val
            return val
        raise AttributeError(name)
    return __getattr__
rt._dynwinrt_make_slot_getter = _make_slot_getter
rt._dynwinrt_make_lazy_getattr = _make_lazy_getattr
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
enable_projection(stub)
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

inner = types.ModuleType("dynwinrt.dynwinrt")
for n in [
    "_dynwinrt_array", "_dynwinrt_bind_overload", "_dynwinrt_datetime_to_ticks", "_dynwinrt_guid",
    "_dynwinrt_map", "_dynwinrt_map_view", "_dynwinrt_new_map", "_dynwinrt_new_vector",
    "_dynwinrt_ticks_to_datetime", "_dynwinrt_ticks_to_timedelta", "_dynwinrt_timedelta_to_ticks",
    "_dynwinrt_cache_projected", "_dynwinrt_projected_from_native",
    "_dynwinrt_track_projected", "_dynwinrt_uuid", "_dynwinrt_vector", "_dynwinrt_vector_view",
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
from dynwinrt._projection_v1 import _REQUIRED_METHOD_HANDLE_ATTRS
for attr in _REQUIRED_METHOD_HANDLE_ATTRS:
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
                init_src.contains("from typing import TYPE_CHECKING")
                    && init_src.contains("if TYPE_CHECKING:")
                    && init_src.contains("else:\n    def __getattr__(name: str) -> object:")
                    && init_src.contains("def __dir__() -> list[str]:")
                    && init_src.contains("_EXPORTS: dict[str, tuple[str, str]] = {"),
                "unexpected PEP 562 layout in {rel} (no_pyi={no_pyi}):\n{init_src}"
            );
        }

        // 1. Runtime check (wheel-independent): importing Uri MUST NOT import sibling
        //    WwwFormUrlDecoder, `from ... import *` works via __all__ + __getattr__,
        //    __dir__() lists exports, and missing attributes raise AttributeError.
        let lazy_script = format!(
            "{FAKE_DYNWINRT_BOOTSTRAP}\n{}",
            r#"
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
"#
        );
        run_python(&python, &lazy_script, Some(&src_dir));

        // 2. Live WinRT execution + exact-IID ProjectedLifetimeScope identity (a is b).
        //    Runs when the dynwinrt wheel is installed; CI without the wheel exercises
        //    the same live assertion in tests/e2e/runners/py_runner.py.
        if dynwinrt_wheel_installed(&python) {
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
        } else {
            eprintln!("Skipping live WinRT Uri check: dynwinrt wheel not installed");
        }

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

        let staged_stubs = stage_runtime_stubs(&fixture);
        let mypy_path = std::env::join_paths([&src_dir, &staged_stubs]).unwrap();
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
            let extra_paths = vec![src_dir.clone(), staged_stubs.clone()];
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

#[test]
fn incremental_pre_p6_dependent_can_use_dynwinrt_interface_reg_alongside_p6_interface_and_class() {
    let stringable_iid = "96369f54-8eb6-48f0-abce-c1b211e627c3";
    let widget_iid = "11111111-2222-3333-4444-555555555555";
    let istringable = InterfaceMeta {
        name: "IStringable".into(),
        namespace: "Contoso".into(),
        iid: stringable_iid.into(),
        methods: vec![MethodMeta {
            name: "ToString".into(),
            raw_name: "ToString".into(),
            vtable_index: 6,
            return_type: Some(TypeMeta::String),
            ..Default::default()
        }],
        ..Default::default()
    };
    let widget = ClassMeta {
        name: "Widget".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.Widget".into(),
        is_sealed: true,
        default_interface: Some(InterfaceMeta {
            name: "IWidget".into(),
            namespace: "Contoso".into(),
            iid: widget_iid.into(),
            methods: vec![MethodMeta {
                name: "get_Id".into(),
                raw_name: "get_Id".into(),
                vtable_index: 6,
                return_type: Some(TypeMeta::I32),
                is_property_getter: true,
                ..Default::default()
            }],
            ..Default::default()
        }),
        required_interfaces: vec![istringable.clone()],
        ..Default::default()
    };

    let identities = [
        istringable.type_identity(),
        TypeIdentity::named(TypeIdentityKind::Class, "Contoso", "Widget"),
    ];
    let ctx = PythonProjectionContext::packaged(identities).unwrap();
    let shared_iids = HashSet::from([stringable_iid.to_string()]);

    let iface_py = python::generate_interface(&ctx, &istringable);
    let iface_pyi = python_stub::generate_interface_stub(&ctx, &istringable);
    let class_py = python::generate_class(&ctx, &widget, &shared_iids);
    let runtime_py = python::generate_runtime_support_module();

    // Neither internal attribute leaks into public .pyi declarations.
    assert!(
        !iface_pyi.contains("_dynwinrt_interface_reg")
            && !iface_pyi.contains("_dynwinrt_interface_method"),
        "private interface attributes must stay out of .pyi:\n{iface_pyi}"
    );
    assert!(
        iface_py.contains("_dynwinrt_interface_reg = _dynwinrt_lazy_reg(_get_IStringable)")
            && iface_py.contains("_dynwinrt_interface_method = staticmethod(_m_IStringable)"),
        "standalone interface must expose lazy _dynwinrt_interface_reg descriptor and _dynwinrt_interface_method:\n{iface_py}"
    );

    let fixture = Fixture::new("incremental-reg-compat");
    let pkg = fixture.0.join("incpkg");
    fs::create_dir_all(&pkg).unwrap();
    fs::write(pkg.join("__init__.py"), "").unwrap();
    fs::write(pkg.join("_runtime.py"), &runtime_py).unwrap();
    fs::write(pkg.join("contoso__i_stringable.py"), &iface_py).unwrap();
    fs::write(pkg.join("contoso__widget.py"), &class_py).unwrap();
    // Simulate a retained pre-P6 dependent module that imports IStringable and
    // reads `IStringable._dynwinrt_interface_reg.method(6).invoke(...)`.
    fs::write(
        pkg.join("contoso__legacy_uri.py"),
        r#"from .contoso__i_stringable import IID_IStringable, IStringable
from ._runtime import _dynwinrt_invoke_iid

_IStringable = IStringable._dynwinrt_interface_reg

class LegacyUri:
    def __init__(self, obj):
        self._obj = obj
    def to_string(self) -> str:
        return _dynwinrt_invoke_iid(self._obj, IID_IStringable, _IStringable.method(6), []).to_string()
"#,
    )
    .unwrap();

    let script = format!(
        r#"
import sys, types
sys.path.insert(0, r"{root}")

reg_calls = []
method_calls = []

class FakeVal:
    def __init__(self, text="ok"):
        self.text = text
    def cast(self, iid):
        return FakeVal(f"cast:{{iid}}")
    def release(self):
        pass
    def to_string(self):
        return self.text

class FakeHandle:
    def __init__(self, iface_name, slot):
        self.iface_name = iface_name
        self.slot = slot
    def invoke(self, obj, args):
        return FakeVal(f"legacy:{{self.iface_name}}:{{self.slot}}")
    def get_string_on_iid(self, obj, iid):
        return f"p6:{{self.iface_name}}:{{self.slot}}:{{iid}}"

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
    def hstring(): return "str"
    @staticmethod
    def i32_type(): return "i32"
    @staticmethod
    def object(): return "obj"

class FakeSig:
    def add_out(self, t): return self
    def add_in(self, t): return self

stub = types.ModuleType("dynwinrt")
enable_projection(stub)
stub._require_runtime_contract = lambda *a, **kw: None
stub.DynWinRTType = FakeType
stub.DynWinRTMethodSig = FakeSig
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

inner = types.ModuleType("dynwinrt.dynwinrt")
for n in [
    "_dynwinrt_array", "_dynwinrt_bind_overload", "_dynwinrt_datetime_to_ticks", "_dynwinrt_guid",
    "_dynwinrt_map", "_dynwinrt_map_view", "_dynwinrt_new_map", "_dynwinrt_new_vector",
    "_dynwinrt_ticks_to_datetime", "_dynwinrt_ticks_to_timedelta", "_dynwinrt_timedelta_to_ticks",
    "_dynwinrt_cache_projected", "_dynwinrt_projected_from_native",
    "_dynwinrt_track_projected", "_dynwinrt_uuid", "_dynwinrt_vector", "_dynwinrt_vector_view",
    "_dynwinrt_wrap_delegate_callback", "_active_projected_lifetime_scope",
]:
    setattr(inner, n, lambda *a, **kw: None)
stub.dynwinrt = inner
sys.modules["dynwinrt"] = stub
sys.modules["dynwinrt.dynwinrt"] = inner

# 1. Importing P6 standalone interface + P6 class performs 0 eager registrations.
import incpkg.contoso__i_stringable as istring_mod
import incpkg.contoso__widget as widget_mod
assert reg_calls == [], f"import must stay lazy: {{reg_calls}}"

# 2. Pre-P6 dependent reads `IStringable._dynwinrt_interface_reg` and calls `.method(6)`.
import incpkg.contoso__legacy_uri as legacy_mod
assert reg_calls == ["IStringable"], f"pre-P6 access lazily registers IStringable: {{reg_calls}}"
assert isinstance(istring_mod.IStringable._dynwinrt_interface_reg, FakeReg)
legacy = legacy_mod.LegacyUri(FakeVal())
assert legacy.to_string() == "legacy:IStringable:6"
assert widget_mod._IStringable is istring_mod.IStringable._dynwinrt_interface_reg

# 3. P6 class uses `_dynwinrt_interface_method` and caches slot 6 without re-registering.
w = object.__new__(widget_mod.Widget)
w._obj = FakeVal()
assert w.to_string() == "p6:IStringable:6:96369f54-8eb6-48f0-abce-c1b211e627c3"
assert w.to_string() == "p6:IStringable:6:96369f54-8eb6-48f0-abce-c1b211e627c3"
assert reg_calls == ["IStringable"], f"IStringable must be registered only once: {{reg_calls}}"
# Legacy called method(6) once; P6 bound & cached slot 6 once.
assert method_calls == [("IStringable", 6), ("IStringable", 6)], method_calls
"#,
        root = fixture.0.display(),
    );
    run_python(&common::resolve_python(), &script, None);
}

#[test]
fn pep562_init_internal_names_never_shadow_public_winrt_symbols_like_typing() {
    let fixture = Fixture::new("pep562-shadow");
    let winmd = fixture.0.join("ShadowFixture.winmd");

    let mut file = writer::File::new("ShadowFixture");
    let enum_base = file.TypeRef("System", "Enum");
    for enum_name in ["_typing", "_EXPORTS", "_import_module", "TYPE_CHECKING"] {
        file.TypeDef(
            "Contoso.Shadow",
            enum_name,
            writer::TypeDefOrRef::TypeRef(enum_base),
            TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
        );
        file.Field(
            "value__",
            &Type::I32,
            FieldAttributes::Public | FieldAttributes::SpecialName | FieldAttributes::RTSpecialName,
        );
        let member = file.Field(
            "Fast",
            &Type::named("Contoso.Shadow", enum_name),
            FieldAttributes::Public
                | FieldAttributes::Static
                | FieldAttributes::Literal
                | FieldAttributes::HasDefault,
        );
        file.Constant(writer::HasConstant::Field(member), &Value::I32(1));
    }
    fs::write(&winmd, file.into_stream()).unwrap();

    let python = common::resolve_python();
    let mypy_python = common::resolve_mypy();
    let pyright = common::resolve_pyright();

    for no_pyi in [false, true] {
        let project = fixture.0.join(if no_pyi {
            "shadow_no_pyi"
        } else {
            "shadow_pyi"
        });
        let pkg_name = if no_pyi {
            "shadow_no_pyi"
        } else {
            "shadow_pyi"
        };
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"));
        cmd.args(["generate", "--winmd"])
            .arg(&winmd)
            .args(["--namespace", "Contoso.Shadow", "--lang", "py", "--output"])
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
        let pkg_dir = src_dir.join(pkg_name);

        // Internal globals in both root and namespace __init__.py must be disambiguated
        // away from the exported WinRT symbols `_typing`, `_EXPORTS`, and `_import_module`.
        let root_init = fs::read_to_string(pkg_dir.join("__init__.py")).unwrap();
        assert!(
            !root_init.contains("from typing import TYPE_CHECKING\n")
                && root_init.contains("import typing\n")
                && root_init.contains("if typing.TYPE_CHECKING:\n")
                && !root_init.contains("import typing as _typing\n")
                && !root_init.contains("from importlib import import_module as _import_module\n")
                && !root_init.contains("\n_EXPORTS: dict[str, tuple[str, str]] = {"),
            "root __init__.py did not disambiguate colliding names properly (no_pyi={no_pyi}):\n{root_init}"
        );
        let ns_init = fs::read_to_string(pkg_dir.join("contoso/shadow/__init__.py")).unwrap();
        assert!(
            !ns_init.contains("from typing import TYPE_CHECKING\n")
                && !ns_init.contains("import typing\n")
                && !ns_init.contains("import typing as _typing\n")
                && ns_init.contains("import typing as _dwrt_typing_2\n")
                && ns_init.contains("if _dwrt_typing_2.TYPE_CHECKING:\n")
                && !ns_init.contains("from importlib import import_module as _import_module\n")
                && !ns_init.contains("\n_EXPORTS: dict[str, tuple[str, str]] = {"),
            "namespace __init__.py did not disambiguate colliding names including .typing submodule (no_pyi={no_pyi}):\n{ns_init}"
        );

        // Runtime verification (zero dynwinrt wheel required!):
        // `from pkg.contoso.shadow import _typing, TYPE_CHECKING` returns the WinRT enums, NOT stdlib!
        let runtime_script = format!(
            "{FAKE_DYNWINRT_BOOTSTRAP}\n{}",
            format!(
                r#"
from enum import IntEnum
import typing as stdlib_typing
from {pkg_name}.contoso.shadow import _typing, _EXPORTS, _import_module, TYPE_CHECKING
assert _typing is not stdlib_typing, "WinRT enum _typing was shadowed by stdlib typing!"
assert TYPE_CHECKING is not False, "WinRT enum TYPE_CHECKING was shadowed by typing.TYPE_CHECKING!"
for sym in (_typing, _EXPORTS, _import_module, TYPE_CHECKING):
    assert issubclass(sym, IntEnum) and sym.Fast == 1

from {pkg_name} import (
    _typing as root_typing,
    _EXPORTS as root_exports,
    _import_module as root_import,
    TYPE_CHECKING as root_tc,
)
assert root_typing is _typing
assert root_exports is _EXPORTS
assert root_import is _import_module
assert root_tc is TYPE_CHECKING

ns = {{}}
exec("from {pkg_name}.contoso.shadow import *", ns)
assert ns["_typing"] is _typing
assert ns["_EXPORTS"] is _EXPORTS
assert ns["_import_module"] is _import_module
assert ns["TYPE_CHECKING"] is TYPE_CHECKING
"#
            )
        );
        run_python(&python, &runtime_script, Some(&src_dir));

        // Strict mypy & pyright verification in BOTH .pyi and --no-pyi modes!
        let pos_consumer = fixture.0.join(format!("shadow_pos_{no_pyi}.py"));
        fs::write(
            &pos_consumer,
            format!(
                r#"from {pkg_name}.contoso.shadow import _typing, _EXPORTS, _import_module  # pyright: ignore[reportPrivateUsage]
from {pkg_name} import _typing as root_typing  # pyright: ignore[reportPrivateUsage]

def check() -> None:
    a: _typing = _typing.Fast
    b: _typing = root_typing.Fast
    c: _EXPORTS = _EXPORTS.Fast
    d: _import_module = _import_module.Fast
    _ = (a, b, c, d)
"#
            ),
        )
        .unwrap();

        let neg_consumer = fixture.0.join(format!("shadow_neg_{no_pyi}.py"));
        fs::write(
            &neg_consumer,
            format!(
                r#"import {pkg_name}.contoso.shadow as shadow_ns
_missing = shadow_ns.NotARealShadowExport
_ = _missing
"#
            ),
        )
        .unwrap();

        let staged_stubs = stage_runtime_stubs(&fixture);
        let mypy_path = std::env::join_paths([&src_dir, &staged_stubs]).unwrap();
        if let Some(ref mypy_py) = mypy_python {
            let pos = Command::new(mypy_py)
                .args(["-m", "mypy", "--strict", "--follow-imports=silent"])
                .arg(&pos_consumer)
                .env("MYPYPATH", &mypy_path)
                .output()
                .expect("run mypy shadow positive");
            assert!(
                pos.status.success(),
                "mypy --strict positive failed for _typing enum (no_pyi={no_pyi}):\n{}\n{}",
                String::from_utf8_lossy(&pos.stdout),
                String::from_utf8_lossy(&pos.stderr),
            );

            let init_check = Command::new(mypy_py)
                .args(["-m", "mypy", "--strict", "--follow-imports=silent"])
                .arg(pkg_dir.join("__init__.py"))
                .arg(pkg_dir.join("contoso/shadow/__init__.py"))
                .env("MYPYPATH", &mypy_path)
                .output()
                .expect("run mypy on shadow __init__.py");
            assert!(
                init_check.status.success(),
                "mypy --strict failed on shadow __init__.py (no_pyi={no_pyi}):\n{}\n{}",
                String::from_utf8_lossy(&init_check.stdout),
                String::from_utf8_lossy(&init_check.stderr),
            );

            let neg = Command::new(mypy_py)
                .args(["-m", "mypy", "--strict", "--follow-imports=silent"])
                .arg(&neg_consumer)
                .env("MYPYPATH", &mypy_path)
                .output()
                .expect("run mypy shadow negative");
            let neg_out = format!(
                "{}\n{}",
                String::from_utf8_lossy(&neg.stdout),
                String::from_utf8_lossy(&neg.stderr)
            );
            assert!(
                !neg.status.success() && neg_out.contains("NotARealShadowExport"),
                "mypy --strict must reject missing attribute on shadow namespace (no_pyi={no_pyi}):\n{neg_out}"
            );
        }

        if let Some(ref pr) = pyright {
            let pr_cfg = fixture.0.join(format!("pyright_shadow_{no_pyi}.json"));
            fs::write(
                &pr_cfg,
                serde_json::json!({
                    "typeCheckingMode": "strict",
                    "extraPaths": [&src_dir, &staged_stubs],
                })
                .to_string(),
            )
            .unwrap();

            let pos = Command::new(pr)
                .arg("--project")
                .arg(&pr_cfg)
                .arg(&pos_consumer)
                .output()
                .expect("run pyright shadow positive");
            assert!(
                pos.status.success(),
                "pyright strict positive failed for _typing enum (no_pyi={no_pyi}):\n{}\n{}",
                String::from_utf8_lossy(&pos.stdout),
                String::from_utf8_lossy(&pos.stderr),
            );

            let init_pr = Command::new(pr)
                .arg("--project")
                .arg(&pr_cfg)
                .arg(pkg_dir.join("__init__.py"))
                .arg(pkg_dir.join("contoso/shadow/__init__.py"))
                .output()
                .expect("run pyright on shadow __init__.py");
            assert!(
                init_pr.status.success(),
                "pyright strict failed on shadow __init__.py (no_pyi={no_pyi}):\n{}\n{}",
                String::from_utf8_lossy(&init_pr.stdout),
                String::from_utf8_lossy(&init_pr.stderr),
            );

            let neg = Command::new(pr)
                .arg("--project")
                .arg(&pr_cfg)
                .arg(&neg_consumer)
                .output()
                .expect("run pyright shadow negative");
            let neg_out = format!(
                "{}\n{}",
                String::from_utf8_lossy(&neg.stdout),
                String::from_utf8_lossy(&neg.stderr)
            );
            assert!(
                !neg.status.success() && neg_out.contains("NotARealShadowExport"),
                "pyright strict must reject missing attribute on shadow namespace (no_pyi={no_pyi}):\n{neg_out}"
            );
        }
    }
}

#[test]
fn pep562_init_qualifies_builtins_and_handles_root_first_and_namespace_first_same_named_submodules()
{
    let fixture = Fixture::new("pep562-builtins-order");
    let winmd = fixture.0.join("BuiltinShadowFixture.winmd");

    let mut file = writer::File::new("BuiltinShadowFixture");
    let enum_base = file.TypeRef("System", "Enum");
    for enum_name in [
        "getattr",
        "globals",
        "sorted",
        "set",
        "AttributeError",
        "KeyError",
        "_builtins",
        "second_enum",
    ] {
        file.TypeDef(
            "Contoso.Shadow",
            enum_name,
            writer::TypeDefOrRef::TypeRef(enum_base),
            TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
        );
        file.Field(
            "value__",
            &Type::I32,
            FieldAttributes::Public | FieldAttributes::SpecialName | FieldAttributes::RTSpecialName,
        );
        let member = file.Field(
            "Fast",
            &Type::named("Contoso.Shadow", enum_name),
            FieldAttributes::Public
                | FieldAttributes::Static
                | FieldAttributes::Literal
                | FieldAttributes::HasDefault,
        );
        file.Constant(writer::HasConstant::Field(member), &Value::I32(1));
    }
    fs::write(&winmd, file.into_stream()).unwrap();

    let python = common::resolve_python();
    let mypy_python = common::resolve_mypy();
    let pyright = common::resolve_pyright();

    for no_pyi in [false, true] {
        let project = fixture.0.join(if no_pyi {
            "builtin_no_pyi"
        } else {
            "builtin_pyi"
        });
        let pkg_name = if no_pyi {
            "builtin_no_pyi"
        } else {
            "builtin_pyi"
        };
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"));
        cmd.args(["generate", "--winmd"])
            .arg(&winmd)
            .args(["--namespace", "Contoso.Shadow", "--lang", "py", "--output"])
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
        let pkg_dir = src_dir.join(pkg_name);

        // 1. Fresh subprocess — ROOT-FIRST import order:
        //    Importing `getattr` from root FIRST must not bind the facade module
        //    onto `contoso.shadow`, and resolving builtin-named exports must not
        //    break subsequent lazy lookups, dir(), or missing-attribute AttributeError.
        let root_first_script = format!(
            "{FAKE_DYNWINRT_BOOTSTRAP}\n{}",
            format!(
                r#"
import builtins as py_builtins
from enum import IntEnum
from {pkg_name} import getattr as a
from {pkg_name}.contoso.shadow import getattr as b
assert a is b, f"root-first mismatch: {{a!r}} vs {{b!r}}"
assert issubclass(a, IntEnum) and a.Fast == 1

# Resolve every builtin-colliding export on both namespace and root, then verify
# a subsequent lazy lookup (`second_enum`), `dir(...)`, and missing attribute handling.
from {pkg_name}.contoso.shadow import globals as ns_globals, sorted as ns_sorted, set as ns_set, AttributeError as ns_ae, KeyError as ns_ke, _builtins as ns_b
for sym in (ns_globals, ns_sorted, ns_set, ns_ae, ns_ke, ns_b):
    assert issubclass(sym, IntEnum) and sym.Fast == 1

from {pkg_name}.contoso.shadow import second_enum as c
assert issubclass(c, IntEnum) and c.Fast == 1

from {pkg_name} import globals as r_globals, sorted as r_sorted, set as r_set, AttributeError as r_ae, KeyError as r_ke, _builtins as r_b, second_enum as r_c
assert r_globals is ns_globals and r_sorted is ns_sorted and r_set is ns_set
assert r_ae is ns_ae and r_ke is ns_ke and r_b is ns_b and r_c is c

import {pkg_name} as root_mod
import {pkg_name}.contoso.shadow as ns_mod
assert "getattr" in dir(root_mod) and "second_enum" in dir(root_mod)
assert "getattr" in dir(ns_mod) and "second_enum" in dir(ns_mod)
for mod in (root_mod, ns_mod):
    try:
        py_builtins.getattr(mod, "DefinitelyMissingAfterBuiltins")
        raise AssertionError("expected real AttributeError")
    except py_builtins.AttributeError:
        pass
"#
            )
        );
        run_python(&python, &root_first_script, Some(&src_dir));

        // 2. Fresh subprocess — NAMESPACE-FIRST import order:
        let ns_first_script = format!(
            "{FAKE_DYNWINRT_BOOTSTRAP}\n{}",
            format!(
                r#"
import builtins as py_builtins
from enum import IntEnum
from {pkg_name}.contoso.shadow import getattr as a
from {pkg_name} import getattr as b
assert a is b, f"namespace-first mismatch: {{a!r}} vs {{b!r}}"
assert issubclass(a, IntEnum) and a.Fast == 1

from {pkg_name}.contoso.shadow import second_enum as c
from {pkg_name} import second_enum as d
assert c is d and issubclass(c, IntEnum) and c.Fast == 1

from {pkg_name} import globals as r_globals, sorted as r_sorted, set as r_set, AttributeError as r_ae, KeyError as r_ke, _builtins as r_b
from {pkg_name}.contoso.shadow import globals as ns_globals, sorted as ns_sorted, set as ns_set, AttributeError as ns_ae, KeyError as ns_ke, _builtins as ns_b
assert r_globals is ns_globals and r_sorted is ns_sorted and r_set is ns_set
assert r_ae is ns_ae and r_ke is ns_ke and r_b is ns_b
for sym in (ns_globals, ns_sorted, ns_set, ns_ae, ns_ke, ns_b):
    assert issubclass(sym, IntEnum) and sym.Fast == 1

import {pkg_name} as root_mod
import {pkg_name}.contoso.shadow as ns_mod
assert "second_enum" in dir(ns_mod) and "second_enum" in dir(root_mod)
try:
    py_builtins.getattr(ns_mod, "StillMissing")
    raise AssertionError("expected real AttributeError")
except py_builtins.AttributeError:
    pass
"#
            )
        );
        run_python(&python, &ns_first_script, Some(&src_dir));

        // 3. Fresh subprocess — Star import on root and namespace:
        let star_script = format!(
            "{FAKE_DYNWINRT_BOOTSTRAP}\n{}",
            format!(
                r#"
from enum import IntEnum
root_ns = {{}}
exec("from {pkg_name} import *", root_ns)
sub_ns = {{}}
exec("from {pkg_name}.contoso.shadow import *", sub_ns)
for name in ("getattr", "globals", "sorted", "set", "AttributeError", "KeyError", "_builtins", "second_enum"):
    assert root_ns[name] is sub_ns[name], name
    assert issubclass(root_ns[name], IntEnum) and root_ns[name].Fast == 1
"#
            )
        );
        run_python(&python, &star_script, Some(&src_dir));

        // 4. Strict mypy & pyright checks in BOTH .pyi and --no-pyi modes (wheel-less!).
        let pos_consumer = fixture.0.join(format!("builtin_pos_{no_pyi}.py"));
        fs::write(
            &pos_consumer,
            format!(
                r#"from {pkg_name}.contoso.shadow import getattr as ns_getattr, second_enum as ns_second
from {pkg_name} import getattr as root_getattr, second_enum as root_second

def check() -> None:
    a: ns_getattr = ns_getattr.Fast
    b: root_getattr = root_getattr.Fast
    c: ns_second = ns_second.Fast
    d: root_second = root_second.Fast
    _ = (a, b, c, d)
"#
            ),
        )
        .unwrap();

        let neg_consumer = fixture.0.join(format!("builtin_neg_{no_pyi}.py"));
        fs::write(
            &neg_consumer,
            format!(
                r#"import {pkg_name}.contoso.shadow as shadow_ns
_missing = shadow_ns.NotARealBuiltinShadowExport
_ = _missing
"#
            ),
        )
        .unwrap();

        let staged_stubs = stage_runtime_stubs(&fixture);
        let mypy_path = std::env::join_paths([&src_dir, &staged_stubs]).unwrap();
        if let Some(ref mypy_py) = mypy_python {
            let pos = Command::new(mypy_py)
                .args(["-m", "mypy", "--strict", "--follow-imports=silent"])
                .arg(&pos_consumer)
                .env("MYPYPATH", &mypy_path)
                .output()
                .expect("run mypy builtin positive");
            assert!(
                pos.status.success(),
                "mypy --strict positive failed for getattr/second_enum (no_pyi={no_pyi}):\n{}\n{}",
                String::from_utf8_lossy(&pos.stdout),
                String::from_utf8_lossy(&pos.stderr),
            );

            let init_check = Command::new(mypy_py)
                .args(["-m", "mypy", "--strict", "--follow-imports=silent"])
                .arg(pkg_dir.join("__init__.py"))
                .arg(pkg_dir.join("contoso/shadow/__init__.py"))
                .env("MYPYPATH", &mypy_path)
                .output()
                .expect("run mypy on builtin __init__.py");
            assert!(
                init_check.status.success(),
                "mypy --strict failed on builtin __init__.py (no_pyi={no_pyi}):\n{}\n{}",
                String::from_utf8_lossy(&init_check.stdout),
                String::from_utf8_lossy(&init_check.stderr),
            );

            let neg = Command::new(mypy_py)
                .args(["-m", "mypy", "--strict", "--follow-imports=silent"])
                .arg(&neg_consumer)
                .env("MYPYPATH", &mypy_path)
                .output()
                .expect("run mypy builtin negative");
            let neg_out = format!(
                "{}\n{}",
                String::from_utf8_lossy(&neg.stdout),
                String::from_utf8_lossy(&neg.stderr)
            );
            assert!(
                !neg.status.success() && neg_out.contains("NotARealBuiltinShadowExport"),
                "mypy --strict must reject missing attribute on builtin shadow namespace (no_pyi={no_pyi}):\n{neg_out}"
            );
        }

        if let Some(ref pr) = pyright {
            let pr_cfg = fixture.0.join(format!("pyright_builtin_{no_pyi}.json"));
            fs::write(
                &pr_cfg,
                serde_json::json!({
                    "typeCheckingMode": "strict",
                    "extraPaths": [&src_dir, &staged_stubs],
                })
                .to_string(),
            )
            .unwrap();

            let pos = Command::new(pr)
                .arg("--project")
                .arg(&pr_cfg)
                .arg(&pos_consumer)
                .output()
                .expect("run pyright builtin positive");
            assert!(
                pos.status.success(),
                "pyright strict positive failed for getattr/second_enum (no_pyi={no_pyi}):\n{}\n{}",
                String::from_utf8_lossy(&pos.stdout),
                String::from_utf8_lossy(&pos.stderr),
            );

            let init_pr = Command::new(pr)
                .arg("--project")
                .arg(&pr_cfg)
                .arg(pkg_dir.join("__init__.py"))
                .arg(pkg_dir.join("contoso/shadow/__init__.py"))
                .output()
                .expect("run pyright on builtin __init__.py");
            assert!(
                init_pr.status.success(),
                "pyright strict failed on builtin __init__.py (no_pyi={no_pyi}):\n{}\n{}",
                String::from_utf8_lossy(&init_pr.stdout),
                String::from_utf8_lossy(&init_pr.stderr),
            );

            let neg = Command::new(pr)
                .arg("--project")
                .arg(&pr_cfg)
                .arg(&neg_consumer)
                .output()
                .expect("run pyright builtin negative");
            let neg_out = format!(
                "{}\n{}",
                String::from_utf8_lossy(&neg.stdout),
                String::from_utf8_lossy(&neg.stderr)
            );
            assert!(
                !neg.status.success() && neg_out.contains("NotARealBuiltinShadowExport"),
                "pyright strict must reject missing attribute on builtin shadow namespace (no_pyi={no_pyi}):\n{neg_out}"
            );
        }
    }
}

#[test]
fn runtime_class_named_globals_imports_cleanly_and_resolves_lazy_attributes() {
    let fixture = Fixture::new("class-named-globals");
    let winmd = fixture.0.join("GlobalsClassFixture.winmd");

    let mut file = writer::File::new("GlobalsClassFixture");
    let guid_attr = file.TypeRef("Windows.Foundation.Metadata", "GuidAttribute");
    let mut guid_sig_types = vec![Type::U32, Type::U16, Type::U16];
    guid_sig_types.extend(std::iter::repeat_n(Type::U8, 8));
    let guid_ctor = file.MemberRef(
        ".ctor",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::Void,
            types: guid_sig_types,
        },
        writer::MemberRefParent::TypeRef(guid_attr),
    );
    let default_attr = file.TypeRef("Windows.Foundation.Metadata", "DefaultAttribute");
    let default_ctor = file.MemberRef(
        ".ctor",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::Void,
            types: vec![],
        },
        writer::MemberRefParent::TypeRef(default_attr),
    );

    let add_guid =
        |file: &mut writer::File, def: writer::TypeDef, d1: u32, d2: u16, d3: u16, d4: [u8; 8]| {
            let mut args = vec![Value::U32(d1), Value::U16(d2), Value::U16(d3)];
            args.extend(d4.map(Value::U8));
            file.Attribute(
                writer::HasAttribute::TypeDef(def),
                writer::AttributeType::MemberRef(guid_ctor),
                &args
                    .into_iter()
                    .map(|v| (String::new(), v))
                    .collect::<Vec<_>>(),
            );
        };

    let iglobals = file.TypeDef(
        "Contoso.Shadow",
        "IGlobals",
        writer::TypeDefOrRef::default(),
        TypeAttributes::Public
            | TypeAttributes::Interface
            | TypeAttributes::Abstract
            | TypeAttributes::WindowsRuntime,
    );
    add_guid(
        &mut file,
        iglobals,
        0x1111_2222,
        0x3333,
        0x4444,
        [0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc],
    );
    file.MethodDef(
        "GetTag",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::String,
            types: vec![],
        },
        MethodAttributes::Public
            | MethodAttributes::Abstract
            | MethodAttributes::Virtual
            | MethodAttributes::NewSlot,
        MethodImplAttributes::default(),
    );

    let iextra = file.TypeDef(
        "Contoso.Shadow",
        "IExtra",
        writer::TypeDefOrRef::default(),
        TypeAttributes::Public
            | TypeAttributes::Interface
            | TypeAttributes::Abstract
            | TypeAttributes::WindowsRuntime,
    );
    add_guid(
        &mut file,
        iextra,
        0x2222_3333,
        0x4444,
        0x5555,
        [0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd],
    );
    file.MethodDef(
        "Ping",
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
    file.Param("value", 1, ParamAttributes::In);

    let object = file.TypeRef("System", "Object");
    let cls = file.TypeDef(
        "Contoso.Shadow",
        "globals",
        writer::TypeDefOrRef::TypeRef(object),
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
    );
    let default_impl = file.InterfaceImpl(cls, &Type::named("Contoso.Shadow", "IGlobals"));
    file.Attribute(
        writer::HasAttribute::InterfaceImpl(default_impl),
        writer::AttributeType::MemberRef(default_ctor),
        &[],
    );
    file.InterfaceImpl(cls, &Type::named("Contoso.Shadow", "IExtra"));
    fs::write(&winmd, file.into_stream()).unwrap();

    let project = fixture.0.join("globals_cls_pkg");
    let output = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args(["--namespace", "Contoso.Shadow", "--lang", "py", "--output"])
        .arg(&project)
        .output()
        .expect("run codegen");
    assert!(
        output.status.success(),
        "codegen failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );

    let src_dir = project.join("src");
    let impl_py =
        fs::read_to_string(src_dir.join("globals_cls_pkg/contoso__shadow__globals.py")).unwrap();
    assert!(
        impl_py.contains("_dynwinrt_make_lazy_getattr(__name__,")
            && !impl_py.contains("_dynwinrt_make_lazy_getattr(globals(),"),
        "emit_module_lazy_getattr must not call bare globals():\n{impl_py}"
    );

    let runtime_script = format!(
        "{FAKE_DYNWINRT_BOOTSTRAP}\n{}",
        r#"
import builtins as py_builtins
from globals_cls_pkg import globals as root_g, IExtra as root_extra
from globals_cls_pkg.contoso.shadow import globals as ns_g, IExtra as ns_extra
import globals_cls_pkg.contoso__shadow__globals as impl_mod

assert root_g is ns_g is impl_mod.globals
assert root_extra is ns_extra

# Lazy attrs & regs resolve cleanly and cache on impl_mod.__dict__ without calling class globals.
assert impl_mod.IExtra is root_extra
assert "IExtra" in impl_mod.__dict__
reg_g = impl_mod._IGlobals
reg_e = impl_mod._IExtra
assert reg_g is not None and reg_e is not None
assert impl_mod.__dict__["_IGlobals"] is reg_g
assert impl_mod.__dict__["_IExtra"] is reg_e

try:
    _ = impl_mod.DefinitelyMissingOnGlobalsModule
    raise AssertionError("expected AttributeError")
except py_builtins.AttributeError:
    pass
"#
    );
    run_python(&common::resolve_python(), &runtime_script, Some(&src_dir));
}
