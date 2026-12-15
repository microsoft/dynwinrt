// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::common;

use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use dynwinrt_codegen::codegen::python;
use dynwinrt_codegen::meta::{ClassMeta, InterfaceMeta, MethodMeta, ParamDirection, ParamMeta};
use dynwinrt_codegen::types::TypeMeta;

static NEXT_ARRAY_OVERLOAD_FIXTURE: AtomicU64 = AtomicU64::new(0);

struct TempDirFixture(PathBuf);

impl TempDirFixture {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "dynwinrt-py-overload-{tag}-{}-{}",
            std::process::id(),
            NEXT_ARRAY_OVERLOAD_FIXTURE.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDirFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn overloaded_method(name: &str, vtable_index: usize, typ: TypeMeta) -> MethodMeta {
    MethodMeta {
        name: name.into(),
        raw_name: name.into(),
        vtable_index,
        params: vec![ParamMeta {
            name: "value".into(),
            typ,
            direction: ParamDirection::In,
        }],
        ..Default::default()
    }
}

fn overloaded_method_with_raw(
    name: &str,
    raw_name: &str,
    vtable_index: usize,
    typ: TypeMeta,
) -> MethodMeta {
    MethodMeta {
        name: name.into(),
        raw_name: raw_name.into(),
        vtable_index,
        params: vec![ParamMeta {
            name: "value".into(),
            typ,
            direction: ParamDirection::In,
        }],
        ..Default::default()
    }
}

#[test]
fn python_numeric_overload_stubs_retain_typing_overload() {
    let class = ClassMeta {
        name: "Reader".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.Reader".into(),
        default_interface: Some(InterfaceMeta {
            name: "IReader".into(),
            namespace: "Contoso".into(),
            iid: "11111111-1111-1111-1111-111111111111".into(),
            methods: vec![
                overloaded_method("Pick2", 7, TypeMeta::F64),
                overloaded_method("Pick", 6, TypeMeta::I32),
            ],
            ..Default::default()
        }),
        ..Default::default()
    };
    let known = HashSet::from(["Reader".into()]);

    let pyi = common::generate_class_stub(&class, &known, &HashSet::new(), &HashSet::new());

    assert!(pyi.contains("overload"));
    assert_eq!(pyi.matches("    @overload\n").count(), 2);
    assert!(
        pyi.find("def pick(self, value: int)") < pyi.find("def pick(self, value: float)"),
        "{pyi}"
    );
}

#[test]
fn python_array_overload_dispatch_handles_memoryview_and_rejects_bytes_for_non_u8() {
    let ibuffer = TypeMeta::Interface {
        namespace: "Windows.Storage.Streams".into(),
        name: "IBuffer".into(),
        iid: "905a0fe0-bc53-11df-8c49-001e4fc686da".into(),
    };
    let router_iface = InterfaceMeta {
        name: "IRouter".into(),
        namespace: "Contoso".into(),
        iid: "22222222-2222-2222-2222-222222222222".into(),
        methods: vec![
            // String[] sorts before U8[] in dispatch order, so bytes/bytearray and
            // 1D 1-byte 'B' memoryviews must skip String[] and route to U8[].
            overloaded_method_with_raw(
                "WriteStrings",
                "Write",
                6,
                TypeMeta::Array(Box::new(TypeMeta::String)),
            ),
            overloaded_method_with_raw(
                "WriteBytes",
                "Write",
                7,
                TypeMeta::Array(Box::new(TypeMeta::U8)),
            ),
            // I32[] sorts before U8[] and IBuffer: 1D 1-byte 'B' memoryview / bytes / bytearray
            // must skip I32[] and route to U8[], while typed integer memoryviews (e.g. 'i' or 'b')
            // must still route to I32[].
            overloaded_method_with_raw(
                "SubmitInts",
                "Submit",
                8,
                TypeMeta::Array(Box::new(TypeMeta::I32)),
            ),
            overloaded_method_with_raw("SubmitBuffer", "Submit", 9, ibuffer.clone()),
            overloaded_method_with_raw(
                "SubmitBytes",
                "Submit",
                10,
                TypeMeta::Array(Box::new(TypeMeta::U8)),
            ),
            overloaded_method_with_raw(
                "SendInts",
                "Send",
                11,
                TypeMeta::Array(Box::new(TypeMeta::I32)),
            ),
            overloaded_method_with_raw("SendBuffer", "Send", 12, ibuffer),
            // U8[] vs I32: verifies 2D/0D/signed/typed-int memoryviews do NOT match U8[].
            overloaded_method_with_raw(
                "EchoBytes",
                "Echo",
                13,
                TypeMeta::Array(Box::new(TypeMeta::U8)),
            ),
            overloaded_method_with_raw("EchoInt", "Echo", 14, TypeMeta::I32),
        ],
        ..Default::default()
    };
    let class = ClassMeta {
        name: "Router".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.Router".into(),
        default_interface: Some(router_iface.clone()),
        ..Default::default()
    };
    let known = HashSet::from(["Router".into(), "IRouter".into()]);

    let iface_py = common::generate_interface(&router_iface, &known, &HashSet::new());
    let py = common::generate_class(&class, &known, &HashSet::new(), &HashSet::new());

    assert!(
        py.contains("isinstance(_bound[0], (DynWinRTArray, bytes, bytearray, Sequence)) and not isinstance(_bound[0], str) and (not isinstance(_bound[0], memoryview) or (_bound[0].ndim == 1 and _bound[0].itemsize == 1 and _bound[0].format.lstrip('@=<>!') == 'B'))"),
        "{py}"
    );
    assert!(
        py.contains("isinstance(_bound[0], (DynWinRTArray, Sequence)) and not isinstance(_bound[0], (str, bytes, bytearray)) and not (isinstance(_bound[0], memoryview) and _bound[0].ndim == 1 and _bound[0].itemsize == 1 and _bound[0].format.lstrip('@=<>!') == 'B')"),
        "{py}"
    );

    let fixture = TempDirFixture::new("array-guards");
    let pkg_dir = fixture.0.join("contoso_pkg");
    fs::create_dir_all(&pkg_dir).unwrap();
    fs::write(pkg_dir.join("__init__.py"), "").unwrap();
    fs::write(
        pkg_dir.join("_runtime.py"),
        python::generate_runtime_support_module(),
    )
    .unwrap();
    fs::write(pkg_dir.join("i_router.py"), &iface_py).unwrap();
    fs::write(pkg_dir.join("router.py"), &py).unwrap();

    let python = common::resolve_python();
    let require_runtime =
        std::env::var("DYNWINRT_REQUIRE_IMPLEMENTATION_RUNTIME").as_deref() == Ok("1");
    let probe = Command::new(&python)
        .args([
            "-B",
            "-c",
            "import importlib.util, sys\nif importlib.util.find_spec('dynwinrt') is None:\n    sys.exit(42)\nimport dynwinrt\nassert hasattr(dynwinrt, 'DynWinRTImplementationHandle'), 'missing DynWinRTImplementationHandle'\n",
        ])
        .output()
        .expect("spawn python");
    let wheel_installed = if probe.status.success() {
        true
    } else if probe.status.code() == Some(42) {
        assert!(
            !require_runtime,
            "DYNWINRT_REQUIRE_IMPLEMENTATION_RUNTIME=1 requires the installed dynwinrt Python runtime (python: {})",
            python.display()
        );
        false
    } else {
        panic!(
            "unexpected failure importing dynwinrt with {} (exit {:?}):\nstdout:\n{}\nstderr:\n{}",
            python.display(),
            probe.status.code(),
            String::from_utf8_lossy(&probe.stdout),
            String::from_utf8_lossy(&probe.stderr),
        );
    };

    let script = if wheel_installed {
        r#"
import array
import dynwinrt
from dynwinrt import DynWinRTValue, RoApartment, release_projected
from contoso_pkg.i_router import IRouter
from contoso_pkg.router import Router

calls = []

class Handlers:
    def write_strings(self, value):
        calls.append(("write_strings", list(value)))

    def write_bytes(self, value):
        calls.append(("write_bytes", bytes(value)))

    def submit_ints(self, value):
        calls.append(("submit_ints", list(value)))

    def submit_buffer(self, value):
        calls.append(("submit_buffer", value.to_bytes()))

    def submit_bytes(self, value):
        calls.append(("submit_bytes", bytes(value)))

    def send_ints(self, value):
        calls.append(("send_ints", list(value)))

    def send_buffer(self, value):
        calls.append(("send_buffer", value.to_bytes()))

    def echo_bytes(self, value):
        calls.append(("echo_bytes", bytes(value)))

    def echo_int(self, value):
        calls.append(("echo_int", value))

def expect_type_error(fn):
    try:
        fn()
    except TypeError:
        return
    raise AssertionError("expected TypeError")

with RoApartment(1), IRouter.implement(Handlers()) as owner:
    router = Router._from_native(owner.value._obj)
    try:
        # 1D unsigned-byte memoryviews (plain, sliced, '@B'), bytes, and bytearray -> Write(U8[]).
        mv = memoryview(b"abc")
        mv_at_b = memoryview(b"abc").cast("@B")
        src = bytearray(b"0123456")
        sliced = memoryview(src)[2:6]
        try:
            router.write(mv)
            assert calls.pop() == ("write_bytes", b"abc")
            router.write(mv_at_b)
            assert calls.pop() == ("write_bytes", b"abc")
            router.write(sliced)
            assert calls.pop() == ("write_bytes", b"2345")
        finally:
            sliced.release()
            mv_at_b.release()
            mv.release()

        router.write(b"xyz")
        assert calls.pop() == ("write_bytes", b"xyz")
        router.write(bytearray(b"hi"))
        assert calls.pop() == ("write_bytes", b"hi")
        router.write(["alpha", "beta"])
        assert calls.pop() == ("write_strings", ["alpha", "beta"])
        expect_type_error(lambda: router.write("not-an-array"))

        # Typed integer memoryviews must route to I32[] on both Submit and Send,
        # while 1D 'B' memoryviews, bytes, and bytearray route to U8[] on Submit and reject on Send.
        mv_i32 = memoryview(array.array("i", [65536, -5, 61]))
        mv_signed = memoryview(b"\xff\x01").cast("b")
        mv_u8 = memoryview(b"abc")
        mv_u8_at = memoryview(b"buf").cast("@B")
        mv_2d = memoryview(b"abcd").cast("B", (2, 2))
        mv_0d = memoryview(b"a").cast("B", ())
        native_buf = DynWinRTValue.from_bytes(b"ibuf")
        try:
            router.submit(mv_i32)
            assert calls.pop() == ("submit_ints", [65536, -5, 61])
            router.send(mv_i32)
            assert calls.pop() == ("send_ints", [65536, -5, 61])

            router.submit(mv_signed)
            assert calls.pop() == ("submit_ints", [-1, 1])
            router.send(mv_signed)
            assert calls.pop() == ("send_ints", [-1, 1])

            router.submit([1, 2, 3])
            assert calls.pop() == ("submit_ints", [1, 2, 3])
            router.send([1, 2, 3])
            assert calls.pop() == ("send_ints", [1, 2, 3])

            for payload, expected in [
                (b"abc", b"abc"),
                (bytearray(b"abc"), b"abc"),
                (mv_u8, b"abc"),
                (mv_u8_at, b"buf"),
            ]:
                router.submit(payload)
                assert calls.pop() == ("submit_bytes", expected)
                expect_type_error(lambda p=payload: router.send(p))

            router.submit(native_buf)
            assert calls.pop() == ("submit_buffer", b"ibuf")
            router.send(native_buf)
            assert calls.pop() == ("send_buffer", b"ibuf")

            # Echo(U8[] | I32): only 1D 1-byte 'B' memoryviews match U8[];
            # 2D, 0D, signed 'b', and typed 'i' memoryviews must NOT match U8[].
            router.echo(mv_u8)
            assert calls.pop() == ("echo_bytes", b"abc")
            router.echo(mv_u8_at)
            assert calls.pop() == ("echo_bytes", b"buf")
            router.echo(42)
            assert calls.pop() == ("echo_int", 42)
            for non_u8_view in (mv_2d, mv_0d, mv_signed, mv_i32):
                expect_type_error(lambda v=non_u8_view: router.echo(v))
        finally:
            native_buf.release()
            mv_0d.release()
            mv_2d.release()
            mv_u8_at.release()
            mv_u8.release()
            mv_signed.release()
            mv_i32.release()
    finally:
        release_projected(router)

assert not calls
print("live-array-overload-ok")
"#
    } else {
        r#"
import array, sys, types

class _FakeArray:
    pass

class _FakeValue:
    def __init__(self, kind, payload):
        self.kind = kind
        self.payload = payload

    @classmethod
    def from_hstring(cls, v): return cls("hstring", v)

    @classmethod
    def from_i32(cls, v): return cls("i32", v)

    @classmethod
    def from_u8(cls, v): return cls("u8", v)

def _bind_overload(names, args, kwargs):
    if len(args) + len(kwargs) != len(names):
        return None
    if not kwargs:
        return args
    bound = list(args)
    for name in names[len(args):]:
        if name not in kwargs:
            return None
        bound.append(kwargs[name])
    return tuple(bound)

def _array_helper(value, wrap, _element_type, bytes_like=False):
    if bytes_like and isinstance(value, (bytes, bytearray, memoryview)):
        return ("bytes_like", bytes(value))
    return ("items", [wrap(item) for item in value])

class _StubInnerModule(types.ModuleType):
    def __getattr__(self, name):
        if name.startswith("_WinRT") and name.endswith("Mixin"):
            cls = type(name, (), {})
            setattr(self, name, cls)
            return cls
        if name.startswith("_dynwinrt_") or name == "_active_projected_lifetime_scope":
            fn = lambda *a, **kw: None
            setattr(self, name, fn)
            return fn
        raise AttributeError(name)

_stub = types.ModuleType("dynwinrt")
enable_projection(_stub)
_stub._require_runtime_contract = lambda *a, **kw: None
_stub.DynWinRTType = types.SimpleNamespace(
    hstring=lambda: "hstring",
    i32_type=lambda: "i32",
    u8_type=lambda: "u8",
)
_stub.DynWinRTMethodSig = object
_stub.DynWinRTValue = _FakeValue
_stub.DynWinRTArray = _FakeArray
_stub.DynWinRTStruct = object
_stub.DynWinRtDelegate = object
_stub.DynWinRTOverrideInterface = object
_stub.DynWinRTInterfacePlan = object
_stub.DynWinRTImplementationMethod = object
_stub.DynWinRTImplementation = object
_stub.DynWinRTImplementationDescriptor = object
_stub.WinGUID = types.SimpleNamespace(parse=lambda s: s)
_inner = _StubInnerModule("dynwinrt.dynwinrt")
_inner._dynwinrt_array = _array_helper
_inner._dynwinrt_bind_overload = _bind_overload
_stub.dynwinrt = _inner
sys.modules["dynwinrt"] = _stub
sys.modules["dynwinrt.dynwinrt"] = _inner

from contoso_pkg import router as router_mod

calls = []

class FakeMethodHandle:
    def __init__(self, slot):
        self.slot = slot

    def invoke(self, _obj, args):
        calls.append((self.slot, args))
        return None

    def set_obj(self, _obj, value):
        calls.append((self.slot, [value]))
        return None

    def set_i32(self, _obj, value):
        calls.append((self.slot, [value]))
        return None

def expect_type_error(fn):
    try:
        fn()
    except TypeError:
        return
    raise AssertionError("expected TypeError")

router_mod._s_IRouter[:] = [FakeMethodHandle(slot) for slot in range(len(router_mod._s_IRouter))]
instance = object.__new__(router_mod.Router)
instance._obj = object()

mv_i32 = memoryview(array.array("i", [65536, -5, 61]))
mv_signed = memoryview(b"\xff\x01").cast("b")
mv_u8 = memoryview(b"abc")
mv_u8_at = memoryview(b"buf").cast("@B")
mv_2d = memoryview(b"abcd").cast("B", (2, 2))
mv_0d = memoryview(b"a").cast("B", ())
try:
    instance.write(mv_u8)
    assert calls.pop() == (7, [("bytes_like", b"abc")])
    instance.write(mv_u8_at)
    assert calls.pop() == (7, [("bytes_like", b"buf")])
    instance.write(b"xyz")
    assert calls.pop() == (7, [("bytes_like", b"xyz")])
    instance.write(bytearray(b"hi"))
    assert calls.pop() == (7, [("bytes_like", b"hi")])
    instance.write(["a", "b"])
    slot, args = calls.pop()
    assert slot == 6 and args[0][0] == "items"

    instance.submit(mv_i32)
    slot, args = calls.pop()
    assert slot == 8 and [v.payload for v in args[0][1]] == [65536, -5, 61]
    instance.send(mv_i32)
    slot, args = calls.pop()
    assert slot == 11 and [v.payload for v in args[0][1]] == [65536, -5, 61]

    for payload, expected in [
        (b"raw", b"raw"),
        (bytearray(b"arr"), b"arr"),
        (mv_u8, b"abc"),
        (mv_u8_at, b"buf"),
    ]:
        instance.submit(payload)
        assert calls.pop() == (10, [("bytes_like", expected)])
        expect_type_error(lambda p=payload: instance.send(p))

    instance.echo(mv_u8)
    assert calls.pop() == (13, [("bytes_like", b"abc")])
    instance.echo(mv_u8_at)
    assert calls.pop() == (13, [("bytes_like", b"buf")])
    instance.echo(42)
    assert calls.pop() == (14, [42])
    for non_u8_view in (mv_2d, mv_0d, mv_signed, mv_i32):
        expect_type_error(lambda v=non_u8_view: instance.echo(v))
finally:
    mv_0d.release()
    mv_2d.release()
    mv_u8_at.release()
    mv_u8.release()
    mv_signed.release()
    mv_i32.release()

print("stub-array-overload-ok")
"#
    };

    let output = Command::new(&python)
        .args(["-B", "-c", &common::with_projection_stub(script)])
        .env("PYTHONPATH", &fixture.0)
        .output()
        .expect("spawn python");
    assert!(
        output.status.success(),
        "python array overload dispatch test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}
