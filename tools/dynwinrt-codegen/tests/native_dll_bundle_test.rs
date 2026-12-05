// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};
use windows_metadata::{FieldAttributes, Type, TypeAttributes, Value, writer};

mod common;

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
    assert!(
        root_init.contains("_import_module(\"._native_dlls\", __name__).register_native_dlls()")
    );
    assert!(!root_init.contains("\"_register_native_dlls"));

    let pyproject = fs::read_to_string(fixture.output.join("pyproject.toml")).unwrap();
    assert!(pyproject.contains("requires-python = \">=3.11,<3.16\""));
    assert!(pyproject.contains("[project.entry-points.pyinstaller40]"));
    assert!(pyproject.contains("hook-dirs = \"contoso_bindings._pyinstaller:get_hook_dirs\""));
    assert!(pyproject.contains("\"_native_dlls.json\", \"_native/components/*/*.dll\""));
    assert!(pyproject.contains("bdist_wheel = \"_dynwinrt_build.wheel.BootstrapWheel\""));

    let wheel_hook =
        fs::read_to_string(fixture.output.join("src/_dynwinrt_build/wheel.py")).unwrap();
    assert!(wheel_hook.contains("'py3', 'none', 'win_amd64.win_arm64'"));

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
}

#[test]
fn native_dll_path_validates_inputs_and_rejects_js_and_conflicts() {
    let fixture = Fixture::new();
    fixture.refused_unchanged(
        fixture
            .command("js")
            .arg("--native-dll-path")
            .arg(fixture.dll("x64", "Contoso.ComponentTest.dll")),
        "--native-dll-path requires --lang py",
    );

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
    let wheel_hook =
        fs::read_to_string(fixture.output.join("src/_dynwinrt_build/wheel.py")).unwrap();
    assert!(wheel_hook.contains("'py3', 'none', 'win_amd64'"));
    assert!(!wheel_hook.contains("win_arm64"));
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
            .args(["--winappsdk-version", "2.5", "--winappsdk-bootstrap-path"])
            .arg(fixture.bootstrap_dll("x64"))
            .arg("--winappsdk-bootstrap-path")
            .arg(fixture.bootstrap_dll("arm64"))
            .arg("--native-dll-path")
            .arg(fixture.dll("x64", "Contoso.ComponentTest.dll"))
            .output()
            .unwrap(),
    );
    let wheel_hook =
        fs::read_to_string(fixture.output.join("src/_dynwinrt_build/wheel.py")).unwrap();
    assert!(wheel_hook.contains("'py3', 'none', 'win_amd64'"));
    assert!(!wheel_hook.contains("win_arm64"));
    let pyproject = fs::read_to_string(fixture.output.join("pyproject.toml")).unwrap();
    assert!(pyproject.contains("_winappsdk.json"));
    assert!(pyproject.contains("_native_dlls.json"));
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
fn incremental_handoff_between_native_dll_and_winappsdk_preserves_wheel_hook_ownership() {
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
    let native_manifest_initial: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture_a.output.join(MANIFEST)).unwrap()).unwrap();
    assert!(
        native_manifest_initial["files"]
            .get("src/_dynwinrt_build/wheel.py")
            .is_some()
    );
    assert!(
        native_manifest_initial["files"]
            .get("MANIFEST.in")
            .is_some()
    );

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
    let wheel_a =
        fs::read_to_string(fixture_a.output.join("src/_dynwinrt_build/wheel.py")).unwrap();
    assert!(wheel_a.contains("'py3', 'none', 'win_amd64'"));
    assert!(!wheel_a.contains("win_arm64"));
    assert!(fixture_a.output.join("MANIFEST.in").is_file());

    let native_manifest_after: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture_a.output.join(MANIFEST)).unwrap()).unwrap();
    assert!(
        native_manifest_after["files"]
            .get("src/_dynwinrt_build/wheel.py")
            .is_none(),
        "native manifest must relinquish wheel.py ownership after winappsdk takeover"
    );
    assert!(
        native_manifest_after["files"].get("MANIFEST.in").is_none(),
        "native manifest must relinquish MANIFEST.in ownership after winappsdk takeover"
    );
    let winappsdk_manifest_after: serde_json::Value = serde_json::from_slice(
        &fs::read(fixture_a.output.join(".dynwinrt-winappsdk.json")).unwrap(),
    )
    .unwrap();
    assert!(
        winappsdk_manifest_after["files"]
            .get("src/_dynwinrt_build/wheel.py")
            .is_some()
    );
    assert!(
        winappsdk_manifest_after["files"]
            .get("MANIFEST.in")
            .is_some()
    );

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
    let wheel_b =
        fs::read_to_string(fixture_b.output.join("src/_dynwinrt_build/wheel.py")).unwrap();
    assert!(wheel_b.contains("'py3', 'none', 'win_arm64'"));
    assert!(!wheel_b.contains("win_amd64"));
    let native_manifest_b: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture_b.output.join(MANIFEST)).unwrap()).unwrap();
    assert!(
        native_manifest_b["files"]
            .get("src/_dynwinrt_build/wheel.py")
            .is_none()
    );
    assert!(native_manifest_b["files"].get("MANIFEST.in").is_none());

    let before_third_b = files(&fixture_b.output);
    succeeded(
        fixture_b
            .command("py")
            .args(["--class-name", "Widget"])
            .output()
            .unwrap(),
    );
    assert_eq!(files(&fixture_b.output), before_third_b);

    // Tampering with native-owned wheel.py before incremental winappsdk takeover must fail closed.
    let fixture_c = Fixture::new();
    succeeded(
        fixture_c
            .command("py")
            .arg("--native-dll-path")
            .arg(fixture_c.dll("x64", "Contoso.ComponentTest.dll"))
            .output()
            .unwrap(),
    );
    fs::write(
        fixture_c.output.join("src/_dynwinrt_build/wheel.py"),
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
