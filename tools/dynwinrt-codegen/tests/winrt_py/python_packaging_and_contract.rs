// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg(windows)]

use crate::common;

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
    let uri_py = fs::read_to_string(project.join("src/uri_pkg/windows/foundation/uri.py")).unwrap();
    assert!(
        !uri_py.contains(
            "from ...windows.foundation.i_stringable import IID_IStringable, IStringable"
        ),
        "shared required interface should be resolved lazily instead of eagerly imported:\n{uri_py}"
    );
    assert!(
        uri_py.contains(
            "_dynwinrt_make_shared_slot_getter(_s_IStringable, 'windows.foundation.i_stringable', 'IStringable')"
        ),
        "shared required interface registration should be reused lazily:\n{uri_py}"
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
    assert "uri_pkg/_pyinstaller/__init__.py" in names
    assert "uri_pkg/_pyinstaller/hook-uri_pkg.py" in names
    assert not any(n.startswith(("src/", "_dynwinrt_build")) for n in names), names
    for info in zf.infolist():
        assert info.external_attr == (0o100644 << 16), (info.filename, oct(info.external_attr >> 16))
    uri_info = zf.getinfo("uri_pkg/windows/foundation/uri.py")
    assert uri_info.compress_type == zipfile.ZIP_DEFLATED, uri_info.compress_type
    assert uri_info.compress_size < uri_info.file_size, (uri_info.compress_size, uri_info.file_size)
    metadata = zf.read(next(n for n in names if n.endswith(".dist-info/METADATA"))).decode("utf-8")
    assert "Requires-Python: >=3.11,<3.16" in metadata, metadata
    ep = zf.read(next(n for n in names if n.endswith(".dist-info/entry_points.txt"))).decode("utf-8")
    assert "[pyinstaller40]" in ep and "hook-dirs = uri_pkg._pyinstaller:get_hook_dirs" in ep, ep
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
    assert "[pyinstaller40]" in ep and "hook-dirs = sdk_pkg._pyinstaller:get_hook_dirs" in ep, ep
    assert "sdk_pkg/_pyinstaller/__init__.py" in names
    assert "sdk_pkg/_pyinstaller/hook-sdk_pkg.py" in names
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
    assert set(caps) == {"winrt-core", "projected-lifetime-scope", "interface-implementations",
                         "try-query-interface", "collection-views", "projection-support-v1"}
    assert "interface-implementations" in caps, caps
    raise RuntimeError("Incompatible dynwinrt runtime: missing required capabilities interface-implementations")
missing_cap._require_runtime_contract = _missing_require
sys.modules["dynwinrt"] = missing_cap
try:
    importlib.import_module("contract_pkg")
except RuntimeError as exc:
    assert "missing required capabilities" in str(exc), exc
else:
    raise AssertionError("expected RuntimeError for missing capability")
sys.modules.pop("contract_pkg", None)

# 4. Direct import of _runtime or a type module against an older dynwinrt
# lacking DynWinRTImplementationHandle/dynwinrt.dynwinrt raises the friendly
# RuntimeError (NOT ImportError) because _check_runtime_contract runs first.
old_runtime = types.ModuleType("dynwinrt")
sys.modules["dynwinrt"] = old_runtime
sys.modules.pop("dynwinrt.dynwinrt", None)
# Provide a stub parent package so importing contract_pkg._runtime directly
# bypasses contract_pkg/__init__.py and exercises _runtime.py itself.
stub_pkg = types.ModuleType("contract_pkg")
stub_pkg.__path__ = [str(pathlib.Path(src) / "contract_pkg")]
sys.modules["contract_pkg"] = stub_pkg
for submodule in ("contract_pkg._runtime", "contract_pkg.windows.foundation.uri"):
    sys.modules.pop("contract_pkg._runtime", None)
    sys.modules.pop(submodule, None)
    try:
        importlib.import_module(submodule)
    except RuntimeError as exc:
        assert "missing runtime ABI contract support" in str(exc), (submodule, exc)
    else:
        raise AssertionError(f"expected RuntimeError importing {submodule}")

print("contract-enforcement-ok")
"#;
    let probe = format!("import pathlib\n{probe}");
    let check = Command::new(&python)
        .args(["-I", "-c", &probe])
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

#[test]
fn emit_wheel_cleans_stale_wheels_handles_long_paths_and_refuses_symlinks() {
    let fixture = Fixture::new("wheel-hardening");
    let winmd = fixture.0.join("Fixture.winmd");
    synthetic_winmd(&winmd);
    let dll_dir = fixture.0.join("dlls/x64");
    fs::create_dir_all(&dll_dir).unwrap();
    fs::write(dll_dir.join(DLL), pe(0x8664)).unwrap();

    // 1. Stale wheel cleanup when switching pure py3-none-any -> platform-tagged wheel,
    //    preserving unrelated files in dist/.
    let project = fixture.0.join("stale_pkg");
    succeeded(
        &Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
            .args(["generate", "--winmd"])
            .arg(&winmd)
            .args([
                "--namespace",
                "Contoso.Packaging",
                "--lang",
                "py",
                "--emit-wheel",
                "--output",
            ])
            .arg(&project)
            .output()
            .unwrap(),
    );
    let pure_wheels: Vec<_> = fs::read_dir(project.join("dist"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(pure_wheels.len(), 1);
    assert!(pure_wheels[0].ends_with("-py3-none-any.whl"));

    // Place both an unrelated distribution wheel AND an unowned same-distribution wheel
    // in dist/ — neither may be removed because stale cleanup is ownership-based.
    let unrelated = project.join("dist/other_pkg-1.0.0-py3-none-any.whl");
    let unowned_same_dist = project.join("dist/stale_pkg-9.9.9-py3-none-any.whl");
    fs::write(&unrelated, b"keep-me").unwrap();
    fs::write(&unowned_same_dist, b"keep-same-dist-user-wheel").unwrap();

    let gen_meta_before: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(project.join(".dynwinrt-generator.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        gen_meta_before["emitted_wheel"],
        "stale_pkg-0.1.0-py3-none-any.whl"
    );

    succeeded(
        &Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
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
            .arg(dll_dir.join(DLL))
            .arg("--output")
            .arg(&project)
            .output()
            .unwrap(),
    );
    let after_wheels: Vec<_> = fs::read_dir(project.join("dist"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        !after_wheels
            .iter()
            .any(|n| n.ends_with("stale_pkg-0.1.0-py3-none-any.whl")),
        "previously emitted pure wheel must be removed: {after_wheels:?}"
    );
    assert!(
        after_wheels
            .iter()
            .any(|n| n.ends_with("-py3-none-win_amd64.whl")),
        "new platform wheel must exist: {after_wheels:?}"
    );
    assert_eq!(fs::read(&unrelated).unwrap(), b"keep-me");
    assert_eq!(
        fs::read(&unowned_same_dist).unwrap(),
        b"keep-same-dist-user-wheel"
    );
    let gen_meta_after: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(project.join(".dynwinrt-generator.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        gen_meta_after["emitted_wheel"],
        "stale_pkg-0.1.0-py3-none-win_amd64.whl"
    );

    // 2. Refuse linked/junction dist/ directory.
    let linked_project = fixture.0.join("linked_pkg");
    let external_target = fixture.0.join("external_dist");
    fs::create_dir_all(&linked_project).unwrap();
    fs::create_dir_all(&external_target).unwrap();
    let junction_status = Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(linked_project.join("dist"))
        .arg(&external_target)
        .output()
        .unwrap();
    if junction_status.status.success() {
        let err = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
            .args(["generate", "--winmd"])
            .arg(&winmd)
            .args([
                "--namespace",
                "Contoso.Packaging",
                "--lang",
                "py",
                "--emit-wheel",
                "--output",
            ])
            .arg(&linked_project)
            .output()
            .unwrap();
        assert!(!err.status.success(), "must refuse junction dist/");
        assert!(
            fs::read_dir(&external_target).unwrap().next().is_none(),
            "must not write wheel through junction"
        );
    }

    // 3. Emit wheel cleanly into a Windows long path (> 240 chars to files inside project).
    let deep = fixture
        .0
        .join("segment_one_long_directory_name_aaaa")
        .join("segment_two_long_directory_name_bbbb")
        .join("segment_three_long_directory_name_cccc")
        .join("segment_four_long_directory_name_dddd")
        .join("long_pkg");
    let deep_out = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--namespace",
            "Contoso.Packaging",
            "--lang",
            "py",
            "--emit-wheel",
            "--output",
        ])
        .arg(&deep)
        .output()
        .unwrap();
    succeeded(&deep_out);
    let deep_wheel_dir = PathBuf::from(format!(r"\\?\{}", deep.join("dist").display()));
    assert!(
        fs::read_dir(&deep_wheel_dir).unwrap().any(|e| e
            .unwrap()
            .path()
            .extension()
            .is_some_and(|ext| ext == "whl")),
        "expected wheel in long-path dist directory"
    );
}

#[test]
fn legacy_setuptools_layout_files_are_cleaned_up_while_user_files_stay() {
    let fixture = Fixture::new("legacy-cleanup");
    let winmd = fixture.0.join("Fixture.winmd");
    synthetic_winmd(&winmd);
    let project = fixture.0.join("upgrade_pkg");

    succeeded(
        &Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
            .args(["generate", "--winmd"])
            .arg(&winmd)
            .args([
                "--namespace",
                "Contoso.Packaging",
                "--lang",
                "py",
                "--output",
            ])
            .arg(&project)
            .output()
            .unwrap(),
    );

    // Simulate legacy generated setuptools files recorded in .dynwinrt-generated-files.
    fs::write(
        project.join("setup.cfg"),
        "# Generated by dynwinrt-codegen — do not edit\n[build]\nbuild_base = .b/old\n",
    )
    .unwrap();
    fs::write(
        project.join("MANIFEST.in"),
        "# Generated by dynwinrt-codegen — do not edit\ninclude src/_dynwinrt_build/wheel.py\n",
    )
    .unwrap();
    fs::create_dir_all(project.join("src/_dynwinrt_build")).unwrap();
    fs::write(
        project.join("src/_dynwinrt_build/wheel.py"),
        "# Generated by dynwinrt-codegen — do not edit\nclass BootstrapWheel: pass\n",
    )
    .unwrap();
    let inventory_path = project.join(".dynwinrt-generated-files");
    let mut inv = fs::read_to_string(&inventory_path).unwrap();
    inv.push_str("setup.cfg\nMANIFEST.in\nsrc/_dynwinrt_build/wheel.py\n");
    fs::write(&inventory_path, inv).unwrap();

    // Regenerate — all legacy generated files and empty src/_dynwinrt_build must be removed.
    succeeded(
        &Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
            .args(["generate", "--winmd"])
            .arg(&winmd)
            .args([
                "--namespace",
                "Contoso.Packaging",
                "--lang",
                "py",
                "--output",
            ])
            .arg(&project)
            .output()
            .unwrap(),
    );
    assert!(!project.join("setup.cfg").exists());
    assert!(!project.join("MANIFEST.in").exists());
    assert!(!project.join("src/_dynwinrt_build/wheel.py").exists());
    assert!(!project.join("src/_dynwinrt_build").exists());

    // User-authored setup.cfg (not in inventory / no generated header) and an
    // unrelated empty src/_dynwinrt_build directory must NOT be touched.
    fs::write(
        project.join("setup.cfg"),
        "[flake8]\nmax-line-length = 120\n",
    )
    .unwrap();
    fs::create_dir_all(project.join("src/_dynwinrt_build")).unwrap();
    succeeded(
        &Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
            .args(["generate", "--winmd"])
            .arg(&winmd)
            .args([
                "--namespace",
                "Contoso.Packaging",
                "--lang",
                "py",
                "--output",
            ])
            .arg(&project)
            .output()
            .unwrap(),
    );
    assert_eq!(
        fs::read_to_string(project.join("setup.cfg")).unwrap(),
        "[flake8]\nmax-line-length = 120\n"
    );
    assert!(
        project.join("src/_dynwinrt_build").is_dir(),
        "unrelated empty src/_dynwinrt_build directory must not be removed"
    );
}

#[test]
fn build_backend_and_transactional_emit_wheel_reject_links_missing_source_and_bad_versions() {
    let fixture = Fixture::new("backend-hardening");
    let winmd = fixture.0.join("Fixture.winmd");
    synthetic_winmd(&winmd);
    let project = fixture.0.join("hardened_pkg");
    let python = common::resolve_python();

    succeeded(
        &Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
            .args(["generate", "--winmd"])
            .arg(&winmd)
            .args([
                "--namespace",
                "Contoso.Packaging",
                "--lang",
                "py",
                "--output",
            ])
            .arg(&project)
            .output()
            .unwrap(),
    );

    // 1. Python _dynwinrt_build._normalize_version matches PEP 440 / prepare_python_release.py
    //    and fails closed on unsupported hyphenated strings; canonical Requires-Dist specs
    //    parse cleanly with packaging.requirements.Requirement.
    let specs_json = serde_json::to_string(&[
        dynwinrt_codegen::codegen::package::python_runtime_dependency_spec("0.1.0"),
        dynwinrt_codegen::codegen::package::python_runtime_dependency_spec("0.1.0-alpha.1"),
        dynwinrt_codegen::codegen::package::python_runtime_dependency_spec("0.1.0-dev.1"),
        dynwinrt_codegen::codegen::package::python_runtime_dependency_spec("0.1.0+build-1"),
        dynwinrt_codegen::codegen::package::python_runtime_dependency_spec("1.4.2+local.1"),
    ])
    .unwrap();
    let ver_probe = r#"
import json, sys
try:
    from packaging.requirements import Requirement
except ModuleNotFoundError:
    from pip._vendor.packaging.requirements import Requirement
sys.path.insert(0, sys.argv[1])
import _dynwinrt_build as backend

cases = [
    ("0.1.0", "0.1.0"),
    ("0.1.0-alpha.1", "0.1.0a1"),
    ("0.1.0-beta.2", "0.1.0b2"),
    ("0.1.0-rc.2", "0.1.0rc2"),
    ("0.1.0-pre.3", "0.1.0rc3"),
    ("0.1.0-preview.24", "0.1.0rc24"),
    ("0.1.0-dev.1", "0.1.0.dev1"),
    ("0.1.0-post.5", "0.1.0.post5"),
    ("0.1.0-1", "0.1.0.post1"),
    ("0.1.0a1", "0.1.0a1"),
    ("0.1.0+build-1", "0.1.0+build.1"),
]
for raw, expected in cases:
    assert backend._normalize_version(raw) == expected, (raw, backend._normalize_version(raw), expected)

for bad in ("0.1.0-foo.1", "0.1.0-snapshot", "0.1.0-rc.1-extra", "not-a-version", ""):
    try:
        backend._normalize_version(bad)
    except ValueError:
        pass
    else:
        raise AssertionError(f"expected ValueError for {bad!r}")

for spec in json.loads(sys.argv[2]):
    req = Requirement(spec)
    assert req.name == "dynwinrt", spec
    assert "+" not in spec, spec
print("py-pep440-ok")
"#;
    let ver_out = Command::new(&python)
        .args(["-I", "-c", ver_probe])
        .arg(&project)
        .arg(&specs_json)
        .output()
        .unwrap();
    succeeded(&ver_out);
    assert!(String::from_utf8_lossy(&ver_out.stdout).contains("py-pep440-ok"));

    // 2. Symlink / junction inside src/<import_name>/ is rejected by BOTH:
    //    (a) _dynwinrt_build.py (build_wheel & build_sdist)
    //    (b) CLI --emit-wheel running inside OutputTransaction (via retained_links check).
    let outside = fixture.0.join("outside_secret");
    fs::create_dir_all(&outside).unwrap();
    let outside_file = outside.join("secret.py");
    fs::write(&outside_file, "SECRET = 1\n").unwrap();

    let file_link = project
        .join("src")
        .join("hardened_pkg")
        .join("linked_secret.py");
    let has_file_symlink = std::os::windows::fs::symlink_file(&outside_file, &file_link).is_ok();
    let dir_link = project.join("src").join("hardened_pkg").join("linked_dir");
    if !has_file_symlink {
        let status = Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&dir_link)
            .arg(&outside)
            .output()
            .unwrap();
        assert!(
            status.status.success(),
            "mklink /J failed: {}",
            String::from_utf8_lossy(&status.stderr)
        );
    }

    let backend_link_probe = r#"
import os, pathlib, sys
project = pathlib.Path(sys.argv[1])
out_dir = pathlib.Path(sys.argv[2])
out_dir.mkdir(parents=True, exist_ok=True)
os.chdir(project)
sys.path.insert(0, str(project))
import _dynwinrt_build as backend
for fn in (backend.build_wheel, backend.build_sdist):
    try:
        fn(str(out_dir))
    except ValueError as exc:
        assert "Refusing to package linked" in str(exc), (fn.__name__, exc)
    else:
        raise AssertionError(f"expected ValueError from {fn.__name__}")
print("backend-link-rejected")
"#;
    let link_check = Command::new(&python)
        .args(["-I", "-c", backend_link_probe])
        .arg(&project)
        .arg(fixture.0.join("link_out"))
        .output()
        .unwrap();
    succeeded(&link_check);
    assert!(String::from_utf8_lossy(&link_check.stdout).contains("backend-link-rejected"));

    // Transactional CLI --emit-wheel must ALSO refuse the link inside src/hardened_pkg/.
    let tx_err = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--namespace",
            "Contoso.Packaging",
            "--lang",
            "py",
            "--emit-wheel",
            "--output",
        ])
        .arg(&project)
        .output()
        .unwrap();
    assert!(
        !tx_err.status.success(),
        "transactional --emit-wheel must fail closed on linked entry inside src/<pkg>"
    );
    let tx_stderr = String::from_utf8_lossy(&tx_err.stderr);
    assert!(
        tx_stderr.contains("Refusing to emit wheel with linked entry"),
        "{tx_stderr}"
    );
    assert!(!project.join("dist").exists());

    if has_file_symlink {
        fs::remove_file(&file_link).unwrap();
    } else {
        fs::remove_dir(&dir_link).unwrap();
    }

    // 3. Emptied src/<import_name> (missing __init__.py) and completely missing
    //    src/<import_name> both cause _dynwinrt_build.py build_wheel/build_sdist/
    //    build_editable to fail closed rather than emitting a .dist-info-only wheel.
    let missing_probe = r#"
import os, pathlib, sys
project = pathlib.Path(sys.argv[1])
out_dir = pathlib.Path(sys.argv[2])
out_dir.mkdir(parents=True, exist_ok=True)
os.chdir(project)
sys.path.insert(0, str(project))
import _dynwinrt_build as backend
for fn in (backend.build_wheel, backend.build_sdist, backend.build_editable):
    try:
        fn(str(out_dir))
    except FileNotFoundError:
        pass
    else:
        raise AssertionError(f"expected FileNotFoundError from {fn.__name__}")
assert list(out_dir.iterdir()) == []
print("missing-src-failed-closed")
"#;

    // 3a. Emptied package directory (exists, but __init__.py removed).
    fs::remove_dir_all(project.join("src/hardened_pkg")).unwrap();
    fs::create_dir_all(project.join("src/hardened_pkg")).unwrap();
    let empty_check = Command::new(&python)
        .args(["-I", "-c", missing_probe])
        .arg(&project)
        .arg(fixture.0.join("empty_out"))
        .output()
        .unwrap();
    succeeded(&empty_check);
    assert!(String::from_utf8_lossy(&empty_check.stdout).contains("missing-src-failed-closed"));

    // 3b. Completely missing package directory.
    fs::remove_dir_all(project.join("src/hardened_pkg")).unwrap();
    let missing_check = Command::new(&python)
        .args(["-I", "-c", missing_probe])
        .arg(&project)
        .arg(fixture.0.join("missing_out"))
        .output()
        .unwrap();
    succeeded(&missing_check);
    assert!(String::from_utf8_lossy(&missing_check.stdout).contains("missing-src-failed-closed"));
}

#[test]
fn class_stubs_explicitly_reexport_shared_interfaces_and_iids_for_strict_checkers() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        return;
    };
    let fixture = Fixture::new("flat-reexport");
    let project = fixture.0.join("reexport_pkg");
    succeeded(
        &Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
            .args(["generate", "--winmd"])
            .arg(&winmd)
            .args([
                "--class-name",
                "Windows.Foundation.Uri,Windows.Storage.StorageFolder,Windows.Data.Xml.Dom.XmlDocument",
                "--lang",
                "py",
                "--output",
            ])
            .arg(&project)
            .output()
            .unwrap(),
    );

    let consumer_src = "from dynwinrt import WinGUID\n\
         from reexport_pkg.windows.data.xml.dom import XmlDocument\n\
         from reexport_pkg.windows.foundation.uri import (\n\
             IID_IStringable,\n\
             IStringable,\n\
             IID_IUriRuntimeClassWithAbsoluteCanonicalUri,\n\
             IUriRuntimeClassWithAbsoluteCanonicalUri,\n\
             Uri,\n\
         )\n\
         from reexport_pkg.windows.storage.storage_folder import (\n\
             IID_IStorageItem,\n\
             IStorageItem,\n\
             StorageFolder,\n\
         )\n\
         \n\
         _g1: WinGUID = IID_IStringable\n\
         _g2: WinGUID = IID_IUriRuntimeClassWithAbsoluteCanonicalUri\n\
         _g3: WinGUID = IID_IStorageItem\n\
         def check(u: Uri, s: IStringable, c: IUriRuntimeClassWithAbsoluteCanonicalUri, f: StorageFolder, item: IStorageItem) -> tuple[str, str, str]:\n\
         \x20   return (s.to_string(), c.display_iri, item.name)\n\
         def node(doc: XmlDocument) -> tuple[str, bool]:\n\
         \x20   return doc.node_name, doc.has_child_nodes()\n";
    let consumer = fixture.0.join("consumer.py");
    fs::write(&consumer, consumer_src).unwrap();
    let python = common::resolve_python();
    if common::resolve_mypy().is_some() {
        let output = Command::new(&python)
            .args([
                "-B",
                "-m",
                "mypy",
                "--strict",
                "--no-incremental",
                "--no-pretty",
                "--show-error-codes",
                "--cache-dir",
                ".mypy_cache",
                "consumer.py",
            ])
            .current_dir(&fixture.0)
            .env_remove("PYTHONPATH")
            .env(
                "MYPYPATH",
                common::python_fixture_mypy_path(&fixture.0, true),
            )
            .output()
            .unwrap();
        succeeded(&output);
    }
    if let Some(pyright) = common::resolve_pyright() {
        fs::write(
            fixture.0.join("pyright_consumer.py"),
            format!("# pyright: strict\n{consumer_src}"),
        )
        .unwrap();
        common::python_fixture_pyright_config(&fixture.0);
        let output = Command::new(pyright)
            .args(["--pythonpath"])
            .arg(&python)
            .arg("pyright_consumer.py")
            .current_dir(&fixture.0)
            .env_remove("PYTHONPATH")
            .output()
            .unwrap();
        succeeded(&output);
    }
}

#[test]
fn docstrings_cooperative_super_new_and_observable_tracking_work_at_runtime() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        return;
    };
    let python = common::resolve_python();
    let fixture = Fixture::new("ergonomics");
    let default_pkg = fixture.0.join("default_pkg");
    let no_pyi_pkg = fixture.0.join("no_pyi_pkg");

    // 1. Default (--lang py): handwritten docstrings preserved in .py.
    succeeded(
        &Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
            .args(["generate", "--winmd"])
            .arg(&winmd)
            .args([
                "--class-name",
                "Windows.Foundation.Uri,Windows.Storage.Streams.Buffer,Windows.Foundation.Collections.StringMap,Windows.Data.Xml.Dom.XmlDocument",
                "--lang",
                "py",
                "--output",
            ])
            .arg(&default_pkg)
            .output()
            .unwrap(),
    );

    // Regenerating a provider without its consumers must preserve their mixin.
    let dom = default_pkg.join("src/default_pkg/windows/data/xml/dom");
    let document = fs::read_to_string(dom.join("xml_document.py")).unwrap();
    assert!(!document.contains("def node_name("));
    assert!(document.contains("def create_element("));
    succeeded(
        &Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
            .args(["generate", "--winmd"])
            .arg(&winmd)
            .args([
                "--target",
                "Windows.Data.Xml.Dom:IXmlNodeSerializer",
                "--lang",
                "py",
                "--emit-wheel",
                "--output",
            ])
            .arg(&default_pkg)
            .output()
            .unwrap(),
    );
    assert_eq!(
        document,
        fs::read_to_string(dom.join("xml_document.py")).unwrap()
    );
    let node = fs::read_to_string(dom.join("i_xml_node.py")).unwrap();
    let (_, mixin) = node.split_once("class _dynwinrt_cast_mixin:").unwrap();
    assert!(mixin.contains(".get_string_on_iid(self._obj, IID_IXmlNode)"));
    assert!(mixin.contains("_dynwinrt_invoke_iid(self._obj, IID_IXmlNode,"));
    let serializer = fs::read_to_string(dom.join("i_xml_node_serializer.py")).unwrap();
    let (_, mixin) = serializer
        .split_once("class _dynwinrt_cast_mixin:")
        .unwrap();
    assert!(mixin.contains("def get_xml(self)"));
    for file in ["__init__.py", "i_xml_node.pyi", "xml_document.pyi"] {
        assert!(
            !fs::read_to_string(dom.join(file))
                .unwrap()
                .contains("_dynwinrt_cast_mixin")
        );
    }

    // 2. --no-pyi emits XML docstrings into .py (test with synthetic winmd + sibling .xml).
    let doc_winmd = fixture.0.join("DocTest.winmd");
    synthetic_winmd(&doc_winmd);
    fs::write(
        fixture.0.join("DocTest.xml"),
        "<?xml version=\"1.0\"?>\n\
         <doc><members>\n\
         <member name=\"T:Contoso.Packaging.Mode\"><summary>Packaging speed mode.</summary></member>\n\
         <member name=\"F:Contoso.Packaging.Mode.Fast\"><summary>Fast packaging mode.</summary></member>\n\
         </members></doc>\n",
    )
    .unwrap();
    let with_pyi_doc = fixture.0.join("doc_with_pyi");
    succeeded(
        &Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
            .args(["generate", "--winmd"])
            .arg(&doc_winmd)
            .args([
                "--namespace",
                "Contoso.Packaging",
                "--lang",
                "py",
                "--output",
            ])
            .arg(&with_pyi_doc)
            .output()
            .unwrap(),
    );
    let with_pyi_py =
        fs::read_to_string(with_pyi_doc.join("src/doc_with_pyi/contoso/packaging/mode.py"))
            .unwrap();
    let with_pyi_pyi =
        fs::read_to_string(with_pyi_doc.join("src/doc_with_pyi/contoso/packaging/mode.pyi"))
            .unwrap();
    assert!(
        !with_pyi_py.contains("Packaging speed mode."),
        "{with_pyi_py}"
    );
    assert!(
        with_pyi_pyi.contains("Packaging speed mode."),
        "{with_pyi_pyi}"
    );

    succeeded(
        &Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
            .args(["generate", "--winmd"])
            .arg(&doc_winmd)
            .args([
                "--namespace",
                "Contoso.Packaging",
                "--lang",
                "py",
                "--no-pyi",
                "--output",
            ])
            .arg(&no_pyi_pkg)
            .output()
            .unwrap(),
    );
    let no_pyi_py =
        fs::read_to_string(no_pyi_pkg.join("src/no_pyi_pkg/contoso/packaging/mode.py")).unwrap();
    assert!(no_pyi_py.contains("Packaging speed mode."), "{no_pyi_py}");
    assert!(no_pyi_py.contains("Fast packaging mode."), "{no_pyi_py}");

    // 3. Runtime checks: handwritten docstrings, cooperative super().__new__,
    //    and _observable_obj tracking + leak cleanup in _InterfaceBase._set_native.
    //    Inject an in-process stub dynwinrt runtime so the test runs self-contained
    //    in bare Python without a prebuilt dynwinrt wheel.
    let probe = r#"
import contextvars, inspect, sys, types

class _Fluent:
    def add_method(self, *args, **kwargs):
        return self
    def add_in(self, *args, **kwargs):
        return self
    def add_out(self, *args, **kwargs):
        return self
    def add_out_fill(self, *args, **kwargs):
        return self
    def iid(self):
        return "00000000-0000-0000-0000-000000000000"

class _TypeMeta(type):
    def __getattr__(cls, name):
        return lambda *args, **kwargs: _Fluent()

class _StubType(metaclass=_TypeMeta):
    pass

class _StubValue:
    pass

class _StubBufferBase:
    pass

stub_dynwinrt = types.ModuleType("dynwinrt")
enable_projection(stub_dynwinrt)
stub_dynwinrt._require_runtime_contract = lambda min_abi, max_abi, caps=(): None
stub_dynwinrt.WinGUID = types.SimpleNamespace(parse=lambda value: value)
stub_dynwinrt.DynWinRTType = _StubType
stub_dynwinrt.DynWinRTMethodSig = lambda *args, **kwargs: _Fluent()
stub_dynwinrt.DynWinRTValue = _StubValue
stub_dynwinrt.DynWinRTArray = type("DynWinRTArray", (), {})
stub_dynwinrt.DynWinRTStruct = type("DynWinRTStruct", (), {})
stub_dynwinrt.DynWinRtDelegate = type("DynWinRtDelegate", (), {})
stub_dynwinrt.DynWinRTOverrideInterface = type("DynWinRTOverrideInterface", (), {})
stub_dynwinrt.DynWinRTInterfacePlan = type("DynWinRTInterfacePlan", (), {})
stub_dynwinrt.DynWinRTImplementationMethod = type("DynWinRTImplementationMethod", (), {})
stub_dynwinrt.DynWinRTImplementation = type("DynWinRTImplementation", (), {})
stub_dynwinrt.DynWinRTImplementationDescriptor = type("DynWinRTImplementationDescriptor", (), {})
stub_dynwinrt.WinRTCoroutine = type("WinRTCoroutine", (), {"__class_getitem__": classmethod(lambda cls, item: cls)})
stub_dynwinrt.WinRTCoroutineWithProgress = type("WinRTCoroutineWithProgress", (), {"__class_getitem__": classmethod(lambda cls, item: cls)})

stub_native = types.ModuleType("dynwinrt.dynwinrt")
stub_native._DynWinRTBufferBase = _StubBufferBase
stub_native._DynWinRTAsync = type("_DynWinRTAsync", (), {})
stub_native._DynWinRTAsyncWithProgress = type("_DynWinRTAsyncWithProgress", (), {})
for _mixin in (
    "_WinRTMutableMappingMixin",
    "_WinRTMappingMixin",
    "_WinRTMutableSequenceMixin",
    "_WinRTSequenceMixin",
    "_WinRTIterableMixin",
    "_WinRTIteratorMixin",
):
    setattr(stub_native, _mixin, type(_mixin, (), {}))
stub_native._active_projected_lifetime_scope = contextvars.ContextVar("scope", default=None)
for _helper in (
    "_dynwinrt_array",
    "_dynwinrt_bind_overload",
    "_dynwinrt_datetime_to_ticks",
    "_dynwinrt_guid",
    "_dynwinrt_map",
    "_dynwinrt_map_view",
    "_dynwinrt_new_map",
    "_dynwinrt_new_vector",
    "_dynwinrt_ticks_to_datetime",
    "_dynwinrt_ticks_to_timedelta",
    "_dynwinrt_timedelta_to_ticks",
    "_dynwinrt_cache_projected",
    "_dynwinrt_projected_from_native",
    "_dynwinrt_track_projected",
    "_dynwinrt_uuid",
    "_dynwinrt_vector",
    "_dynwinrt_vector_view",
    "_dynwinrt_wrap_delegate_callback",
):
    setattr(stub_native, _helper, lambda *args, **kwargs: None)
stub_dynwinrt.dynwinrt = stub_native
sys.modules["dynwinrt"] = stub_dynwinrt
sys.modules["dynwinrt.dynwinrt"] = stub_native

sys.path.insert(0, sys.argv[1])
from default_pkg.windows.storage.streams import Buffer, IBuffer
from default_pkg.windows.foundation import Uri, IStringable
from default_pkg.windows.foundation.collections import IObservableMap_String_String
from default_pkg.windows.data.xml.dom import XmlDocument, XmlElement, IXmlNode
from default_pkg._runtime import _dynwinrt_install_interface_mixins
from dynwinrt import _projection_v1 as _runtime

assert XmlDocument.node_value is XmlElement.node_value
assert XmlDocument.node_value.fget and XmlDocument.node_value.fset
assert XmlDocument.node_name is not IXmlNode.node_name
assert XmlDocument.has_child_nodes is XmlElement.has_child_nodes
assert list(inspect.signature(XmlDocument.has_child_nodes).parameters) == ["self"]
assert "node_name" in dir(XmlDocument) and IXmlNode not in XmlDocument.__mro__
class CustomDocument(XmlDocument):
    node_name = "own"
    def inherited(self):
        return super().has_child_nodes
_dynwinrt_install_interface_mixins(CustomDocument, ("windows.data.xml.dom.i_xml_node", "node_name"))
assert CustomDocument.node_name == "own"
assert object.__new__(CustomDocument).inherited().__func__ is XmlDocument.has_child_nodes

# Handwritten docstrings preserved at runtime.
assert "bytes, bytearray, or memoryview" in (inspect.getdoc(Buffer.from_bytes) or "")
assert "new bytes object" in (inspect.getdoc(Buffer.to_bytes) or "")
assert "bytes, bytearray, or memoryview" in (inspect.getdoc(IBuffer.from_bytes) or "")
assert "new bytes object" in (inspect.getdoc(IBuffer.to_bytes) or "")
assert "lifetime scope" in (inspect.getdoc(IStringable.from_implementation) or "")

# Cooperative multiple inheritance via super().__new__(cls).
mixin_new_called = []
class MyMixin:
    def __new__(cls, *args, **kwargs):
        mixin_new_called.append(cls.__name__)
        return super().__new__(cls)

class MyUri(Uri, MyMixin):
    def __init__(self):
        pass

_u = MyUri()
assert mixin_new_called == ["MyUri"], mixin_new_called

class MyBuffer(Buffer, MyMixin):
    def __init__(self):
        pass

_b = MyBuffer()
assert mixin_new_called == ["MyUri", "MyBuffer"], mixin_new_called

class MyStringable(IStringable, MyMixin):
    def __init__(self):
        pass

_s = MyStringable()
assert mixin_new_called == ["MyUri", "MyBuffer", "MyStringable"], mixin_new_called

# Observable interface _set_native tracks _observable_obj BEFORE tracking/caching
# and releases _observable_obj if companion _set_native fails.
class FakeNative:
    def __init__(self, fail_second=False):
        self.casts = 0
        self.fail_second = fail_second
        self.released = False
        self.children = []
    def cast(self, iid):
        self.casts += 1
        if self.fail_second and self.casts == 2:
            raise RuntimeError("companion cast failed")
        child = FakeNative()
        self.children.append(child)
        return child
    def release(self):
        self.released = True

seen_track_attrs = []
seen_cache_attrs = []
orig_track = _runtime._dynwinrt_track_projected
orig_cache = _runtime._dynwinrt_cache_projected
try:
    def spy_track(obj, name=None):
        seen_track_attrs.append((hasattr(obj, "_obj"), hasattr(obj, "_observable_obj")))
        return obj
    def spy_cache(obj):
        seen_cache_attrs.append((hasattr(obj, "_obj"), hasattr(obj, "_observable_obj")))
    _runtime._dynwinrt_track_projected = spy_track
    _runtime._dynwinrt_cache_projected = spy_cache

    ok_native = FakeNative()
    inst = object.__new__(IObservableMap_String_String)
    inst._set_native(ok_native)
    assert seen_track_attrs == [(True, True)], seen_track_attrs
    assert seen_cache_attrs == [(True, True)], seen_cache_attrs
    assert inst._observable_obj is ok_native.children[0]
    assert inst._obj is ok_native.children[1]
    assert not ok_native.children[0].released

    # Failure during companion cast must release _observable_obj (no leak).
    bad_native = FakeNative(fail_second=True)
    bad_inst = object.__new__(IObservableMap_String_String)
    try:
        bad_inst._set_native(bad_native)
    except RuntimeError as exc:
        assert "companion cast failed" in str(exc)
    else:
        raise AssertionError("expected RuntimeError")
    assert len(bad_native.children) == 1
    assert bad_native.children[0].released, "_observable_obj leaked on companion cast failure"

    # Failure inside _dynwinrt_track_projected must release BOTH _obj and _observable_obj.
    def fail_track(obj, name=None):
        raise RuntimeError("track failed")
    _runtime._dynwinrt_track_projected = fail_track
    track_native = FakeNative()
    track_inst = object.__new__(IObservableMap_String_String)
    try:
        track_inst._set_native(track_native)
    except RuntimeError as exc:
        assert "track failed" in str(exc)
    else:
        raise AssertionError("expected RuntimeError")
    assert track_native.children[0].released, "_observable_obj leaked on track failure"
    assert track_native.children[1].released, "_obj leaked on track failure"
finally:
    _runtime._dynwinrt_track_projected = orig_track
    _runtime._dynwinrt_cache_projected = orig_cache

print("ergonomics-and-observable-ok")
"#;
    let check = Command::new(&python)
        .args(["-I", "-c", &common::with_projection_stub(probe)])
        .arg(default_pkg.join("src"))
        .output()
        .unwrap();
    succeeded(&check);
    assert!(
        String::from_utf8_lossy(&check.stdout).contains("ergonomics-and-observable-ok"),
        "{}",
        String::from_utf8_lossy(&check.stdout)
    );
}
