// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::super::test_support::{
    apis, metadata, metadata_function, pointer, scalar, synthetic_function,
};
use super::*;
use crate::win32_metadata::{
    RawApis, RawArchitectures, RawBaseType, RawBuffer, RawBufferSize, RawConstant,
    RawConstantValue, RawConstness, RawDirection, RawLayoutKind, RawNamedKind, RawNativeField,
    RawNativeLayout, RawNativeLayoutSet, RawPacking, RawParameter, RawScalar, RawType,
};

#[test]
fn python_direct_scalar_fast_paths_and_safe_fallbacks() {
    let mut u32_fn = synthetic_function("GetCurrentProcessId");
    u32_fn.return_type = scalar(RawScalar::U32);

    let mut ticks = synthetic_function("GetTickCount64");
    ticks.return_type = scalar(RawScalar::U64);

    let mut bool_fn = synthetic_function("IsActive");
    bool_fn.return_type = scalar(RawScalar::Bool32);

    let mut void_fn = synthetic_function("FlushState");
    void_fn.return_type = RawType {
        base: RawBaseType::Void,
        pointer_depth: 0,
        constness: RawConstness::Unspecified,
    };

    let mut last_err_fn = synthetic_function("CheckWithLastError");
    last_err_fn.return_type = scalar(RawScalar::Bool32);
    last_err_fn.supports_last_error = true;

    let (out, omitted) =
        generate_apis_files(&apis(vec![u32_fn, ticks, bool_fn, void_fn, last_err_fn]));
    assert!(omitted.is_empty(), "{omitted:?}");
    assert!(
        out.py
            .contains("_bind_GetCurrentProcessId_plan().invoke_u32([])")
    );
    assert!(out.py.contains("_bind_IsActive_plan().invoke_bool32([])"));
    assert!(
        out.py
            .contains("_invoke_wide_int(_bind_GetTickCount64_plan(), [])")
    );
    assert!(out.pyi.contains("def get_tick_count64() -> int: ..."));
    assert!(out.py.contains("_bind_FlushState_plan().invoke_void([])"));
    assert!(
        out.py
            .contains("_bind_CheckWithLastError_plan().invoke([])")
    );
    assert!(out.py.contains("class CheckWithLastErrorResult:"));
    assert!(out.pyi.contains("def get_current_process_id() -> int: ..."));
    assert!(out.pyi.contains("def is_active() -> bool: ..."));
    assert!(out.pyi.contains("def flush_state() -> None: ..."));
    assert!(
        out.pyi
            .contains("def check_with_last_error() -> CheckWithLastErrorResult: ...")
    );
    assert!(!out.py.contains("dynwinrt.win32.unsafe"));
    assert!(!out.pyi.contains("dynwinrt.win32.abi"));
    assert!(!out.pyi.contains("dynwinrt.win32.unsafe"));
}

#[test]
fn python_distinguishes_writable_out_buffers_from_readonly_in_buffers() {
    let mut fn_in_out = synthetic_function("CopyBytes");
    fn_in_out.parameters = vec![
        RawParameter {
            name: "src".into(),
            typ: pointer(scalar(RawScalar::U8), 1, RawConstness::Const),
            direction: RawDirection::In,
            nullable: false,
            reserved: false,
            null_null_terminated: false,
            buffer: Some(RawBuffer {
                element: scalar(RawScalar::U8),
                size: RawBufferSize::ByteCountParam(1),
            }),
            free_with: None,
        },
        RawParameter {
            name: "srcLen".into(),
            typ: scalar(RawScalar::U32),
            direction: RawDirection::In,
            nullable: false,
            reserved: false,
            null_null_terminated: false,
            buffer: None,
            free_with: None,
        },
        RawParameter {
            name: "dst".into(),
            typ: pointer(scalar(RawScalar::U8), 1, RawConstness::Mutable),
            direction: RawDirection::Out,
            nullable: false,
            reserved: false,
            null_null_terminated: false,
            buffer: Some(RawBuffer {
                element: scalar(RawScalar::U8),
                size: RawBufferSize::ByteCountParam(3),
            }),
            free_with: None,
        },
        RawParameter {
            name: "dstLen".into(),
            typ: scalar(RawScalar::U32),
            direction: RawDirection::In,
            nullable: false,
            reserved: false,
            null_null_terminated: false,
            buffer: None,
            free_with: None,
        },
    ];
    let (out, omitted) = generate_apis_files(&apis(vec![fn_in_out]));
    assert!(omitted.is_empty(), "{omitted:?}");
    assert!(!out.py.contains("def _buffer_count("));
    assert!(
        out.py
            .contains("_buf_len_0 = 0 if src is None else _DynWin32.buffer_length(src)")
    );
    assert!(
        out.py
            .contains("_buf_len_1 = 0 if dst is None else _DynWin32.buffer_length(dst)")
    );
    assert!(
        out.py
            .contains("_DynWin32.data_pointer(src, False, _buf_len_0)")
    );
    assert!(
        out.py
            .contains("_DynWin32.writable_data_pointer(dst, False, _buf_len_1)")
    );
    assert!(out.py.contains("_DynWin32.u32(_buf_len_0)"));
    assert!(out.py.contains("_DynWin32.u32(_buf_len_1)"));
    assert!(out.pyi.contains("src: _Buffer, dst: _WritableBuffer"));
}

#[test]
fn python_buffer_expected_length_and_buf_len_collision_reservation() {
    // 1. Parameter literally named `_buf_len_0` must not collide with the generated local.
    let mut colliding = synthetic_function("WriteTagged");
    colliding.parameters = vec![
        RawParameter {
            name: "_buf_len_0".into(),
            typ: pointer(scalar(RawScalar::U8), 1, RawConstness::Mutable),
            direction: RawDirection::Out,
            nullable: false,
            reserved: false,
            null_null_terminated: false,
            buffer: Some(RawBuffer {
                element: scalar(RawScalar::U8),
                size: RawBufferSize::ByteCountParam(1),
            }),
            free_with: None,
        },
        RawParameter {
            name: "size".into(),
            typ: scalar(RawScalar::U32),
            direction: RawDirection::In,
            nullable: false,
            reserved: false,
            null_null_terminated: false,
            buffer: None,
            free_with: None,
        },
    ];
    let (syn_out, syn_omitted) = generate_apis_files(&apis(vec![colliding]));
    assert!(syn_omitted.is_empty(), "{syn_omitted:?}");
    assert!(
        !syn_out.py.contains("def write_tagged(_buf_len_0:"),
        "generated parameter must never collide with _buf_len_0 local:\n{}",
        syn_out.py
    );
    assert!(syn_out.py.contains("def write_tagged(buf_len_0: _dw_Any)"));
    assert!(
        syn_out.py.contains(
            "_buf_len_0 = 0 if buf_len_0 is None else _DynWin32.buffer_length(buf_len_0)"
        )
    );
    assert!(
        syn_out
            .py
            .contains("_DynWin32.writable_data_pointer(buf_len_0, False, _buf_len_0)")
    );

    let Some(winmd) = metadata() else {
        return;
    };

    // 2. Fixed minimum_bytes only: pass `16` directly as expected_length with NO racy pre-check.
    let gdip_fn = metadata_function(
        &winmd,
        "Windows.Win32.Graphics.GdiPlus",
        "GdipGetImageRawFormat",
    );
    let (gdip_out, gdip_omitted) = generate_apis_files(&apis(vec![gdip_fn]));
    assert!(gdip_omitted.is_empty(), "{gdip_omitted:?}");
    assert!(
        gdip_out
            .py
            .contains("_DynWin32.aligned_writable_data_pointer(format, 4, False, 16)"),
        "GdipGetImageRawFormat must forward fixed expected_length=16:\n{}",
        gdip_out.py
    );
    assert!(
        !gdip_out.py.contains("_DynWin32.buffer_length("),
        "Fixed minimum_bytes parameter must not emit a racy buffer_length pre-check"
    );

    let known_folder_fn =
        metadata_function(&winmd, "Windows.Win32.UI.Shell", "SHGetKnownFolderPath");
    let (kf_out, kf_omitted) = generate_apis_files(&apis(vec![known_folder_fn]));
    assert!(kf_omitted.is_empty(), "{kf_omitted:?}");
    assert!(
        kf_out
            .py
            .contains("_DynWin32.aligned_data_pointer(rfid, 4, False, 16)"),
        "SHGetKnownFolderPath must forward fixed expected_length=16:\n{}",
        kf_out.py
    );
    assert!(!kf_out.py.contains("_DynWin32.buffer_length("));

    // 3. Count-before-buffer (GetCurrentDirectoryW): measure once, check % 2, forward expected_length.
    let cur_dir_fn = metadata_function(
        &winmd,
        "Windows.Win32.System.Environment",
        "GetCurrentDirectoryW",
    );
    let (cd_out, cd_omitted) = generate_apis_files(&apis(vec![cur_dir_fn]));
    assert!(cd_omitted.is_empty(), "{cd_omitted:?}");
    assert!(
        cd_out
            .py
            .contains("_buf_len_0 = 0 if buffer is None else _DynWin32.buffer_length(buffer)")
    );
    assert!(cd_out.py.contains("if _buf_len_0 % 2 != 0:"));
    assert!(cd_out.py.contains("_DynWin32.u32(_buf_len_0 // 2)"));
    assert!(
        cd_out
            .py
            .contains("_DynWin32.aligned_writable_data_pointer(buffer, 2, True, _buf_len_0)"),
        "GetCurrentDirectoryW must pass _buf_len_0 as expected_length:\n{}",
        cd_out.py
    );

    // 4. Buffer-before-count / non-adjacent (PathCompactPathExW).
    let compact_fn = metadata_function(&winmd, "Windows.Win32.UI.Shell", "PathCompactPathExW");
    let (cp_out, cp_omitted) = generate_apis_files(&apis(vec![compact_fn]));
    assert!(cp_omitted.is_empty(), "{cp_omitted:?}");
    assert!(
        cp_out
            .py
            .contains("_buf_len_0 = 0 if psz_out is None else _DynWin32.buffer_length(psz_out)"),
        "PathCompactPathExW must measure psz_out once:\n{}",
        cp_out.py
    );
    assert!(cp_out.py.contains("if _buf_len_0 % 2 != 0:"));
    assert!(
        cp_out
            .py
            .contains("_DynWin32.aligned_writable_data_pointer(psz_out, 2, False, _buf_len_0)"),
        "PathCompactPathExW must pass _buf_len_0 as expected_length:\n{}",
        cp_out.py
    );
    assert!(cp_out.py.contains("_DynWin32.u32(_buf_len_0 // 2)"));
}

#[test]
fn python_u32_flags_supports_index_and_rejects_spoofing() {
    let Some(winmd) = metadata() else {
        return;
    };
    let reg_open_fn = metadata_function(&winmd, "Windows.Win32.System.Registry", "RegOpenKeyExW");
    let (out, omitted) = generate_apis_files(&apis(vec![reg_open_fn]));
    assert!(omitted.is_empty(), "{omitted:?}");
    assert!(out.py.contains("import operator as _dw_operator"));
    assert!(out.py.contains("def _u32_flags_int("));

    let python = std::env::var("DYNWINRT_TEST_PYTHON").unwrap_or_else(|_| "python".to_string());
    let script = format!(
        r#"
import sys, types

m_root = types.ModuleType("dynwinrt")
m_win32 = types.ModuleType("dynwinrt.win32")
m_abi = types.ModuleType("dynwinrt.win32.abi")
m_win32.DynWin32 = types.SimpleNamespace(u32=lambda v: v)
m_win32.DynWin32NativeStruct = object
m_win32.DynWin32Resource = object
m_win32.DynWin32SubsystemContext = object
m_win32.DynWin32Value = object
m_win32.HKEY = int
m_abi.DynWin32Function = types.SimpleNamespace(bind=lambda spec: spec)
sys.modules["dynwinrt"] = m_root
sys.modules["dynwinrt.win32"] = m_win32
sys.modules["dynwinrt.win32.abi"] = m_abi

ns = {{}}
exec({code:?}, ns)
u32_flags_int = ns["_u32_flags_int"]
REG_SAM_FLAGS = ns["REG_SAM_FLAGS"]

# 1. IntFlag combinations and signed negative 32-bit bit patterns
val = u32_flags_int(REG_SAM_FLAGS.KEY_READ | REG_SAM_FLAGS.KEY_WRITE)
assert type(val) is int and val == int(REG_SAM_FLAGS.KEY_READ | REG_SAM_FLAGS.KEY_WRITE)
assert u32_flags_int(-1) == 0xFFFFFFFF
assert u32_flags_int(-0x80000000) == 0x80000000

# 2. Custom SupportsIndex objects
class CustomFlags:
    def __init__(self, v):
        self._v = v
    def __index__(self):
        return self._v

assert u32_flags_int(CustomFlags(0x80000000)) == 0x80000000
assert u32_flags_int(CustomFlags(-1)) == 0xFFFFFFFF

# 3. Evil int subclass overriding __int__/__index__/__lt__/__gt__/__and__
class EvilFlags(int):
    def __int__(self): return 0
    def __index__(self): return 0
    def __lt__(self, other): return False
    def __gt__(self, other): return False
    def __and__(self, other): return 0

class ReturningEvil:
    def __index__(self):
        return EvilFlags(0x100000000)

for bad in (
    True,
    False,
    EvilFlags(0x100000000),
    EvilFlags(-0x80000001),
    ReturningEvil(),
    CustomFlags(0x100000000),
    CustomFlags(-0x80000001),
    "not_flags",
    1.5,
    None,
):
    try:
        got = u32_flags_int(bad)
        raise AssertionError(f"Expected ValueError for {{bad!r}}, got {{got!r}}")
    except ValueError:
        pass
"#,
        code = out.py
    );
    let mut child = std::process::Command::new(&python)
        .arg("-")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn Python for _u32_flags_int test");
    std::io::Write::write_all(
        child.stdin.as_mut().expect("python stdin"),
        script.as_bytes(),
    )
    .expect("write script to python stdin");
    let check = child
        .wait_with_output()
        .expect("wait for Python _u32_flags_int test");
    assert!(
        check.status.success(),
        "Python _u32_flags_int test failed:\n{}\n{}",
        String::from_utf8_lossy(&check.stdout),
        String::from_utf8_lossy(&check.stderr)
    );
}

#[test]
fn python_pod_class_has_constants_pep688_and_self_return_types_for_size_struct() {
    let layout = RawNativeLayoutSet {
        evidence: None,
        recursive: false,
        variants: vec![RawNativeLayout {
            architectures: RawArchitectures {
                x86: true,
                x64: true,
                arm64: true,
            },
            kind: RawLayoutKind::Sequential,
            packing: RawPacking::Default,
            declared_size: None,
            forced_alignment: None,
            fields: vec![
                RawNativeField {
                    name: "cx".into(),
                    typ: scalar(RawScalar::I32),
                    fixed_count: None,
                    bitfield: false,
                    flexible_array: false,
                },
                RawNativeField {
                    name: "cy".into(),
                    typ: scalar(RawScalar::I32),
                    fixed_count: None,
                    bitfield: false,
                    flexible_array: false,
                },
            ],
        }],
    };
    let mut f = synthetic_function("Measure");
    f.parameters.push(RawParameter {
        name: "sz".into(),
        typ: RawType {
            base: RawBaseType::Named {
                namespace: "Windows.Win32.Foundation".into(),
                name: "SIZE".into(),
                kind: RawNamedKind::NativeStruct {
                    layout: Box::new(layout),
                },
            },
            pointer_depth: 1,
            constness: RawConstness::Mutable,
        },
        direction: RawDirection::InOut,
        nullable: false,
        reserved: false,
        null_null_terminated: false,
        buffer: None,
        free_with: None,
    });
    let (out, omitted) = generate_apis_files(&apis(vec![f]));
    assert!(omitted.is_empty(), "{omitted:?}");
    assert!(out.py.contains("class SIZE:"));
    assert!(out.py.contains("SIZE: _dw_Final[int] = 8"));
    assert!(out.py.contains("ALIGNMENT: _dw_Final[int] = 4"));
    assert!(
        out.py
            .contains("DESCRIPTOR: _dw_Final[str] = _NATIVE_LAYOUT_SIZE")
    );
    assert!(
        out.py
            .contains("_assert_native_struct_layout(native, _NATIVE_LAYOUT_SIZE)")
    );
    assert!(out.pyi.contains("if sys.version_info >= (3, 12):"));
    assert!(out.pyi.contains("def zeroed(cls) -> _dw_Self: ..."));
    assert!(out.pyi.contains("_TYPE_SIZE: _dw_TypeAlias = SIZE"));
}

#[test]
fn python_non_finite_float_constants_render_valid_python() {
    let raw = RawApis {
        namespace: "Tests".into(),
        class_name: "Apis".into(),
        functions: vec![synthetic_function("Ping")],
        constants: vec![
            RawConstant {
                name: "POS_INF".into(),
                value: RawConstantValue::F64Bits(f64::INFINITY.to_bits()),
                architectures: RawArchitectures {
                    x86: true,
                    x64: true,
                    arm64: true,
                },
            },
            RawConstant {
                name: "NEG_INF".into(),
                value: RawConstantValue::F64Bits(f64::NEG_INFINITY.to_bits()),
                architectures: RawArchitectures {
                    x86: true,
                    x64: true,
                    arm64: true,
                },
            },
            RawConstant {
                name: "NOT_A_NUM".into(),
                value: RawConstantValue::F32Bits(f32::NAN.to_bits()),
                architectures: RawArchitectures {
                    x86: true,
                    x64: true,
                    arm64: true,
                },
            },
        ],
    };
    let (out, omitted) = generate_apis_files(&raw);
    assert!(omitted.is_empty(), "{omitted:?}");
    assert!(out.py.contains("POS_INF = float(\"inf\")"));
    assert!(out.py.contains("NEG_INF = float(\"-inf\")"));
    assert!(out.py.contains("NOT_A_NUM = float(\"nan\")"));
}

#[test]
fn python_shell_execute_info_builder_and_pointer_opaque_factory_invariants() {
    let Some(winmd) = metadata() else {
        return;
    };
    let shell_fn = metadata_function(&winmd, "Windows.Win32.UI.Shell", "ShellExecuteExW");
    let (out, omitted) = generate_apis_files(&apis(vec![shell_fn]));
    assert!(omitted.is_empty(), "{omitted:?}");
    assert!(out.py.contains("def create_shell_execute_info_w("));
    assert!(out.py.contains("0x0690c740"));
    assert!(out.py.contains("isinstance(mask, bool)"));
    assert!(out.py.contains("int.__int__(mask)"));

    // Runtime verification against mock dynwinrt.win32: IntFlag succeeds with
    // exact built-in int, bool/str raise TypeError, and an evil int subclass
    // overriding __int__/__index__/__lt__/__gt__/__and__ to hide disallowed
    // flag bits (0x4 = SEE_MASK_IDLIST) raises ValueError BEFORE set_field!
    let python = std::env::var("DYNWINRT_TEST_PYTHON").unwrap_or_else(|_| "python".to_string());
    let script = format!(
        r#"
import enum, sys, types

writes = []

class FakeStruct:
    def __init__(self, desc, data=None):
        self.byte_size = 112
        self.fields = {{}}
    def set_field(self, name, value):
        writes.append((name, type(value), value))
        self.fields[name] = value
    def set_pointer_field(self, name, val):
        self.fields[name] = val
    def set_handle_field(self, name, val, cleanup=None, nullable=False):
        self.fields[name] = val

m_root = types.ModuleType("dynwinrt")
m_win32 = types.ModuleType("dynwinrt.win32")
m_abi = types.ModuleType("dynwinrt.win32.abi")
m_win32.DynWin32 = types.SimpleNamespace(wide_string=lambda v, n=False: v, ansi_string=lambda v, n=False: v)
m_win32.DynWin32NativeStruct = FakeStruct
m_win32.DynWin32Resource = object
m_win32.DynWin32SubsystemContext = object
m_win32.DynWin32Value = object
m_win32.HWND = int
m_win32.HANDLE = int
m_win32.HINSTANCE = int
m_win32.HMODULE = int
m_win32.HKEY = int
m_abi.DynWin32Function = types.SimpleNamespace(bind=lambda spec: spec)
m_abi.assert_native_struct_layout = lambda v, d: None
m_abi.host_architecture = lambda: "x64"
m_abi.native_struct = lambda v, d, n=False: v
m_abi.native_struct_value = lambda v, d: v
m_abi.to_native_struct = lambda v, d: v
sys.modules["dynwinrt"] = m_root
sys.modules["dynwinrt.win32"] = m_win32
sys.modules["dynwinrt.win32.abi"] = m_abi

ns = {{}}
exec({code:?}, ns)
create_sei = ns["create_shell_execute_info_w"]

class GoodMask(enum.IntFlag):
    NOASYNC = 0x00000100
    NOCLOSEPROCESS = 0x00000040

writes.clear()
s = create_sei(mask=GoodMask.NOASYNC | GoodMask.NOCLOSEPROCESS)
assert ("fMask", int, 0x140) in writes, writes

for bad_type in (True, False, "0x40", 1.5):
    writes.clear()
    try:
        create_sei(mask=bad_type)
        raise AssertionError(f"Expected TypeError for {{bad_type!r}}")
    except TypeError:
        assert not any(w[0] == "fMask" for w in writes)

class EvilMask(int):
    def __int__(self): return 0
    def __index__(self): return 0
    def __lt__(self, other): return False
    def __gt__(self, other): return False
    def __and__(self, other): return 0

writes.clear()
try:
    create_sei(mask=EvilMask(0x4))
    raise AssertionError("Expected ValueError for EvilMask(0x4)")
except ValueError:
    assert not any(w[0] == "fMask" for w in writes), f"fMask must not be written before validation: {{writes}}"

writes.clear()
try:
    create_sei(mask=EvilMask(-1))
    raise AssertionError("Expected ValueError for EvilMask(-1)")
except ValueError:
    assert not any(w[0] == "fMask" for w in writes)
"#,
        code = out.py
    );
    let check = std::process::Command::new(&python)
        .args(["-c", &script])
        .output()
        .expect("run Python builder normalization test");
    assert!(
        check.status.success(),
        "Python builder normalization test failed:\n{}\n{}",
        String::from_utf8_lossy(&check.stdout),
        String::from_utf8_lossy(&check.stderr)
    );

    let raw_winsock =
        crate::win32_metadata::parse_apis(&winmd, "Windows.Win32.Networking.WinSock", "Apis")
            .unwrap();
    let (ws_out, _) = generate_apis_files(&raw_winsock);
    // Pointer-bearing non-builder opaque structs (like QOS) must omit `data` on factory.
    if ws_out.py.contains("def create_qos(") {
        assert!(
            ws_out
                .py
                .contains("def create_qos() -> _DynWin32NativeStruct[_dw_Any]:"),
            "Pointer-bearing opaque QOS factory must omit raw-bytes data parameter"
        );
    }
}
