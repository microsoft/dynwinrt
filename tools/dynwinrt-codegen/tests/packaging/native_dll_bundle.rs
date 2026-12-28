// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};
use windows_metadata::{
    FieldAttributes, MethodAttributes, MethodCallAttributes, MethodImplAttributes,
    PInvokeAttributes, Signature, Type, TypeAttributes, Value, writer,
};

use crate::common;

static NEXT: AtomicU64 = AtomicU64::new(0);
const MANIFEST: &str = ".dynwinrt-native-dlls.json";
const BOOTSTRAP_DLL: &str = "Microsoft.WindowsAppRuntime.Bootstrap.dll";

struct Fixture {
    root: PathBuf,
    metadata: PathBuf,
    output: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "dnd{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        let metadata = root.join("ComponentTest.winmd");
        let mut file = writer::File::new("ComponentTest");
        let base = file.TypeRef("System", "Enum");
        file.TypeDef(
            "Contoso.ComponentTest",
            "Options",
            writer::TypeDefOrRef::TypeRef(base),
            TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
        );
        file.Field(
            "value__",
            &Type::I32,
            FieldAttributes::Public | FieldAttributes::SpecialName | FieldAttributes::RTSpecialName,
        );
        let member = file.Field(
            "One",
            &Type::named("Contoso.ComponentTest", "Options"),
            FieldAttributes::Public
                | FieldAttributes::Static
                | FieldAttributes::Literal
                | FieldAttributes::HasDefault,
        );
        file.Constant(writer::HasConstant::Field(member), &Value::I32(1));
        let object = file.TypeRef("System", "Object");
        file.TypeDef(
            "Contoso.ComponentTest",
            "Widget",
            writer::TypeDefOrRef::TypeRef(object),
            TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
        );
        fs::write(&metadata, file.into_stream()).unwrap();

        for (arch, machine) in [("x64", 0x8664), ("arm64", 0xaa64)] {
            let dir = root.join("dlls").join(arch);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("Contoso.ComponentTest.dll"), pe(machine, false)).unwrap();
            fs::write(dir.join("Contoso.Helper.dll"), pe_with_byte(machine, 0x42)).unwrap();
        }
        for (arch, machine) in [("x64", 0x8664), ("arm64", 0xaa64)] {
            let dir = root.join("bootstrap").join(arch);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(BOOTSTRAP_DLL), pe(machine, true)).unwrap();
        }

        let output = root.join("contoso_bindings");
        Self {
            root,
            metadata,
            output,
        }
    }

    fn command(&self, lang: &str) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"));
        command
            .args(["generate", "--winmd"])
            .arg(&self.metadata)
            .args([
                "--namespace",
                "Contoso.ComponentTest",
                "--lang",
                lang,
                "--output",
            ])
            .arg(&self.output)
            .env_remove("DYNWINRT_CODEGEN_TEST_FAIL_OUTPUT_COMMIT");
        command
    }

    fn dll(&self, arch: &str, name: &str) -> PathBuf {
        self.root.join("dlls").join(arch).join(name)
    }

    fn bootstrap_dll(&self, arch: &str) -> PathBuf {
        self.root.join("bootstrap").join(arch).join(BOOTSTRAP_DLL)
    }

    fn package(&self) -> PathBuf {
        common::python_fixture_package(&self.output)
    }

    fn refused_unchanged(&self, command: &mut Command, message: &str) -> String {
        let before = files(&self.output);
        let output = command.output().unwrap();
        assert!(!output.status.success(), "unexpected success");
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(stderr.contains(message), "{stderr}");
        assert_eq!(files(&self.output), before);
        stderr
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn succeeded(output: Output) {
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn files(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn visit(root: &Path, current: &Path, result: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(current).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(root, &path, result);
            } else {
                result.insert(
                    path.strip_prefix(root).unwrap().into(),
                    fs::read(path).unwrap(),
                );
            }
        }
    }
    let mut result = BTreeMap::new();
    if root.is_dir() {
        visit(root, root, &mut result);
    }
    result
}

fn pe(machine: u16, export_bootstrap: bool) -> Vec<u8> {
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
    let pe32 = machine == 0x014c;
    let optional_size = if pe32 { 0xe0 } else { 0xf0 };
    u16_at(&mut bytes, 0x94, optional_size);
    u16_at(&mut bytes, 0x96, 0x2022);
    let optional = 0x98;
    u16_at(&mut bytes, optional, if pe32 { 0x10b } else { 0x20b });
    u32_at(&mut bytes, optional + 16, 0x1100);
    u32_at(&mut bytes, optional + 20, 0x1000);
    u32_at(&mut bytes, optional + 32, 0x1000);
    u32_at(&mut bytes, optional + 36, 0x200);
    u32_at(&mut bytes, optional + 56, 0x2000);
    u32_at(&mut bytes, optional + 60, 0x200);
    u16_at(&mut bytes, optional + 68, 3);
    let directories = optional + if pe32 { 96 } else { 112 };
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
    let export: &[u8] = if export_bootstrap {
        b"MddBootstrapInitialize2\0"
    } else {
        b"DllGetActivationFactory\0"
    };
    bytes[0x280..0x280 + export.len()].copy_from_slice(export);
    bytes[0x300] = 0xc3;
    bytes
}

fn pe_with_byte(machine: u16, marker: u8) -> Vec<u8> {
    let mut bytes = pe(machine, false);
    bytes[0x500] = marker;
    bytes
}

#[test]
fn native_dll_bundle_packages_dlls_hashes_autoregistration_and_pyinstaller_hooks() {
    let fixture = Fixture::new();
    let mut command = fixture.command("py");
    command
        .arg("--native-dll-path")
        .arg(fixture.root.join("dlls"));
    succeeded(command.output().unwrap());

    let pkg = fixture.package();
    assert!(fixture.output.join(MANIFEST).is_file());
    assert!(pkg.join("_native_dlls.json").is_file());
    assert!(pkg.join("_native_dlls.py").is_file());
    assert!(pkg.join("_native_dlls.pyi").is_file());
    assert!(pkg.join("_pyinstaller/__init__.py").is_file());
    assert!(pkg.join("_pyinstaller/hook-contoso_bindings.py").is_file());

    let config: serde_json::Value =
        serde_json::from_slice(&fs::read(pkg.join("_native_dlls.json")).unwrap()).unwrap();
    assert_eq!(config["schema_version"], 1);
    for arch in ["x64", "arm64"] {
        for name in ["Contoso.ComponentTest.dll", "Contoso.Helper.dll"] {
            let expected = fs::read(fixture.dll(arch, name)).unwrap();
            let bundled = fs::read(pkg.join("_native/components").join(arch).join(name)).unwrap();
            assert_eq!(bundled, expected);
            let digest = format!("{:x}", Sha256::digest(&expected));
            assert_eq!(config["dlls"][arch][name], digest);
        }
    }

    let root_init = fs::read_to_string(pkg.join("__init__.py")).unwrap();
    let contract_pos = root_init
        .find("_check_runtime_contract()")
        .expect("root __init__.py must call _check_runtime_contract()");
    let native_pos = root_init
        .find("_import_module(\"._native_dlls\", __name__).register_native_dlls()")
        .expect("root __init__.py must auto-register native DLLs");
    assert!(
        contract_pos < native_pos,
        "runtime ABI contract check must run before native DLL registration:\n{root_init}"
    );
    assert!(!root_init.contains("\"_register_native_dlls"));

    let pyproject = fs::read_to_string(fixture.output.join("pyproject.toml")).unwrap();
    assert!(pyproject.contains("requires = []"), "{pyproject}");
    assert!(
        pyproject.contains("build-backend = \"_dynwinrt_build\""),
        "{pyproject}"
    );
    assert!(
        pyproject.contains("requires-python = \">=3.11,<3.16\""),
        "{pyproject}"
    );
    assert!(
        pyproject.contains("[project.entry-points.pyinstaller40]"),
        "{pyproject}"
    );
    assert!(
        pyproject.contains("hook-dirs = \"contoso_bindings._pyinstaller:get_hook_dirs\""),
        "{pyproject}"
    );
    assert!(
        pyproject.contains("platform-tags = [\"win_amd64\", \"win_arm64\"]"),
        "{pyproject}"
    );
    assert!(fixture.output.join("_dynwinrt_build.py").is_file());
    assert!(!fixture.output.join("src/_dynwinrt_build/wheel.py").exists());
    assert!(!fixture.output.join("MANIFEST.in").exists());

    let registrar_pyi = fs::read_to_string(pkg.join("_native_dlls.pyi")).unwrap();
    assert!(registrar_pyi.contains("def register_native_dlls() -> Path: ..."));
    let registrar_py = fs::read_to_string(pkg.join("_native_dlls.py")).unwrap();
    assert!(registrar_py.contains("def register_native_dlls() -> Path:"));
    assert!(registrar_py.contains("_registered_dir: Path | None = None"));

    // Incremental pass without --native-dll-path preserves bundle byte-for-byte.
    let before = files(&fixture.output);
    succeeded(
        fixture
            .command("py")
            .args(["--class-name", "Widget"])
            .output()
            .unwrap(),
    );
    assert_eq!(files(&fixture.output), before);

    // Offline wheel build via zero-dep _dynwinrt_build.py preserves platform tags, DLLs, and PyInstaller hooks.
    let python = common::resolve_python();
    let wheel_dir = fixture.root.join("built_wheels");
    fs::create_dir_all(&wheel_dir).unwrap();
    succeeded(
        Command::new(&python)
            .args([
                "-m",
                "pip",
                "wheel",
                "--no-deps",
                "--no-index",
                "--wheel-dir",
            ])
            .arg(&wheel_dir)
            .arg(&fixture.output)
            .output()
            .unwrap(),
    );
    let wheel = fs::read_dir(&wheel_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "whl"))
        .expect("built wheel");
    assert!(
        wheel
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with("-py3-none-win_amd64.win_arm64.whl"),
        "{}",
        wheel.display()
    );
    let probe = r#"
import pathlib, sys, zipfile
with zipfile.ZipFile(pathlib.Path(sys.argv[1])) as zf:
    assert zf.testzip() is None
    names = set(zf.namelist())
    assert "contoso_bindings/_native_dlls.json" in names
    assert "contoso_bindings/_native/components/x64/Contoso.ComponentTest.dll" in names
    assert "contoso_bindings/_native/components/arm64/Contoso.ComponentTest.dll" in names
    assert "contoso_bindings/_pyinstaller/__init__.py" in names
    assert "contoso_bindings/_pyinstaller/hook-contoso_bindings.py" in names
    ep = zf.read(next(n for n in names if n.endswith(".dist-info/entry_points.txt"))).decode("utf-8")
    assert "[pyinstaller40]" in ep and "hook-dirs = contoso_bindings._pyinstaller:get_hook_dirs" in ep, ep
"#;
    succeeded(
        Command::new(&python)
            .args(["-I", "-c", probe])
            .arg(&wheel)
            .output()
            .unwrap(),
    );
}

#[test]
fn native_dll_path_validates_inputs_and_rejects_conflicts() {
    let fixture = Fixture::new();

    // Explicit x86 DLL fails.
    let x86 = fixture.root.join("x86_explicit.dll");
    fs::write(&x86, pe(0x014c, false)).unwrap();
    fixture.refused_unchanged(
        fixture.command("py").arg("--native-dll-path").arg(&x86),
        "Unsupported native DLL PE machine",
    );

    // Conflicting bytes for the same arch + filename fail.
    let conflict_dir = fixture.root.join("conflict");
    fs::create_dir_all(&conflict_dir).unwrap();
    fs::write(
        conflict_dir.join("Contoso.ComponentTest.dll"),
        pe_with_byte(0x8664, 0x99),
    )
    .unwrap();
    fixture.refused_unchanged(
        fixture
            .command("py")
            .arg("--native-dll-path")
            .arg(fixture.dll("x64", "Contoso.ComponentTest.dll"))
            .arg("--native-dll-path")
            .arg(conflict_dir.join("Contoso.ComponentTest.dll")),
        "Conflicting native DLL inputs",
    );

    // Directory containing x86 + x64 ignores x86 with a warning and bundles x64.
    let mixed = fixture.root.join("mixed");
    fs::create_dir_all(&mixed).unwrap();
    fs::write(mixed.join("Legacy.dll"), pe(0x014c, false)).unwrap();
    fs::copy(
        fixture.dll("x64", "Contoso.ComponentTest.dll"),
        mixed.join("Contoso.ComponentTest.dll"),
    )
    .unwrap();
    succeeded(
        fixture
            .command("py")
            .arg("--native-dll-path")
            .arg(&mixed)
            .output()
            .unwrap(),
    );
    let pyproject = fs::read_to_string(fixture.output.join("pyproject.toml")).unwrap();
    assert!(
        pyproject.contains("platform-tags = [\"win_amd64\"]"),
        "{pyproject}"
    );
    assert!(!pyproject.contains("win_arm64"), "{pyproject}");
}

#[test]
fn spec_packaging_resolves_relative_paths_and_allows_individual_cli_overrides() {
    let fixture = Fixture::new();
    let spec = fixture.root.join("targets.json");
    let mut defaults = serde_json::json!({
        "version": 1, "lang": "py", "namespaces": ["Contoso.ComponentTest"],
        "winmds": ["ComponentTest.winmd"], "no_pyi": true, "emit_wheel": true,
        "winappsdk_version": "2.5", "winappsdk_bootstrap_paths": ["bootstrap/x64"],
        "native_dll_paths": ["dlls/x64"]
    });
    let generate = |defaults: &serde_json::Value, name: &str, args: &[&str]| {
        fs::write(&spec, defaults.to_string()).unwrap();
        let output = fixture.root.join(name);
        succeeded(
            Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
                .args(["generate", "--spec"])
                .arg(&spec)
                .arg("--output")
                .arg(&output)
                .args(args)
                .output()
                .unwrap(),
        );
        assert!(fs::read_dir(output.join("dist")).unwrap().any(|entry| {
            entry
                .unwrap()
                .path()
                .extension()
                .is_some_and(|ext| ext == "whl")
        }));
        common::python_fixture_package(&output)
    };
    let pkg = generate(&defaults, "from_spec", &[]);
    assert!(!pkg.join("py.typed").exists());
    assert!(
        !files(&pkg)
            .keys()
            .any(|p| p.extension().is_some_and(|ext| ext == "pyi"))
    );
    assert!(
        pkg.join("_native/winappsdk/x64")
            .join(BOOTSTRAP_DLL)
            .is_file()
    );
    assert!(
        pkg.join("_native/components/x64/Contoso.ComponentTest.dll")
            .is_file()
    );

    defaults["emit_wheel"] = false.into();
    let pkg = generate(
        &defaults,
        "version_override",
        &["--pyi", "--emit-wheel", "--winappsdk-version", "2.6"],
    );
    assert!(pkg.join("py.typed").is_file() && pkg.join("__init__.pyi").is_file());
    let config: serde_json::Value =
        serde_json::from_slice(&fs::read(pkg.join("_winappsdk.json")).unwrap()).unwrap();
    assert_eq!(config["minor"], 6);

    defaults["no_pyi"] = false.into();
    defaults["winappsdk_bootstrap_paths"] = serde_json::json!(["missing-bootstrap"]);
    defaults["native_dll_paths"] = serde_json::json!(["missing-dll"]);
    let pkg = generate(
        &defaults,
        "path_overrides",
        &[
            "--no-pyi",
            "--emit-wheel",
            "--winappsdk-bootstrap-path",
            fixture.bootstrap_dll("arm64").to_str().unwrap(),
            "--native-dll-path",
            fixture
                .dll("arm64", "Contoso.ComponentTest.dll")
                .to_str()
                .unwrap(),
        ],
    );
    assert!(!pkg.join("py.typed").exists());
    assert!(
        pkg.join("_native/winappsdk/arm64")
            .join(BOOTSTRAP_DLL)
            .is_file()
    );
    assert!(
        pkg.join("_native/components/arm64/Contoso.ComponentTest.dll")
            .is_file()
    );
}

#[test]
fn native_dll_bundle_combines_with_winappsdk_and_intersects_architectures() {
    let fixture = Fixture::new();

    // Disjoint architectures (WinAppSDK x64 vs component arm64) must fail closed.
    fixture.refused_unchanged(
        fixture
            .command("py")
            .args(["--winappsdk-version", "2.5", "--winappsdk-bootstrap-path"])
            .arg(fixture.bootstrap_dll("x64"))
            .arg("--native-dll-path")
            .arg(fixture.dll("arm64", "Contoso.ComponentTest.dll")),
        "share no common target architecture",
    );

    // Overlapping architectures (WinAppSDK x64+arm64 + component x64) narrow wheel tag to x64.
    succeeded(
        fixture
            .command("py")
            .args([
                "--emit-wheel",
                "--winappsdk-version",
                "2.5",
                "--winappsdk-bootstrap-path",
            ])
            .arg(fixture.bootstrap_dll("x64"))
            .arg("--winappsdk-bootstrap-path")
            .arg(fixture.bootstrap_dll("arm64"))
            .arg("--native-dll-path")
            .arg(fixture.dll("x64", "Contoso.ComponentTest.dll"))
            .output()
            .unwrap(),
    );
    let pyproject = fs::read_to_string(fixture.output.join("pyproject.toml")).unwrap();
    assert!(
        pyproject.contains("platform-tags = [\"win_amd64\"]"),
        "{pyproject}"
    );
    assert!(!pyproject.contains("win_arm64"), "{pyproject}");
    assert!(pyproject.contains("[project.entry-points.\"dynwinrt.winappsdk\"]"));
    assert!(pyproject.contains("[project.entry-points.pyinstaller40]"));
    let pkg = fixture.package();
    assert!(pkg.join("_winappsdk.json").is_file());
    assert!(pkg.join("_native_dlls.json").is_file());

    let emitted = fs::read_dir(fixture.output.join("dist"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "whl"))
        .expect("emitted combined wheel");
    assert!(
        emitted
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with("-py3-none-win_amd64.whl"),
        "{}",
        emitted.display()
    );
    let python = common::resolve_python();
    let probe = r#"
import pathlib, sys, zipfile
with zipfile.ZipFile(pathlib.Path(sys.argv[1])) as zf:
    assert zf.testzip() is None
    names = set(zf.namelist())
    assert "contoso_bindings/_winappsdk.json" in names
    assert "contoso_bindings/_native_dlls.json" in names
    assert "contoso_bindings/_pyinstaller/hook-contoso_bindings.py" in names
    ep = zf.read(next(n for n in names if n.endswith(".dist-info/entry_points.txt"))).decode("utf-8")
    assert "[dynwinrt.winappsdk]" in ep, ep
    assert "[pyinstaller40]" in ep, ep
"#;
    succeeded(
        Command::new(&python)
            .args(["-I", "-c", probe])
            .arg(&emitted)
            .output()
            .unwrap(),
    );
}

#[test]
fn native_dll_bundle_and_pyinstaller_hook_survive_project_rename() {
    let mut fixture = Fixture::new();
    succeeded(
        fixture
            .command("py")
            .arg("--native-dll-path")
            .arg(fixture.dll("x64", "Contoso.ComponentTest.dll"))
            .output()
            .unwrap(),
    );

    let renamed = fixture.root.join("Renamed Package");
    fs::rename(&fixture.output, &renamed).unwrap();
    fixture.output = renamed;

    succeeded(
        fixture
            .command("py")
            .args(["--class-name", "Widget"])
            .output()
            .unwrap(),
    );
    let pkg = fixture.package();
    assert!(pkg.ends_with("src/renamed_package"));
    assert!(pkg.join("_pyinstaller/hook-renamed_package.py").is_file());
    assert!(!pkg.join("_pyinstaller/hook-contoso_bindings.py").exists());
    assert!(
        pkg.join("_native/components/x64/Contoso.ComponentTest.dll")
            .is_file()
    );
    let manifest = fs::read_to_string(fixture.output.join(MANIFEST)).unwrap();
    assert!(!manifest.contains("src/contoso_bindings/"));
    assert!(manifest.contains("src/renamed_package/"));
}

#[test]
fn incremental_handoff_between_native_dll_and_winappsdk_updates_platform_tags() {
    // (a) --native-dll-path (x64+arm64) -> incremental --winappsdk-* (x64) -> third incremental run.
    let fixture_a = Fixture::new();
    succeeded(
        fixture_a
            .command("py")
            .arg("--native-dll-path")
            .arg(fixture_a.root.join("dlls"))
            .output()
            .unwrap(),
    );
    let pyproject_a_initial = fs::read_to_string(fixture_a.output.join("pyproject.toml")).unwrap();
    assert!(pyproject_a_initial.contains("platform-tags = [\"win_amd64\", \"win_arm64\"]"));
    assert!(
        !fixture_a
            .output
            .join("src/_dynwinrt_build/wheel.py")
            .exists()
    );
    assert!(!fixture_a.output.join("MANIFEST.in").exists());

    succeeded(
        fixture_a
            .command("py")
            .args([
                "--class-name",
                "Widget",
                "--winappsdk-version",
                "2.5",
                "--winappsdk-bootstrap-path",
            ])
            .arg(fixture_a.bootstrap_dll("x64"))
            .output()
            .unwrap(),
    );
    let pyproject_a_after = fs::read_to_string(fixture_a.output.join("pyproject.toml")).unwrap();
    assert!(pyproject_a_after.contains("platform-tags = [\"win_amd64\"]"));
    assert!(!pyproject_a_after.contains("win_arm64"));
    assert!(pyproject_a_after.contains("[project.entry-points.\"dynwinrt.winappsdk\"]"));
    assert!(fixture_a.output.join(MANIFEST).is_file());
    assert!(fixture_a.output.join(".dynwinrt-winappsdk.json").is_file());

    let before_third_a = files(&fixture_a.output);
    succeeded(
        fixture_a
            .command("py")
            .args(["--class-name", "Widget"])
            .output()
            .unwrap(),
    );
    assert_eq!(files(&fixture_a.output), before_third_a);

    // (b) --winappsdk-* (x64+arm64) -> incremental --native-dll-path (arm64) -> third incremental run.
    let fixture_b = Fixture::new();
    succeeded(
        fixture_b
            .command("py")
            .args(["--winappsdk-version", "2.5", "--winappsdk-bootstrap-path"])
            .arg(fixture_b.bootstrap_dll("x64"))
            .arg("--winappsdk-bootstrap-path")
            .arg(fixture_b.bootstrap_dll("arm64"))
            .output()
            .unwrap(),
    );
    succeeded(
        fixture_b
            .command("py")
            .args(["--class-name", "Widget", "--native-dll-path"])
            .arg(fixture_b.dll("arm64", "Contoso.ComponentTest.dll"))
            .output()
            .unwrap(),
    );
    let pyproject_b = fs::read_to_string(fixture_b.output.join("pyproject.toml")).unwrap();
    assert!(pyproject_b.contains("platform-tags = [\"win_arm64\"]"));
    assert!(!pyproject_b.contains("win_amd64"));
    assert!(
        !fixture_b
            .output
            .join("src/_dynwinrt_build/wheel.py")
            .exists()
    );
    assert!(!fixture_b.output.join("MANIFEST.in").exists());

    let before_third_b = files(&fixture_b.output);
    succeeded(
        fixture_b
            .command("py")
            .args(["--class-name", "Widget"])
            .output()
            .unwrap(),
    );
    assert_eq!(files(&fixture_b.output), before_third_b);

    // (c) Incremental addition of a disjoint architecture fails closed without changing existing output.
    let fixture_c = Fixture::new();
    succeeded(
        fixture_c
            .command("py")
            .arg("--native-dll-path")
            .arg(fixture_c.dll("x64", "Contoso.ComponentTest.dll"))
            .output()
            .unwrap(),
    );
    fixture_c.refused_unchanged(
        fixture_c
            .command("py")
            .args(["--winappsdk-version", "2.5", "--winappsdk-bootstrap-path"])
            .arg(fixture_c.bootstrap_dll("arm64")),
        "share no common target architecture",
    );

    // (d) Tampering with a native-owned file before incremental winappsdk addition fails closed.
    fs::write(
        fixture_c.package().join("_native_dlls.py"),
        "# user modified\n",
    )
    .unwrap();
    fixture_c.refused_unchanged(
        fixture_c
            .command("py")
            .args(["--winappsdk-version", "2.5", "--winappsdk-bootstrap-path"])
            .arg(fixture_c.bootstrap_dll("x64")),
        "was modified",
    );
}

#[test]
fn native_dll_bundle_js_packages_dlls_verifies_hashes_and_handles_asar() {
    let fixture = Fixture::new();
    let mock_runtime = fixture.root.join("mock_runtime.cjs");
    fs::write(
        &mock_runtime,
        "const dirs = []; module.exports = { dirs, addComponentDllDirectory(d) { dirs.push(d); } };\n",
    )
    .unwrap();

    succeeded(
        fixture
            .command("js")
            .arg("--import-name")
            .arg(mock_runtime.to_string_lossy().as_ref())
            .arg("--native-dll-path")
            .arg(fixture.root.join("dlls"))
            .output()
            .unwrap(),
    );

    assert!(fixture.output.join(MANIFEST).is_file());
    assert!(fixture.output.join("_native_dlls.json").is_file());
    assert!(fixture.output.join("_native_dlls.cjs").is_file());
    let config: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture.output.join("_native_dlls.json")).unwrap())
            .unwrap();
    assert_eq!(config["schema_version"], 1);
    for arch in ["x64", "arm64"] {
        for name in ["Contoso.ComponentTest.dll", "Contoso.Helper.dll"] {
            let expected = fs::read(fixture.dll(arch, name)).unwrap();
            let bundled = fs::read(
                fixture
                    .output
                    .join("_native/components")
                    .join(arch)
                    .join(name),
            )
            .unwrap();
            assert_eq!(bundled, expected);
            let digest = format!("{:x}", Sha256::digest(&expected));
            assert_eq!(config["dlls"][arch][name], digest);
        }
    }

    let pkg: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture.output.join("package.json")).unwrap()).unwrap();
    assert_eq!(pkg["sideEffects"], true);
    assert_eq!(pkg["os"], serde_json::json!(["win32"]));
    assert_eq!(pkg["cpu"], serde_json::json!(["arm64", "x64"]));
    let pkg_files: Vec<&str> = pkg["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(pkg_files.contains(&"_native_dlls.json"));
    assert!(pkg_files.contains(&"_native/components"));

    let index_js = fs::read_to_string(fixture.output.join("index.js")).unwrap();
    let index_mjs = fs::read_to_string(fixture.output.join("index.mjs")).unwrap();
    assert!(
        index_js.contains(
            "require('./_native_dlls.cjs'); // dynwinrt: native component DLL registration"
        )
    );
    assert!(
        index_mjs.contains(
            "import './_native_dlls.cjs'; // dynwinrt: native component DLL registration"
        )
    );

    // Incremental pass without --native-dll-path preserves bundle byte-for-byte.
    let before = files(&fixture.output);
    succeeded(
        fixture
            .command("js")
            .arg("--import-name")
            .arg(mock_runtime.to_string_lossy().as_ref())
            .args(["--class-name", "Widget"])
            .output()
            .unwrap(),
    );
    assert_eq!(files(&fixture.output), before);

    // Execute generated _native_dlls.cjs in Node: happy path, idempotency, real ASAR file vs physical *.asar dir, bundler contract, tampered DLL.
    let node_test = r#"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const Module = require('node:module');
const path = require('node:path');
const outputDir = process.argv[1];
const mockRuntimePath = process.argv[2];
const mockRuntime = require(mockRuntimePath);
const reg = require(path.join(outputDir, '_native_dlls.cjs'));
const expectedDir = path.join(outputDir, '_native', 'components', process.arch);
assert.deepEqual(mockRuntime.dirs, [expectedDir]);
assert.equal(reg.registerNativeDlls(), expectedDir);
assert.deepEqual(mockRuntime.dirs, [expectedDir]);

const registrarSrc = fs.readFileSync(path.join(outputDir, '_native_dlls.cjs'), 'utf8');
const configJson = JSON.parse(fs.readFileSync(path.join(outputDir, '_native_dlls.json'), 'utf8'));
function runVirtualModule(filename, extraRequire) {
  const m = new Module(filename);
  m.filename = filename;
  m.paths = Module._nodeModulePaths(path.dirname(filename));
  const origRequire = m.require.bind(m);
  m.require = (id) => {
    if (extraRequire && id in extraRequire) return extraRequire[id];
    return origRequire(id);
  };
  m._compile(registrarSrc, filename);
  return m.exports;
}

// 1. Real `.asar` archive FILE on disk -> resolves `<archive>.asar.unpacked`.
const asarBase = path.join(path.dirname(outputDir), 'electron_test');
fs.mkdirSync(asarBase, { recursive: true });
fs.writeFileSync(path.join(asarBase, 'app.asar'), 'ASAR-ARCHIVE-FILE');
const unpackedDir = path.join(asarBase, 'app.asar.unpacked', 'pkg', '_native', 'components', process.arch);
fs.mkdirSync(unpackedDir, { recursive: true });
for (const entry of fs.readdirSync(expectedDir)) {
  fs.copyFileSync(path.join(expectedDir, entry), path.join(unpackedDir, entry));
}
const asarReg = runVirtualModule(path.join(asarBase, 'app.asar', 'pkg', '_native_dlls.cjs'), { './_native_dlls.json': configJson });
assert.equal(asarReg.registerNativeDlls(), unpackedDir);
assert.equal(mockRuntime.dirs[1], unpackedDir);

// 2. Real `.asar` archive FILE without `.asar.unpacked` fails closed with asarUnpack guidance.
fs.writeFileSync(path.join(asarBase, 'packed_only.asar'), 'ASAR-ARCHIVE-FILE');
assert.throws(
  () => runVirtualModule(path.join(asarBase, 'packed_only.asar', 'pkg', '_native_dlls.cjs'), { './_native_dlls.json': configJson }),
  /asarUnpack/,
);

// 3. Ordinary physical directory named `staging.asar` on disk loads directly WITHOUT asarUnpack failure.
const stagingPkg = path.join(asarBase, 'staging.asar', 'pkg');
fs.cpSync(outputDir, stagingPkg, { recursive: true });
const stagingReg = require(path.join(stagingPkg, '_native_dlls.cjs'));
const expectedStagingDir = path.join(stagingPkg, '_native', 'components', process.arch);
assert.equal(stagingReg.registerNativeDlls(), expectedStagingDir);
assert.equal(mockRuntime.dirs[2], expectedStagingDir);

// 4. Bundled output relocated without `_native/` gives explicit CJS/ESM bundler guidance; copying `_native/` succeeds.
const bundledOut = path.join(asarBase, 'bundled_out');
fs.mkdirSync(bundledOut, { recursive: true });
assert.throws(
  () => runVirtualModule(path.join(bundledOut, 'main.cjs'), { './_native_dlls.json': configJson }),
  /externalize the generated package \(required for Node ESM bundles\), or for Node CJS bundles copy its _native\//,
);
fs.cpSync(path.join(outputDir, '_native'), path.join(bundledOut, '_native'), { recursive: true });
const bundledReg = runVirtualModule(path.join(bundledOut, 'main.cjs'), { './_native_dlls.json': configJson });
assert.equal(bundledReg.registerNativeDlls(), path.join(bundledOut, '_native', 'components', process.arch));

// 5. Tampered DLL fails closed with digest mismatch before registration.
const tamperedDir = path.join(asarBase, 'tampered');
fs.cpSync(outputDir, tamperedDir, { recursive: true });
fs.writeFileSync(path.join(tamperedDir, '_native', 'components', process.arch, 'Contoso.Helper.dll'), 'corrupted');
const countBefore = mockRuntime.dirs.length;
assert.throws(() => require(path.join(tamperedDir, '_native_dlls.cjs')), /digest mismatch/);
assert.equal(mockRuntime.dirs.length, countBefore);
console.log('js-native-dll-runtime-ok');
"#;
    let node_out = Command::new("node")
        .args(["-e", node_test])
        .arg(&fixture.output)
        .arg(&mock_runtime)
        .output()
        .expect("run node");
    assert!(
        node_out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&node_out.stdout),
        String::from_utf8_lossy(&node_out.stderr)
    );
    assert!(String::from_utf8_lossy(&node_out.stdout).contains("js-native-dll-runtime-ok"));
}

#[test]
fn native_dll_bundle_js_combines_with_winappsdk_and_exposes_capability() {
    let fixture = Fixture::new();

    // Disjoint architectures fail closed.
    fixture.refused_unchanged(
        fixture
            .command("js")
            .args(["--winappsdk-version", "2.5", "--winappsdk-bootstrap-path"])
            .arg(fixture.bootstrap_dll("x64"))
            .arg("--native-dll-path")
            .arg(fixture.dll("arm64", "Contoso.ComponentTest.dll")),
        "share no common target architecture",
    );

    // Overlapping architectures intersect cpu and merge files + both registration hooks.
    succeeded(
        fixture
            .command("js")
            .args(["--winappsdk-version", "2.5", "--winappsdk-bootstrap-path"])
            .arg(fixture.bootstrap_dll("x64"))
            .arg("--winappsdk-bootstrap-path")
            .arg(fixture.bootstrap_dll("arm64"))
            .arg("--native-dll-path")
            .arg(fixture.dll("x64", "Contoso.ComponentTest.dll"))
            .output()
            .unwrap(),
    );

    let pkg: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture.output.join("package.json")).unwrap()).unwrap();
    assert_eq!(pkg["cpu"], serde_json::json!(["x64"]));
    let pkg_files: Vec<&str> = pkg["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    for expected in [
        "_winappsdk.json",
        "_native/winappsdk",
        "_native_dlls.json",
        "_native/components",
    ] {
        assert!(
            pkg_files.contains(&expected),
            "missing {expected} in {pkg_files:?}"
        );
    }
    let index_js = fs::read_to_string(fixture.output.join("index.js")).unwrap();
    assert!(
        index_js
            .contains("require('./_winappsdk.cjs'); // dynwinrt: Windows App SDK configuration")
    );
    assert!(
        index_js.contains(
            "require('./_native_dlls.cjs'); // dynwinrt: native component DLL registration"
        )
    );

    let caps = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .arg("capabilities")
        .output()
        .unwrap();
    succeeded(caps.clone());
    assert!(String::from_utf8_lossy(&caps.stdout).contains("javascript.native-dll-bundle"));
}

#[test]
fn native_dll_bundle_js_wires_nested_com_and_win32_winrt_namespaces() {
    let fixture = Fixture::new();
    let nested_winmd = fixture.root.join("NestedComWin32.winmd");
    let mut file = writer::File::new("NestedComWin32");
    let object = file.TypeRef("System", "Object");
    file.TypeDef(
        "Contoso.Com",
        "Widget",
        writer::TypeDefOrRef::TypeRef(object),
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
    );
    file.TypeDef(
        "Contoso.Win32",
        "Helper",
        writer::TypeDefOrRef::TypeRef(object),
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
    );
    fs::write(&nested_winmd, file.into_stream()).unwrap();

    let mock_runtime = fixture.root.join("mock_runtime.cjs");
    fs::write(
        &mock_runtime,
        "const dirs = []; module.exports = { dirs, addComponentDllDirectory(d) { dirs.push(d); }, DynWinRtType: {}, DynWinRtMethodSig: class {}, DynWinRtValue: class {}, DynWinRtArray: class {}, DynWinRtDelegate: class {}, WinGuid: { parse: (s) => s } };\n",
    )
    .unwrap();

    succeeded(
        Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
            .args(["generate", "--winmd"])
            .arg(&nested_winmd)
            .args(["--lang", "js", "--import-name"])
            .arg(mock_runtime.to_string_lossy().as_ref())
            .arg("--native-dll-path")
            .arg(fixture.root.join("dlls"))
            .arg("--output")
            .arg(&fixture.output)
            .output()
            .unwrap(),
    );

    let com_widget = fs::read_to_string(fixture.output.join("contoso/com/Widget.js")).unwrap();
    let win32_helper = fs::read_to_string(fixture.output.join("contoso/win32/Helper.js")).unwrap();
    assert!(
        com_widget.contains(
            "require('../../_native_dlls.cjs'); // dynwinrt: native component DLL registration"
        ),
        "nested WinRT namespace Contoso.Com must receive _native_dlls.cjs hook:\n{com_widget}"
    );
    assert!(
        win32_helper.contains(
            "require('../../_native_dlls.cjs'); // dynwinrt: native component DLL registration"
        ),
        "nested WinRT namespace Contoso.Win32 must receive _native_dlls.cjs hook:\n{win32_helper}"
    );

    // Direct subpath import of `contoso/com/Widget.js` must auto-register the component DLL directory.
    let node_out = Command::new("node")
        .args([
            "-e",
            "const assert = require('node:assert/strict');\n\
             const path = require('node:path');\n\
             const runtime = require(process.argv[2]);\n\
             require(path.join(process.argv[1], 'contoso', 'com', 'Widget.js'));\n\
             assert.deepEqual(runtime.dirs, [path.join(process.argv[1], '_native', 'components', process.arch)]);\n\
             console.log('nested-com-registered');",
        ])
        .arg(&fixture.output)
        .arg(&mock_runtime)
        .output()
        .expect("run node");
    assert!(
        node_out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&node_out.stdout),
        String::from_utf8_lossy(&node_out.stderr)
    );
    assert!(String::from_utf8_lossy(&node_out.stdout).contains("nested-com-registered"));
}

#[test]
fn native_dll_path_fails_closed_on_pure_classic_com_and_flat_win32_generation() {
    let fixture = Fixture::new();
    let native_winmd = fixture.root.join("NativeOnly.winmd");
    let mut file = writer::File::new("NativeOnly");
    let object = file.TypeRef("System", "Object");

    // 1. Minimal Classic COM interface inheriting IUnknown.
    let _iunknown = file.TypeDef(
        "Windows.Win32.System.Com",
        "IUnknown",
        writer::TypeDefOrRef::default(),
        TypeAttributes::Public | TypeAttributes::Abstract | TypeAttributes::Interface,
    );
    let com_iface = file.TypeDef(
        "Windows.Win32.System.TestCom",
        "ITestCom",
        writer::TypeDefOrRef::default(),
        TypeAttributes::Public | TypeAttributes::Abstract | TypeAttributes::Interface,
    );
    file.InterfaceImpl(
        com_iface,
        &Type::named("Windows.Win32.System.Com", "IUnknown"),
    );
    let guid_attr = file.TypeRef("Windows.Win32.Foundation.Metadata", "GuidAttribute");
    let guid_ctor = file.MemberRef(
        ".ctor",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::Void,
            types: vec![
                Type::U32,
                Type::U16,
                Type::U16,
                Type::U8,
                Type::U8,
                Type::U8,
                Type::U8,
                Type::U8,
                Type::U8,
                Type::U8,
                Type::U8,
            ],
        },
        writer::MemberRefParent::TypeRef(guid_attr),
    );
    file.Attribute(
        writer::HasAttribute::TypeDef(com_iface),
        writer::AttributeType::MemberRef(guid_ctor),
        &[
            Value::U32(0x12345678),
            Value::U16(0x1234),
            Value::U16(0x5678),
            Value::U8(1),
            Value::U8(2),
            Value::U8(3),
            Value::U8(4),
            Value::U8(5),
            Value::U8(6),
            Value::U8(7),
            Value::U8(8),
        ]
        .into_iter()
        .map(|v| (String::new(), v))
        .collect::<Vec<_>>(),
    );

    // 2. Minimal flat Win32 Apis container with a P/Invoke method.
    let _apis = file.TypeDef(
        "Windows.Win32.System.TestFlat",
        "Apis",
        writer::TypeDefOrRef::TypeRef(object),
        TypeAttributes::Public | TypeAttributes::Abstract | TypeAttributes::Sealed,
    );
    let flat_method = file.MethodDef(
        "GetTickCount",
        &Signature {
            flags: MethodCallAttributes::default(),
            return_type: Type::U32,
            types: vec![],
        },
        MethodAttributes::Public,
        MethodImplAttributes::default(),
    );
    file.ImplMap(
        flat_method,
        PInvokeAttributes::CallConvPlatformapi,
        "GetTickCount",
        "KERNEL32.dll",
    );
    fs::write(&native_winmd, file.into_stream()).unwrap();

    for (label, extra_args) in [
        (
            "pure Classic COM",
            vec!["--class-name", "Windows.Win32.System.TestCom.ITestCom"],
        ),
        (
            "pure Classic COM (dry-run)",
            vec![
                "--class-name",
                "Windows.Win32.System.TestCom.ITestCom",
                "--dry-run",
            ],
        ),
        (
            "pure flat Win32 (--class-name)",
            vec!["--class-name", "Windows.Win32.System.TestFlat.Apis"],
        ),
        (
            "pure flat Win32 (--namespace)",
            vec!["--namespace", "Windows.Win32.System.TestFlat"],
        ),
        (
            "pure flat Win32 (--namespace --dry-run)",
            vec!["--namespace", "Windows.Win32.System.TestFlat", "--dry-run"],
        ),
    ] {
        let out_dir = fixture
            .root
            .join(format!("fail_{}", label.replace([' ', '(', ')', '-'], "_")));
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"));
        cmd.args(["generate", "--winmd"])
            .arg(&native_winmd)
            .args(&extra_args)
            .args(["--lang", "js", "--native-dll-path"])
            .arg(fixture.dll("x64", "Contoso.ComponentTest.dll"))
            .arg("--output")
            .arg(&out_dir);
        let output = cmd.output().unwrap();
        assert!(
            !output.status.success(),
            "{label} must reject --native-dll-path"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("not supported for Classic COM-only or flat Win32-only"),
            "{label}: unexpected stderr:\n{stderr}"
        );
        assert!(
            !out_dir.exists(),
            "{label} must not leave partial output directory behind"
        );
    }
}
