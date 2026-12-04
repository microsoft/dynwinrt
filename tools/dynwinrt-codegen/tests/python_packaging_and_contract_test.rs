// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg(windows)]

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use windows_metadata::{FieldAttributes, Type, TypeAttributes, Value, writer};

static NEXT: AtomicU64 = AtomicU64::new(0);
const DLL: &str = "Microsoft.WindowsAppRuntime.Bootstrap.dll";

struct Fixture(PathBuf);

impl Fixture {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "dpc-{tag}-{}-{}",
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

fn succeeded(output: &Output) {
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

fn pe(machine: u16) -> Vec<u8> {
    fn u16_at(bytes: &mut [u8], offset: usize, value: u16) {
        bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }
    fn u32_at(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    let mut bytes = vec![0; 0x600];
    bytes[0..2].copy_from_slice(b"MZ");
    u32_at(&mut bytes, 0x3c, 0x80);
    bytes[0x80..0x84].copy_from_slice(b"PE\0\0");
    u16_at(&mut bytes, 0x84, machine);
    u16_at(&mut bytes, 0x86, 1);
    let optional_size = 0xf0_u16;
    u16_at(&mut bytes, 0x94, optional_size);
    u16_at(&mut bytes, 0x96, 0x2022);
    let optional = 0x98;
    u16_at(&mut bytes, optional, 0x20b);
    u32_at(&mut bytes, optional + 16, 0x1100);
    u32_at(&mut bytes, optional + 20, 0x1000);
    u32_at(&mut bytes, optional + 32, 0x1000);
    u32_at(&mut bytes, optional + 36, 0x200);
    u32_at(&mut bytes, optional + 56, 0x2000);
    u32_at(&mut bytes, optional + 60, 0x200);
    u16_at(&mut bytes, optional + 68, 3);
    let directories = optional + 112;
    u32_at(&mut bytes, directories - 4, 16);
    u32_at(&mut bytes, directories, 0x1000);
    u32_at(&mut bytes, directories + 4, 0xa0);
    let section = optional + usize::from(optional_size);
    bytes[section..section + 5].copy_from_slice(b".text");
    u32_at(&mut bytes, section + 8, 0x400);
    u32_at(&mut bytes, section + 12, 0x1000);
    u32_at(&mut bytes, section + 16, 0x400);
    u32_at(&mut bytes, section + 20, 0x200);
    u32_at(&mut bytes, section + 36, 0x60000020);
    u32_at(&mut bytes, 0x20c, 0x1060);
    u32_at(&mut bytes, 0x210, 1);
    u32_at(&mut bytes, 0x214, 1);
    u32_at(&mut bytes, 0x218, 1);
    u32_at(&mut bytes, 0x21c, 0x1030);
    u32_at(&mut bytes, 0x220, 0x1034);
    u32_at(&mut bytes, 0x224, 0x1038);
    u32_at(&mut bytes, 0x230, 0x1100);
    u32_at(&mut bytes, 0x234, 0x1080);
    bytes[0x260..0x26c].copy_from_slice(b"fixture.dll\0");
    let export = b"MddBootstrapInitialize2\0";
    bytes[0x280..0x280 + export.len()].copy_from_slice(export);
    bytes[0x300] = 0xc3;
    bytes
}

fn synthetic_winmd(path: &Path) {
    let mut file = writer::File::new("PackagingFixture");
    let base = file.TypeRef("System", "Enum");
    file.TypeDef(
        "Contoso.Packaging",
        "Mode",
        writer::TypeDefOrRef::TypeRef(base),
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
    );
    file.Field(
        "value__",
        &Type::I32,
        FieldAttributes::Public | FieldAttributes::SpecialName | FieldAttributes::RTSpecialName,
    );
    let member = file.Field(
        "Fast",
        &Type::named("Contoso.Packaging", "Mode"),
        FieldAttributes::Public
            | FieldAttributes::Static
            | FieldAttributes::Literal
            | FieldAttributes::HasDefault,
    );
    file.Constant(writer::HasConstant::Field(member), &Value::I32(1));
    fs::write(path, file.into_stream()).unwrap();
}

#[test]
fn emit_wheel_rejects_js_and_respects_dry_run() {
    let fixture = Fixture::new("cli");
    let winmd = fixture.0.join("Fixture.winmd");
    synthetic_winmd(&winmd);
    let output = fixture.0.join("pkg_out");

    let js_err = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--namespace",
            "Contoso.Packaging",
            "--lang",
            "js",
            "--emit-wheel",
            "--output",
        ])
        .arg(&output)
        .output()
        .unwrap();
    assert!(!js_err.status.success());
    assert!(
        String::from_utf8_lossy(&js_err.stderr).contains("--emit-wheel requires --lang py"),
        "{}",
        String::from_utf8_lossy(&js_err.stderr)
    );
    assert!(!output.exists());

    let dry = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--namespace",
            "Contoso.Packaging",
            "--lang",
            "py",
            "--emit-wheel",
            "--dry-run",
            "--output",
        ])
        .arg(&output)
        .output()
        .unwrap();
    succeeded(&dry);
    assert!(!output.exists());
}

#[test]
fn zero_dep_backend_and_emit_wheel_install_offline_standard_editable_and_sdist() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        return;
    };
    let python = common::resolve_python();
    let fixture = Fixture::new("offline");
    let project = fixture.0.join("uri_pkg");

    let out = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--namespace",
            "Windows.Foundation",
            "--class-name",
            "Uri",
            "--lang",
            "py",
            "--emit-wheel",
            "--output",
        ])
        .arg(&project)
        .output()
        .unwrap();
    succeeded(&out);

    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Emitted wheel "), "{stdout}");
    assert!(!project.join("setup.cfg").exists());
    assert!(project.join("_dynwinrt_build.py").is_file());

    let pyproject = fs::read_to_string(project.join("pyproject.toml")).unwrap();
    assert!(pyproject.contains("requires = []"), "{pyproject}");
    assert!(
        pyproject.contains("build-backend = \"_dynwinrt_build\""),
        "{pyproject}"
    );
    assert!(pyproject.contains("backend-path = [\".\"]"), "{pyproject}");
    assert!(
        pyproject.contains(&format!("dynwinrt>={},<", env!("CARGO_PKG_VERSION"))),
        "{pyproject}"
    );

    // Verify deduplication & unused-import elimination on CLI output for Uri.
    let uri_py =
        fs::read_to_string(project.join("src/uri_pkg/windows__foundation__uri.py")).unwrap();
    assert!(
        uri_py.contains(
            "from .windows__foundation__i_stringable import IID_IStringable, IStringable"
        ),
        "shared required interface should be imported rather than duplicated:\n{uri_py}"
    );
    assert!(
        uri_py.contains("_IStringable = IStringable._dynwinrt_interface_reg"),
        "shared required interface registration should be reused:\n{uri_py}"
    );
    assert!(
        !uri_py.contains("\nclass IStringable"),
        "shared required interface must not be duplicated inline:\n{uri_py}"
    );
    assert!(
        !uri_py.contains("_dynwinrt_datetime_to_ticks"),
        "unused runtime helpers must not be imported:\n{uri_py}"
    );

    // 1. Validate --emit-wheel output ZIP integrity & RECORD hashes, and install offline.
    let emitted_wheel = fs::read_dir(project.join("dist"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "whl"))
        .expect("emitted wheel under dist/");
    assert!(
        emitted_wheel
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with("-py3-none-any.whl"),
        "{}",
        emitted_wheel.display()
    );

    let verify_script = r#"
import base64, csv, hashlib, io, pathlib, sys, zipfile
wheel = pathlib.Path(sys.argv[1])
with zipfile.ZipFile(wheel) as zf:
    assert zf.testzip() is None
    names = set(zf.namelist())
    assert "uri_pkg/__init__.py" in names
    assert "uri_pkg/py.typed" in names
    assert "uri_pkg/windows/foundation/uri.pyi" in names
    assert not any(n.startswith(("src/", "_dynwinrt_build")) for n in names), names
    record_name = next(n for n in names if n.endswith(".dist-info/RECORD"))
    rows = list(csv.reader(io.StringIO(zf.read(record_name).decode("utf-8"))))
    recorded = {}
    for path, digest, size in rows:
        if path == record_name:
            assert digest == "" and size == ""
            continue
        data = zf.read(path)
        expected_digest = "sha256=" + base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b"=").decode("ascii")
        assert digest == expected_digest, f"{path}: {digest} != {expected_digest}"
        assert int(size) == len(data), f"{path}: {size} != {len(data)}"
        recorded[path] = True
    assert set(recorded) | {record_name} == names
print("wheel-ok")
"#;
    let check = Command::new(&python)
        .args(["-I", "-c", verify_script])
        .arg(&emitted_wheel)
        .output()
        .unwrap();
    succeeded(&check);
    assert!(String::from_utf8_lossy(&check.stdout).contains("wheel-ok"));

    // 2. Offline standard install directly from source (default build isolation, --no-index!).
    let target_src = fixture.0.join("install-src");
    succeeded(
        &Command::new(&python)
            .args([
                "-m",
                "pip",
                "install",
                "--no-deps",
                "--no-index",
                "--target",
            ])
            .arg(&target_src)
            .arg(&project)
            .output()
            .unwrap(),
    );
    assert!(target_src.join("uri_pkg/__init__.py").is_file());
    assert!(target_src.join("uri_pkg/py.typed").is_file());
    assert!(!target_src.join("_dynwinrt_build.py").exists());

    // 3. Offline install from --emit-wheel.
    let target_whl = fixture.0.join("install-whl");
    succeeded(
        &Command::new(&python)
            .args([
                "-m",
                "pip",
                "install",
                "--no-deps",
                "--no-index",
                "--target",
            ])
            .arg(&target_whl)
            .arg(&emitted_wheel)
            .output()
            .unwrap(),
    );
    assert!(target_whl.join("uri_pkg/__init__.py").is_file());
    assert!(target_whl.join("uri_pkg/py.typed").is_file());

    // 4. Offline editable install (-e) into an isolated venv with NO setuptools/wheel.
    let editable_venv = fixture.0.join("editable-venv");
    succeeded(
        &Command::new(&python)
            .args(["-m", "venv"])
            .arg(&editable_venv)
            .output()
            .unwrap(),
    );
    let venv_python = editable_venv.join("Scripts/python.exe");
    succeeded(
        &Command::new(&venv_python)
            .args(["-m", "pip", "install", "--no-deps", "--no-index", "-e"])
            .arg(&project)
            .output()
            .unwrap(),
    );
    let pth = editable_venv.join("Lib/site-packages/uri_pkg.pth");
    assert!(pth.is_file(), "editable install must write uri_pkg.pth");
    assert_eq!(
        PathBuf::from(fs::read_to_string(&pth).unwrap().trim()),
        project
            .join("src")
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .strip_prefix(r"\\?\")
            .map(PathBuf::from)
            .unwrap_or_else(|| project.join("src"))
    );

    // 5. Offline sdist build + rebuild wheel from sdist using _dynwinrt_build.
    let sdist_dir = fixture.0.join("sdist");
    let rebuilt_dir = fixture.0.join("rebuilt");
    fs::create_dir_all(&sdist_dir).unwrap();
    fs::create_dir_all(&rebuilt_dir).unwrap();
    succeeded(
        &Command::new(&python)
            .current_dir(&project)
            .args([
                "-I",
                "-c",
                "import sys; sys.path.insert(0, '.'); import _dynwinrt_build; print(_dynwinrt_build.build_sdist(sys.argv[1]))",
            ])
            .arg(&sdist_dir)
            .output()
            .unwrap(),
    );
    let sdist = fs::read_dir(&sdist_dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.to_string_lossy().ends_with(".tar.gz"))
        .expect("built sdist");
    succeeded(
        &Command::new(&python)
            .args([
                "-m",
                "pip",
                "wheel",
                "--no-deps",
                "--no-index",
                "--wheel-dir",
            ])
            .arg(&rebuilt_dir)
            .arg(&sdist)
            .output()
            .unwrap(),
    );
    let rebuilt_wheel = fs::read_dir(&rebuilt_dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|e| e == "whl"))
        .expect("wheel rebuilt from sdist");
    succeeded(
        &Command::new(&python)
            .args(["-I", "-c", verify_script])
            .arg(&rebuilt_wheel)
            .output()
            .unwrap(),
    );
}

#[test]
fn emit_wheel_preserves_winappsdk_platform_tags_and_entry_points() {
    let fixture = Fixture::new("winappsdk-whl");
    let winmd = fixture.0.join("Fixture.winmd");
    synthetic_winmd(&winmd);
    for (arch, machine) in [("x64", 0x8664), ("arm64", 0xaa64)] {
        let dir = fixture.0.join("dlls").join(arch);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(DLL), pe(machine)).unwrap();
    }
    let project = fixture.0.join("sdk_pkg");
    let out = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--namespace",
            "Contoso.Packaging",
            "--lang",
            "py",
            "--emit-wheel",
            "--winappsdk-version",
            "2.5",
            "--winappsdk-bootstrap-path",
        ])
        .arg(fixture.0.join("dlls/x64").join(DLL))
        .arg("--winappsdk-bootstrap-path")
        .arg(fixture.0.join("dlls/arm64").join(DLL))
        .arg("--output")
        .arg(&project)
        .output()
        .unwrap();
    succeeded(&out);

    let wheel = fs::read_dir(project.join("dist"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "whl"))
        .expect("platform-tagged wheel under dist/");
    assert!(
        wheel
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with("-py3-none-win_amd64.win_arm64.whl"),
        "{}",
        wheel.display()
    );
    let python = common::resolve_python();
    let probe = r#"
import pathlib, sys, zipfile
with zipfile.ZipFile(pathlib.Path(sys.argv[1])) as zf:
    assert zf.testzip() is None
    names = set(zf.namelist())
    wheel_meta = zf.read(next(n for n in names if n.endswith(".dist-info/WHEEL"))).decode("utf-8")
    assert "Root-Is-Purelib: false" in wheel_meta, wheel_meta
    assert "Tag: py3-none-win_amd64" in wheel_meta, wheel_meta
    assert "Tag: py3-none-win_arm64" in wheel_meta, wheel_meta
    ep = zf.read(next(n for n in names if n.endswith(".dist-info/entry_points.txt"))).decode("utf-8")
    assert "[dynwinrt.winappsdk]" in ep and "configuration = sdk_pkg._winappsdk:get_config" in ep, ep
    assert "sdk_pkg/_winappsdk.json" in names
    assert "sdk_pkg/_native/winappsdk/x64/Microsoft.WindowsAppRuntime.Bootstrap.dll" in names
    assert "sdk_pkg/_native/winappsdk/arm64/Microsoft.WindowsAppRuntime.Bootstrap.dll" in names
print("winappsdk-wheel-ok")
"#;
    let check = Command::new(&python)
        .args(["-I", "-c", probe])
        .arg(&wheel)
        .output()
        .unwrap();
    succeeded(&check);
    assert!(String::from_utf8_lossy(&check.stdout).contains("winappsdk-wheel-ok"));
}

#[test]
fn generated_package_fails_fast_on_runtime_abi_contract_mismatch() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        return;
    };
    let python = common::resolve_python();
    let fixture = Fixture::new("contract");
    let project = fixture.0.join("contract_pkg");

    succeeded(
        &Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
            .args(["generate", "--winmd"])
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
            .arg(&project)
            .output()
            .unwrap(),
    );

    let probe = r#"
import importlib, sys, types

src = sys.argv[1]
sys.path.insert(0, src)

# 1. Legacy runtime missing _require_runtime_contract fails fast on package import.
legacy = types.ModuleType("dynwinrt")
sys.modules["dynwinrt"] = legacy
try:
    importlib.import_module("contract_pkg")
except RuntimeError as exc:
    assert "missing runtime ABI contract support" in str(exc), exc
else:
    raise AssertionError("expected RuntimeError for legacy runtime")
sys.modules.pop("contract_pkg", None)

# 2. Incompatible ABI version fails fast with actionable RuntimeError.
bad_abi = types.ModuleType("dynwinrt")
def _bad_require(min_abi, max_abi_exclusive, caps=()):
    raise RuntimeError(f"Incompatible dynwinrt runtime ABI version 99: requires >={min_abi},<{max_abi_exclusive}")
bad_abi._require_runtime_contract = _bad_require
sys.modules["dynwinrt"] = bad_abi
try:
    importlib.import_module("contract_pkg")
except RuntimeError as exc:
    assert "Incompatible dynwinrt runtime ABI version 99" in str(exc), exc
else:
    raise AssertionError("expected RuntimeError for incompatible ABI version")
sys.modules.pop("contract_pkg", None)

# 3. Missing required capability fails fast with actionable RuntimeError.
missing_cap = types.ModuleType("dynwinrt")
def _missing_require(min_abi, max_abi_exclusive, caps=()):
    assert min_abi == 1 and max_abi_exclusive == 2
    assert "winrt-core" in caps and "try-query-interface" in caps
    raise RuntimeError("Incompatible dynwinrt runtime: missing required capabilities try-query-interface")
missing_cap._require_runtime_contract = _missing_require
sys.modules["dynwinrt"] = missing_cap
try:
    importlib.import_module("contract_pkg")
except RuntimeError as exc:
    assert "missing required capabilities" in str(exc), exc
else:
    raise AssertionError("expected RuntimeError for missing capability")

print("contract-enforcement-ok")
"#;
    let check = Command::new(&python)
        .args(["-I", "-c", probe])
        .arg(project.join("src"))
        .output()
        .unwrap();
    succeeded(&check);
    assert!(
        String::from_utf8_lossy(&check.stdout).contains("contract-enforcement-ok"),
        "{}",
        String::from_utf8_lossy(&check.stdout)
    );
}
