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
    let class = ClassMeta {
        name: "Router".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.Router".into(),
        default_interface: Some(InterfaceMeta {
            name: "IRouter".into(),
            namespace: "Contoso".into(),
            iid: "22222222-2222-2222-2222-222222222222".into(),
            methods: vec![
                // String[] sorts before U8[] in dispatch order, so bytes/bytearray/memoryview
                // must be excluded from String[] and accepted by U8[].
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
                // I32[] sorts before U8[] and IBuffer, so bytes/bytearray/memoryview must not
                // hijack I32[] and must route to the U8[] peer overload (or reject when only
                // IBuffer is a peer).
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
            ],
            ..Default::default()
        }),
        ..Default::default()
    };
    let known = HashSet::from(["Router".into()]);

    let py = common::generate_class(&class, &known, &HashSet::new(), &HashSet::new());

    assert!(
        py.contains("isinstance(_bound[0], (DynWinRTArray, bytes, bytearray, memoryview, Sequence)) and not isinstance(_bound[0], str)"),
        "{py}"
    );
    assert!(
        py.contains("isinstance(_bound[0], (DynWinRTArray, Sequence)) and not isinstance(_bound[0], (str, bytes, bytearray, memoryview))"),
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
    fs::write(pkg_dir.join("router.py"), &py).unwrap();

    let python = common::resolve_python();
    let wheel_installed = Command::new(&python)
        .args(["-B", "-c", "import dynwinrt"])
        .output()
        .is_ok_and(|output| output.status.success());

    let script = if wheel_installed {
        r#"
import sys
import dynwinrt
from dynwinrt import DynWinRTArray, DynWinRTValue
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

router_mod._s_IRouter[:] = [FakeMethodHandle(slot) for slot in range(len(router_mod._s_IRouter))]
instance = object.__new__(router_mod.Router)
instance._obj = object()

# memoryview(b"abc") matches U8[] overload and executes cleanly via _dynwinrt_array(..., True).
mv = memoryview(b"abc")
try:
    instance.write(mv)
    slot, args = calls.pop()
    assert slot == 7, slot
    assert args[0].as_array().to_bytes() == b"abc"
finally:
    mv.release()

# Sliced memoryview also matches U8[] and preserves the slice payload.
src = bytearray(b"0123456")
sliced = memoryview(src)[2:6]
try:
    instance.write(sliced)
    slot, args = calls.pop()
    assert slot == 7, slot
    assert args[0].as_array().to_bytes() == b"2345"
finally:
    sliced.release()

# bytes and bytearray skip String[] (slot 6) and route to U8[] (slot 7).
for payload, expected in [(b"xyz", b"xyz"), (bytearray(b"hi"), b"hi")]:
    instance.write(payload)
    slot, args = calls.pop()
    assert slot == 7, (payload, slot)
    assert args[0].as_array().to_bytes() == expected

# Sequence of strings routes to String[] (slot 6).
instance.write(["alpha", "beta"])
slot, args = calls.pop()
assert slot == 6, slot
assert args[0].as_array().to_string_list() == ["alpha", "beta"]

# Plain str must match neither array overload.
try:
    instance.write("not-an-array")
except TypeError:
    pass
else:
    raise AssertionError("str unexpectedly matched array overload")

# Submit(I32[] | IBuffer | U8[]): bytes/bytearray/memoryview skip I32[] and route to U8[].
mv2 = memoryview(b"buf")
try:
    for payload, expected in [(b"raw", b"raw"), (bytearray(b"arr"), b"arr"), (mv2, b"buf")]:
        instance.submit(payload)
        slot, args = calls.pop()
        assert slot == 10, (payload, slot)
        assert args[0].as_array().to_bytes() == expected
finally:
    mv2.release()

instance.submit([10, 20, 30])
slot, args = calls.pop()
assert slot == 8, slot
assert args[0].as_array().to_i32_list() == [10, 20, 30]

native_buf = DynWinRTValue.from_bytes(b"ibuf")
try:
    instance.submit(native_buf)
    slot, args = calls.pop()
    assert slot == 9, slot
    assert args[0] is native_buf

    # Send(I32[] | IBuffer): IBuffer routes to slot 12, ints to slot 11,
    # and bytes/bytearray/memoryview must NOT misroute into I32[]!
    instance.send(native_buf)
    slot, args = calls.pop()
    assert slot == 12, slot
    assert args[0] is native_buf
finally:
    native_buf.release()

instance.send([1, 2])
slot, args = calls.pop()
assert slot == 11, slot
assert args[0].as_array().to_i32_list() == [1, 2]

mv3 = memoryview(b"nope")
try:
    for bad in (b"nope", bytearray(b"nope"), mv3):
        try:
            instance.send(bad)
        except TypeError:
            pass
        else:
            raise AssertionError(f"{bad!r} unexpectedly matched I32[] overload")
finally:
    mv3.release()

assert not calls
print("live-array-overload-ok")
"#
    } else {
        r#"
import sys, types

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

_stub = types.ModuleType("dynwinrt")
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
_stub.DynWinRTImplementationHandle = object
_stub.WinGUID = types.SimpleNamespace(parse=lambda s: s)
_inner = types.ModuleType("dynwinrt.dynwinrt")
for _name in [
    "_dynwinrt_datetime_to_ticks", "_dynwinrt_guid", "_dynwinrt_map", "_dynwinrt_new_vector",
    "_dynwinrt_ticks_to_datetime", "_dynwinrt_ticks_to_timedelta", "_dynwinrt_timedelta_to_ticks",
    "_dynwinrt_cache_projected", "_dynwinrt_projected_from_native", "_dynwinrt_track_projected",
    "_dynwinrt_uuid", "_dynwinrt_vector", "_dynwinrt_wrap_delegate_callback",
    "_active_projected_lifetime_scope",
]:
    setattr(_inner, _name, lambda *a, **kw: None)
_inner._dynwinrt_array = _array_helper
_inner._dynwinrt_bind_overload = _bind_overload
_inner._WinRTIterableMixin = type("_WinRTIterableMixin", (), {})
_inner._WinRTSequenceMixin = type("_WinRTSequenceMixin", (), {})
_inner._WinRTMappingMixin = type("_WinRTMappingMixin", (), {})
_inner._WinRTMutableSequenceMixin = type("_WinRTMutableSequenceMixin", (), {})
_inner._WinRTMutableMappingMixin = type("_WinRTMutableMappingMixin", (), {})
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

router_mod._s_IRouter[:] = [FakeMethodHandle(slot) for slot in range(len(router_mod._s_IRouter))]
instance = object.__new__(router_mod.Router)
instance._obj = object()

mv = memoryview(b"abc")
try:
    instance.write(mv)
    assert calls.pop() == (7, [("bytes_like", b"abc")])
finally:
    mv.release()

instance.write(b"xyz")
assert calls.pop() == (7, [("bytes_like", b"xyz")])
instance.write(bytearray(b"hi"))
assert calls.pop() == (7, [("bytes_like", b"hi")])
instance.write(["a", "b"])
slot, args = calls.pop()
assert slot == 6 and args[0][0] == "items"

for payload in (b"raw", bytearray(b"arr"), memoryview(b"buf")):
    instance.submit(payload)
    assert calls.pop() == (10, [("bytes_like", bytes(payload))])

for bad in (b"nope", bytearray(b"nope"), memoryview(b"nope")):
    try:
        instance.send(bad)
    except TypeError:
        pass
    else:
        raise AssertionError(f"{bad!r} unexpectedly matched I32[] overload")

print("stub-array-overload-ok")
"#
    };

    let output = Command::new(&python)
        .args(["-B", "-c", script])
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
