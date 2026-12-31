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
use dynwinrt_codegen::meta::{ClassMeta, InterfaceMeta, MethodMeta};
use dynwinrt_codegen::types::{TypeIdentity, TypeIdentityKind, TypeKind, TypeMeta, TypeRef};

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

fn run_mypy_and_pyright_pair(
    fixture: &Fixture,
    packages: &[&str],
    positive_consumer: &str,
    negative: Option<(&str, usize)>,
    no_pyi: bool,
) {
    let consumer_header = if no_pyi { "" } else { "# pyright: strict\n" };
    let consumer_path = fixture.0.join("consumer.py");
    fs::write(
        &consumer_path,
        format!("{consumer_header}{positive_consumer}"),
    )
    .unwrap();
    let negative_path = negative.map(|(source, _)| {
        let path = fixture.0.join("consumer_negative.py");
        fs::write(&path, format!("{consumer_header}{source}")).unwrap();
        path
    });
    let search_paths = fixture_stub_paths(fixture);
    let mypy_path = std::env::join_paths(&search_paths).unwrap();
    let cache = fixture.0.join(".mypy_cache");

    let mypy_python = common::resolve_mypy();
    let pyright = common::resolve_pyright();

    std::thread::scope(|scope| {
        let mypy_handle = mypy_python.as_ref().map(|python| {
            let mypy_path = &mypy_path;
            let cache = &cache;
            let consumer_path = &consumer_path;
            let negative_path = negative_path.as_deref();
            scope.spawn(move || {
                let mut cmd = Command::new(python);
                cmd.args([
                    "-m",
                    "mypy",
                    "--strict",
                    "--no-incremental",
                    "--no-pretty",
                    "--cache-dir",
                ])
                .arg(cache)
                .env("MYPYPATH", mypy_path)
                .env_remove("PYTHONPATH");
                if no_pyi {
                    cmd.args(["--follow-imports=silent"]);
                } else {
                    for pkg in packages {
                        cmd.arg(common::python_fixture_package(&fixture.0.join(pkg)));
                    }
                }
                cmd.arg(consumer_path);
                if let Some(neg) = negative_path {
                    cmd.arg(neg);
                }
                let output = cmd.output().unwrap();
                let stdout = String::from_utf8_lossy(&output.stdout);
                if let Some((_, expected_errors)) = negative {
                    assert!(
                        !output.status.success(),
                        "mypy unexpectedly passed (no_pyi={no_pyi}):\n{}",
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
                        "mypy reported errors outside consumer_negative.py (no_pyi={no_pyi}):\n{}\nfull output:\n{}",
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
                        "mypy failed (no_pyi={no_pyi}):\n{}",
                        diagnostics(&output)
                    );
                }
            })
        });

        // Single pyright pass checks generated .pyi stubs (standard mode + override soundness)
        // together with consumer.py (+ optional consumer_negative.py) under `# pyright: strict`.
        let pyright_handle = pyright.as_ref().map(|pyright| {
            let search_paths = &search_paths;
            scope.spawn(move || {
                let mut include = vec!["consumer.py".to_string()];
                if negative.is_some() {
                    include.push("consumer_negative.py".to_string());
                }
                if !no_pyi {
                    for pkg in packages {
                        let pkg_dir = common::python_fixture_package(&fixture.0.join(pkg));
                        let rel = pkg_dir
                            .strip_prefix(&fixture.0)
                            .unwrap()
                            .to_string_lossy()
                            .replace('\\', "/");
                        include.push(format!("{rel}/**/*.pyi"));
                    }
                }
                let cfg = fixture.0.join("pyrightconfig.json");
                fs::write(
                    &cfg,
                    serde_json::json!({
                        "include": include,
                        "extraPaths": search_paths,
                        "typeCheckingMode": "standard",
                        "reportIncompatibleMethodOverride": "error",
                    })
                    .to_string(),
                )
                .unwrap();
                let mut cmd = Command::new(pyright);
                cmd.arg("--project").arg(&cfg).env_remove("PYTHONPATH");
                if negative.is_some() {
                    cmd.arg("--outputjson");
                }
                let output = cmd.output().unwrap();
                if negative.is_some() {
                    assert!(
                        !output.status.success(),
                        "pyright unexpectedly passed (no_pyi={no_pyi}):\n{}",
                        diagnostics(&output)
                    );
                    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout)
                        .unwrap_or_else(|err| {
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
                        if Path::new(file)
                            .file_name()
                            .and_then(|n| n.to_str())
                            == Some("consumer_negative.py")
                        {
                            negative_errors += 1;
                        } else {
                            unexpected.push(diag.to_string());
                        }
                    }
                    assert!(
                        unexpected.is_empty(),
                        "pyright reported errors outside consumer_negative.py (no_pyi={no_pyi}):\n{}",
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
                        "pyright check failed (no_pyi={no_pyi}):\n{}",
                        diagnostics(&output)
                    );
                }
            })
        });

        if let Some(handle) = mypy_handle {
            handle.join().unwrap();
        }
        if let Some(handle) = pyright_handle {
            handle.join().unwrap();
        }
    });
}

fn run_python_script(fixture: &Fixture, script: &str) {
    let python = common::resolve_python();
    let probe = Command::new(&python)
        .args([
            "-c",
            "from dynwinrt import DynWinRTValue; assert hasattr(DynWinRTValue, 'get_runtime_class_name')",
        ])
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
fn upgrade1_required_interfaces_and_sub_interface_acceptance() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        return;
    };
    let run_variant = |no_pyi: bool| {
        let fixture = Fixture::new("w6-u1");
        let pkg = fixture.0.join("sdk");
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"));
        cmd.args(["generate", "--winmd"]).arg(&winmd).args([
            "--class-name",
            "Windows.Storage.StorageFile,Windows.Graphics.Imaging.BitmapDecoder,\
             Windows.Graphics.Imaging.BitmapEncoder,\
             Windows.Storage.Streams.DataReader,\
             Windows.Storage.Streams.InMemoryRandomAccessStream,\
             Windows.Media.SpeechSynthesis.SpeechSynthesisStream,\
             Windows.Foundation.Collections.PropertySet,\
             Windows.Foundation.Uri,\
             Windows.UI.Xaml.Controls.Button",
            "--lang",
            "py",
            "--output",
        ]);
        cmd.arg(&pkg);
        if no_pyi {
            cmd.arg("--no-pyi");
        }
        let output = cmd.output().unwrap();
        assert!(output.status.success(), "{}", diagnostics(&output));

        if no_pyi {
            // --no-pyi omits py.typed / .pyi stubs; verify every generated .py module
            // compiles cleanly and executes the full runtime check below.
            let pkg_dir = common::python_fixture_package(&pkg);
            assert!(!pkg_dir.join("py.typed").exists());
            assert!(pkg_dir.join("_runtime_classes.py").is_file());
            assert!(!pkg_dir.join("_runtime_classes.pyi").exists());
            let compile = Command::new(common::resolve_python())
                .args(["-m", "compileall", "-q"])
                .arg(&pkg_dir)
                .output()
                .unwrap();
            assert!(
                compile.status.success(),
                "compileall failed on --no-pyi package:\n{}",
                diagnostics(&compile)
            );
        } else {
            let obs_map_mod = common::python_module(TypeIdentity::closed_generic(
                TypeIdentityKind::Interface,
                "Windows.Foundation.Collections",
                "IObservableMap`2",
                [
                    TypeMeta::String.type_identity(),
                    TypeMeta::Object.type_identity(),
                ],
            ));
            // Positive + negative typing checked in one batched pass so Button's transitive stubs
            // are parsed only once by mypy while preserving every positive and negative assertion.
            run_mypy_and_pyright_pair(
                &fixture,
                &["sdk"],
                &format!(
                    r#"from collections.abc import MutableMapping
from sdk.windows.foundation import IClosable
from sdk.windows.foundation.collections import PropertySet
from sdk.windows.foundation.collections.i_property_set import IPropertySetLike
from sdk.{obs_map_mod} import IObservableMap_String_ObjectLike
from sdk.windows.graphics.imaging import BitmapDecoder
from sdk.windows.media.speech_synthesis import SpeechSynthesisStream
from sdk.windows.storage import IStorageItem, StorageFile
from sdk.windows.storage.streams import (
    IContentTypeProvider,
    IInputStream,
    IOutputStream,
    IRandomAccessStream,
    IRandomAccessStreamWithContentType,
    InMemoryRandomAccessStream,
)
from sdk.windows.ui.xaml.controls import Button

def accept_ras(stream: IRandomAccessStream) -> int:
    return stream.size

def accept_ras_ct(stream: IRandomAccessStreamWithContentType) -> str:
    return stream.content_type

def accept_input(stream: IInputStream) -> IInputStream:
    return stream

def accept_output(stream: IOutputStream) -> IOutputStream:
    return stream

def accept_closable(c: IClosable) -> None:
    c.close()

def accept_content_type(p: IContentTypeProvider) -> str:
    return p.content_type

def accept_storage_item(item: IStorageItem) -> str:
    return item.name

def accept_map(m: MutableMapping[str, object]) -> int:
    return len(m)

def accept_obs_map_like(m: IObservableMap_String_ObjectLike) -> int:
    return len(m)

def accept_prop_set_like(m: IPropertySetLike) -> int:
    return len(m)

async def verify(
    file: StorageFile,
    stream: IRandomAccessStreamWithContentType,
    mem: InMemoryRandomAccessStream,
    speech: SpeechSynthesisStream,
    props: PropertySet,
    button: Button,
) -> None:
    # Direct sub-interface acceptance (the exact ocr-image/app.py pattern!)
    decoder = await BitmapDecoder.create_async(stream)
    _ = decoder.pixel_width

    # Direct flattened required-interface members on IRandomAccessStreamWithContentType
    _ = stream.size
    _ = stream.position
    _ = stream.can_read
    _ = stream.can_write
    stream.seek(0)
    _ = stream.content_type
    with stream as entered:
        _ = entered.content_type

    # Implicit upcasting across required-interface chains
    _ = accept_ras(stream)
    _ = accept_ras(mem)
    _ = accept_ras(speech)
    _ = accept_ras_ct(speech)
    _ = accept_input(stream)
    _ = accept_output(stream)
    accept_closable(stream)
    _ = accept_content_type(stream)
    _ = accept_storage_item(file)
    _ = accept_obs_map_like(props)
    _ = accept_prop_set_like(props)
    button.width = button.width + 1.0
    button.once_loaded(lambda sender, args: None)
"#
                ),
                Some((
                    r#"from sdk.windows.foundation import Uri
from sdk.windows.graphics.imaging import BitmapDecoder
from sdk.windows.storage.streams import IInputStream, IRandomAccessStream
from sdk.windows.ui.xaml.controls import Button

def accept_ras(stream: IRandomAccessStream) -> None:
    pass

async def reject(uri: Uri, input_only: IInputStream, button: Button) -> None:
    await BitmapDecoder.create_async(uri)
    accept_ras(input_only)
    accept_ras(uri)
    button.width = "wide"
"#,
                    4,
                )),
                false,
            );
        }

        // Real Windows runtime execution: StorageFile.open_read_async() -> BitmapDecoder.create_async(stream)
        // with ZERO .as_interface(...) and direct flattened required-interface calls.
        run_python_script(
            &fixture,
            r#"import asyncio
import tempfile
from pathlib import Path
from dynwinrt import RoApartment, projected_lifetime_scope
from sdk.windows.graphics.imaging import (
    BitmapAlphaMode,
    BitmapDecoder,
    BitmapEncoder,
    BitmapPixelFormat,
)
from sdk.windows.storage import StorageFile
from sdk.windows.storage.streams import (
    IRandomAccessStream,
    IRandomAccessStreamWithContentType,
    InMemoryRandomAccessStream,
)
import sdk
from sdk.windows.ui.xaml import FrameworkElement
from sdk.windows.ui.xaml.controls import Button

assert Button.width.fget and Button.width.fset
assert Button.width is not FrameworkElement.width
assert Button.measure_override.__module__ == Button.__module__
if Path(sdk.__file__).with_name("py.typed").exists():
    from sdk.windows.ui.xaml.i_framework_element import _dynwinrt_cast_mixin
    assert Button.width is _dynwinrt_cast_mixin.width
    assert Button.on_loaded is _dynwinrt_cast_mixin.on_loaded
    assert Button.once_loaded is _dynwinrt_cast_mixin.once_loaded
else:
    assert Button.on_loaded.__module__ == Button.__module__

async def main() -> None:
    with RoApartment(1), projected_lifetime_scope():
        # Encode a valid 1x1 PNG into an InMemoryRandomAccessStream, then write to a temp file.
        mem = InMemoryRandomAccessStream()
        encoder = await BitmapEncoder.create_async(BitmapEncoder.get_png_encoder_id(), mem)
        encoder.set_pixel_data(
            BitmapPixelFormat.Bgra8,
            BitmapAlphaMode.Straight,
            1,
            1,
            96.0,
            96.0,
            bytes([0, 0, 255, 255]),
        )
        await encoder.flush_async()
        # Pass InMemoryRandomAccessStream directly to BitmapDecoder.create_async (no .as_interface!).
        mem.seek(0)
        dec_mem = await BitmapDecoder.create_async(mem)
        assert dec_mem.pixel_width == 1 and dec_mem.pixel_height == 1

        # Now open a real StorageFile via open_read_async() -> IRandomAccessStreamWithContentType
        # and pass it directly to BitmapDecoder.create_async(stream) with ZERO .as_interface()!
        with tempfile.TemporaryDirectory() as tmp:
            png_path = Path(tmp) / "pixel.png"
            mem.seek(0)
            from sdk.windows.storage.streams import DataReader
            reader = DataReader(mem.get_input_stream_at(0))
            loaded = await reader.load_async(mem.size)
            png_bytes = reader.read_buffer(loaded).to_bytes()
            png_path.write_bytes(png_bytes)

            storage_file = await StorageFile.get_file_from_path_async(str(png_path))
            with await storage_file.open_read_async() as stream:
                assert isinstance(stream, IRandomAccessStreamWithContentType)
                # Direct required-interface members flattened onto IRandomAccessStreamWithContentType
                assert stream.size == len(png_bytes)
                assert stream.can_read is True
                assert stream.position == 0
                assert "png" in stream.content_type.lower() or stream.content_type != ""
                stream.seek(0)
                # Implicit sub-interface acceptance without .as_interface(IRandomAccessStream)!
                decoder = await BitmapDecoder.create_async(stream)
                assert decoder.pixel_width == 1 and decoder.pixel_height == 1

asyncio.run(main())
"#,
        );
    };
    for no_pyi in [false, true] {
        run_variant(no_pyi);
    }
}

#[test]
fn upgrade2_dynamic_runtime_class_auto_projection_and_raw_opt_out() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        return;
    };
    let fixture = Fixture::new("w6-u2");
    let auto_pkg = fixture.0.join("auto_sdk");
    let raw_pkg = fixture.0.join("raw_sdk");

    // Default generation (auto-projection enabled)
    let out = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--class-name",
            "Windows.Foundation.Uri,Windows.Foundation.Collections.PropertySet,Windows.Foundation.PropertyValue,Windows.Foundation.IPropertyValue",
            "--lang",
            "py",
            "--output",
        ])
        .arg(&auto_pkg)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", diagnostics(&out));

    // Verify _runtime_classes.py and .pyi emitted
    let pkg_dir = common::python_fixture_package(&auto_pkg);
    let registry_src = fs::read_to_string(pkg_dir.join("_runtime_classes.py")).unwrap();
    assert!(
        registry_src.contains("\"Windows.Foundation.Uri\":"),
        "{registry_src}"
    );
    assert!(pkg_dir.join("_runtime_classes.pyi").is_file());

    let pv = fs::read_to_string(pkg_dir.join("windows/foundation/property_value.py")).unwrap();
    for name in [
        "create_int32",
        "create_string",
        "create_point_array",
        "create_inspectable",
        "create_inspectable_array",
    ] {
        let body = pv
            .split_once(&format!("def {name}("))
            .unwrap()
            .1
            .split_once("\n\n")
            .unwrap()
            .0;
        if name.starts_with("create_inspectable") {
            assert!(body.contains("_dynwinrt_project_object"), "{name}: {body}");
        } else {
            assert!(
                !body.contains("_dynwinrt_project_object")
                    && body.contains("return None if _value.is_null() else _value"),
                "{name}: {body}"
            );
        }
    }

    // Opt-out generation (--raw-object-returns) emits deprecation warning on stderr
    let raw_out = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--class-name",
            "Windows.Foundation.Uri,Windows.Foundation.Collections.PropertySet",
            "--lang",
            "py",
            "--raw-object-returns",
            "--output",
        ])
        .arg(&raw_pkg)
        .output()
        .unwrap();
    assert!(raw_out.status.success(), "{}", diagnostics(&raw_out));
    let stderr = String::from_utf8_lossy(&raw_out.stderr);
    assert!(
        stderr.contains("--raw-object-returns") && stderr.contains("deprecated"),
        "expected deprecation warning on stderr, got:\n{stderr}"
    );

    // Both --lang py and --lang js accept --raw-object-returns with a deprecation warning
    let js_raw = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--class-name",
            "Windows.Foundation.Uri",
            "--lang",
            "js",
            "--raw-object-returns",
            "--output",
        ])
        .arg(fixture.0.join("js_raw"))
        .output()
        .unwrap();
    assert!(js_raw.status.success(), "{}", diagnostics(&js_raw));
    assert!(String::from_utf8_lossy(&js_raw.stderr).contains("--raw-object-returns is deprecated"));

    // Verify raw_sdk stub keeps DynWinRTValue | None for Object returns
    let raw_ps_stub = fs::read_to_string(
        common::python_fixture_package(&raw_pkg)
            .join("windows/foundation/collections/property_set.pyi"),
    )
    .unwrap();
    assert!(
        raw_ps_stub.contains("def lookup(self, key: str) -> DynWinRTValue | None: ..."),
        "{raw_ps_stub}"
    );

    // Runtime verification: auto-projection on Object returns, boxed values stay DynWinRTValue,
    // --raw-object-returns keeps raw DynWinRTValue, project_as() still works, zero leaks.
    run_python_script(
        &fixture,
        r#"from dynwinrt import DynWinRTValue, RoApartment, project_as, projected_lifetime_scope
from dynwinrt.values import UInt32
from auto_sdk.windows.foundation import PropertyValue, Uri as AutoUri
from auto_sdk.windows.foundation.collections import PropertySet as AutoPropertySet
from raw_sdk.windows.foundation import Uri as RawUri
from raw_sdk.windows.foundation.collections import PropertySet as RawPropertySet

with RoApartment(1), projected_lifetime_scope():
    # 1. Auto-projected Object returns (PropertySet + PropertyValue + event sender)
    ps = AutoPropertySet()
    uri = AutoUri("https://example.com/auto")
    ps["uri"] = uri
    ps["text"] = "hello"
    ps["u32"] = UInt32(9)
    ps["empty"] = None

    got_uri = ps["uri"]
    assert isinstance(got_uri, AutoUri)
    assert got_uri.host == "example.com"
    assert got_uri.path == "/auto"

    # Boxed IPropertyValue stays DynWinRTValue (unbox_object / .unbox() still work!)
    got_text = ps["text"]
    assert isinstance(got_text, DynWinRTValue)
    assert got_text.unbox() == "hello"
    got_u32 = ps["u32"]
    assert isinstance(got_u32, DynWinRTValue)
    assert got_u32.unbox() == 9
    assert isinstance(got_u32.unbox(preserve_type=True), UInt32)
    assert ps["empty"] is None
    assert isinstance(PropertyValue.create_inspectable(uri), AutoUri)
    with projected_lifetime_scope():
        text = PropertyValue.create_string("scoped")
        assert isinstance(text, DynWinRTValue) and text.unbox() == "scoped"
    assert text.is_released()

    # Uncached fresh Uri returned from Windows (separate scope) auto-projects & consumes temp handle
    with projected_lifetime_scope():
        fresh_ps = AutoPropertySet()
        fresh_ps["u"] = AutoUri("https://fresh.example/path")
        # Create a brand-new native Uri via PropertyValue.create_inspectable_array
        boxed_arr = PropertyValue.create_inspectable_array([AutoUri("https://arr.example/1")])
        assert isinstance(boxed_arr, DynWinRTValue)
        from auto_sdk.windows.foundation import IPropertyValue
        pv = IPropertyValue.from_value(boxed_arr)
        arr = pv.get_inspectable_array()
        assert len(arr) == 1 and isinstance(arr[0], AutoUri)
        assert arr[0].host == "arr.example"

    # 2. --raw-object-returns opt-out keeps raw DynWinRTValue, and project_as() still works
    raw_ps = RawPropertySet()
    raw_uri = RawUri("https://raw.example/optout")
    raw_ps["uri"] = raw_uri
    raw_got = raw_ps["uri"]
    assert isinstance(raw_got, DynWinRTValue)
    assert raw_got.get_runtime_class_name() == "Windows.Foundation.Uri"
    projected = project_as(raw_got, RawUri)
    assert isinstance(projected, RawUri) and projected.host == "raw.example"
"#,
    );

    // Part B: Unsealed base-class downcasting + sealed class zero-overhead skip
    let synth = Fixture::new("w6-u2-unsealed");
    let synth_pkg = synth.0.join("synth");
    fs::create_dir_all(&synth_pkg).unwrap();

    let panel_base_iface = InterfaceMeta {
        name: "IPanelBase".into(),
        namespace: "Contoso".into(),
        iid: "11111111-1111-1111-1111-111111111101".into(),
        ..Default::default()
    };
    let stack_child_iface = InterfaceMeta {
        name: "IStackChild".into(),
        namespace: "Contoso".into(),
        iid: "11111111-1111-1111-1111-111111111102".into(),
        ..Default::default()
    };
    let other_iface = InterfaceMeta {
        name: "IOtherClass".into(),
        namespace: "Contoso".into(),
        iid: "11111111-1111-1111-1111-111111111103".into(),
        ..Default::default()
    };
    let sealed_iface = InterfaceMeta {
        name: "ISealedLeaf".into(),
        namespace: "Contoso".into(),
        iid: "11111111-1111-1111-1111-111111111104".into(),
        ..Default::default()
    };

    let panel_base_type = TypeMeta::RuntimeClass {
        namespace: "Contoso".into(),
        name: "PanelBase".into(),
        default_interface: Some(Box::new(TypeMeta::Interface {
            namespace: "Contoso".into(),
            name: "IPanelBase".into(),
            iid: panel_base_iface.iid.clone(),
        })),
    };
    let sealed_type = TypeMeta::RuntimeClass {
        namespace: "Contoso".into(),
        name: "SealedLeaf".into(),
        default_interface: Some(Box::new(TypeMeta::Interface {
            namespace: "Contoso".into(),
            name: "ISealedLeaf".into(),
            iid: sealed_iface.iid.clone(),
        })),
    };

    let panel_base_ref = TypeRef {
        namespace: "Contoso".into(),
        name: "PanelBase".into(),
        kind: TypeKind::Class,
    };
    let panel_base = ClassMeta {
        name: "PanelBase".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.PanelBase".into(),
        default_interface: Some(panel_base_iface),
        is_sealed: false,
        ..Default::default()
    };
    let stack_child = ClassMeta {
        name: "StackChild".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.StackChild".into(),
        base_class: Some(panel_base_ref.clone()),
        ancestor_classes: vec![panel_base_ref],
        default_interface: Some(stack_child_iface),
        is_sealed: false,
        ..Default::default()
    };
    let other_class = ClassMeta {
        name: "OtherClass".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.OtherClass".into(),
        default_interface: Some(other_iface),
        is_sealed: true,
        ..Default::default()
    };
    let sealed_leaf = ClassMeta {
        name: "SealedLeaf".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.SealedLeaf".into(),
        default_interface: Some(sealed_iface),
        is_sealed: true,
        ..Default::default()
    };
    let host_iface = InterfaceMeta {
        name: "IHost".into(),
        namespace: "Contoso".into(),
        iid: "11111111-1111-1111-1111-111111111105".into(),
        methods: vec![
            MethodMeta {
                name: "GetPanel".into(),
                vtable_index: 6,
                params: vec![],
                return_type: Some(panel_base_type.clone()),
                ..Default::default()
            },
            MethodMeta {
                name: "GetSealed".into(),
                vtable_index: 7,
                params: vec![],
                return_type: Some(sealed_type),
                ..Default::default()
            },
            MethodMeta {
                name: "GetPanels".into(),
                vtable_index: 8,
                params: vec![],
                return_type: Some(TypeMeta::Array(Box::new(panel_base_type))),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let host = ClassMeta {
        name: "Host".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.Host".into(),
        default_interface: Some(host_iface),
        is_sealed: true,
        ..Default::default()
    };

    let class_identity = |c: &ClassMeta| {
        TypeIdentity::named(TypeIdentityKind::Class, c.namespace.clone(), c.name.clone())
    };
    let all_classes = vec![panel_base, stack_child, other_class, sealed_leaf, host];
    let mut context =
        PythonProjectionContext::packaged(all_classes.iter().map(class_identity)).unwrap();
    context.register_unsealed_classes(&all_classes);

    fs::write(
        synth_pkg.join("_runtime.py"),
        python::generate_runtime_support_module(),
    )
    .unwrap();
    fs::write(
        synth_pkg.join("_runtime.pyi"),
        python_stub::generate_runtime_support_stub(),
    )
    .unwrap();
    fs::write(
        synth_pkg.join("_typing.pyi"),
        python_stub::generate_typing_support_module(),
    )
    .unwrap();
    let registry_entries: Vec<(String, String, String)> = all_classes
        .iter()
        .map(|c| {
            let id = class_identity(c);
            (
                c.full_name.clone(),
                context.implementation_module(&id),
                context.projected_name(&id),
            )
        })
        .collect();
    fs::write(
        synth_pkg.join("_runtime_classes.py"),
        python::generate_runtime_classes_module(&registry_entries),
    )
    .unwrap();
    fs::write(synth_pkg.join("__init__.py"), "").unwrap();

    let empty_delegates = HashSet::new();
    for class in &all_classes {
        let id = class_identity(class);
        let module = context.implementation_module(&id);
        let src = python::generate_class(&context, class, &empty_delegates);
        common::write_python_module_file(&synth_pkg, &module, "py", &src);
    }

    let host_src = fs::read_to_string(synth_pkg.join("contoso/host.py")).unwrap();
    // Unsealed base-class returns use _dynwinrt_project_class / _dynwinrt_wrap_unsealed_values
    assert!(
        host_src.contains("_dynwinrt_project_class("),
        "unsealed return should call _dynwinrt_project_class:\n{host_src}"
    );
    assert!(
        host_src.contains("_dynwinrt_wrap_unsealed_values("),
        "unsealed array return should call _dynwinrt_wrap_unsealed_values:\n{host_src}"
    );
    // Sealed return skips GetRuntimeClassName / _dynwinrt_project_class
    let get_sealed_fn = host_src
        .split("def get_sealed(")
        .nth(1)
        .unwrap()
        .split("\n    def ")
        .next()
        .unwrap();
    assert!(
        !get_sealed_fn.contains("_dynwinrt_project_class"),
        "sealed return must skip _dynwinrt_project_class:\n{get_sealed_fn}"
    );

    let child_src = fs::read_to_string(synth_pkg.join("contoso/stack_child.py")).unwrap();
    assert!(
        child_src.contains("_dynwinrt_ancestors = ('Contoso.PanelBase',)"),
        "{child_src}"
    );

    // With --raw-object-returns, unsealed base-class auto-downcasting is also disabled!
    let mut raw_context = context.clone();
    raw_context.set_raw_object_returns(true);
    let raw_host_src = python::generate_class(&raw_context, &all_classes[4], &empty_delegates);
    assert!(
        !raw_host_src.contains("_dynwinrt_project_class")
            && !raw_host_src.contains("_dynwinrt_wrap_unsealed_values"),
        "--raw-object-returns must also disable unsealed class auto-downcasting:\n{raw_host_src}"
    );

    // Runtime test of _dynwinrt_project_class downcasting, ancestry check, and QI-failure fallback
    run_python_script(
        &synth,
        r#"import sys
from synth._runtime import _dynwinrt_project_class
from synth.contoso import host as host_module
from types import SimpleNamespace
from synth.contoso.panel_base import PanelBase
from synth.contoso.stack_child import StackChild
from synth.contoso.other_class import OtherClass

class FakeNative:
    def __init__(self, class_name, fail_qi=False):
        self._class_name = class_name
        self._fail_qi = fail_qi
        self.released = False

    def is_null(self):
        return False

    def is_released(self):
        return self.released

    def release(self):
        self.released = True

    def get_runtime_class_name(self):
        return self._class_name

# Patch _from_native on synthetic classes to test dispatch & release cleanly without WinRT activation
def make_from_native(cls, should_fail=False):
    def _from_native(value):
        if should_fail or value._fail_qi:
            raise OSError("E_NOINTERFACE")
        inst = object.__new__(cls)
        inst._obj = object()  # distinct handle (simulating QI result)
        return inst
    return classmethod(lambda c, v: _from_native(v))

PanelBase._from_native = make_from_native(PanelBase)
StackChild._from_native = make_from_native(StackChild)
OtherClass._from_native = make_from_native(OtherClass)

# 1. Exact subclass in ancestry -> projects as StackChild and releases temp handle!
raw1 = FakeNative("Contoso.StackChild")
host_module._s_IHost[6] = SimpleNamespace(get_obj=lambda obj: raw1)
res1 = host_module.Host.get_panel(SimpleNamespace(_obj=object()))
assert type(res1) is StackChild and isinstance(res1, StackChild)
assert raw1.released is True

# 2. Unrelated class NOT in ancestry -> falls back safely to PanelBase!
raw2 = FakeNative("Contoso.OtherClass")
res2 = _dynwinrt_project_class(raw2, "contoso.panel_base", "PanelBase")
assert type(res2) is PanelBase
assert raw2.released is True

# 3. Unknown ungenerated runtime class -> falls back safely to PanelBase!
raw3 = FakeNative("Contoso.NotGenerated")
res3 = _dynwinrt_project_class(raw3, "contoso.panel_base", "PanelBase")
assert type(res3) is PanelBase
assert raw3.released is True

# 4. Subclass QI failure -> falls back cleanly to PanelBase!
StackChild._from_native = make_from_native(StackChild, should_fail=True)
raw4 = FakeNative("Contoso.StackChild")
res4 = _dynwinrt_project_class(raw4, "contoso.panel_base", "PanelBase")
assert type(res4) is PanelBase
assert raw4.released is True
"#,
    );
}

#[test]
fn upgrade3_unambiguous_object_autoboxing_and_event_typing() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        return;
    };
    let fixture = Fixture::new("w6-u3");
    let pkg = fixture.0.join("sdk");
    let out = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--class-name",
            "Windows.Foundation.Collections.PropertySet,\
             Windows.Foundation.Uri,\
             Windows.Devices.Enumeration.DeviceWatcher",
            "--lang",
            "py",
            "--output",
        ])
        .arg(&pkg)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", diagnostics(&out));

    // Positive + negative typing checked in one batched pass.
    run_mypy_and_pyright_pair(
        &fixture,
        &["sdk"],
        r#"from datetime import datetime, timedelta, timezone
from uuid import UUID
from dynwinrt import DynWinRTValue, WinGUID
from dynwinrt.values import Double, Int32, Int32Array, Point, Single, UInt32
from sdk.windows.devices.enumeration import DeviceWatcher
from sdk.windows.foundation import Uri
from sdk.windows.foundation.collections import PropertySet

def check_autoboxing(ps: PropertySet, uri: Uri, raw: DynWinRTValue) -> None:
    ps["s"] = "hello"
    ps["b"] = True
    ps["uuid"] = UUID("12345678-1234-5678-1234-567812345678")
    ps["guid"] = WinGUID.parse("12345678-1234-5678-1234-567812345678")
    ps["dt"] = datetime(2025, 1, 1, tzinfo=timezone.utc)
    ps["td"] = timedelta(seconds=5)
    ps["bytes"] = b"\x01\x02"
    ps["ba"] = bytearray(b"\x03")
    ps["mv"] = memoryview(b"\x04")
    ps["i32"] = Int32(-1)
    ps["u32"] = UInt32(42)
    ps["f32"] = Single(1.5)
    ps["f64"] = Double(2.5)
    ps["pt"] = Point(1.0, 2.0)
    ps["arr"] = Int32Array([1, 2, 3])
    ps["none"] = None
    ps["raw"] = raw
    ps["uri"] = uri

def check_event_callback(watcher: DeviceWatcher) -> None:
    # No DynWinRTValue import required for unused Object event args!
    def on_stopped(_sender: DeviceWatcher, _args: object | None) -> None:
        pass

    unsub1 = watcher.subscribe_stopped(on_stopped)
    unsub2 = watcher.subscribe_stopped(lambda _s, _a: None)
    unsub1()
    unsub2()
"#,
        Some((
            r#"from sdk.windows.foundation.collections import PropertySet

def reject_ambiguous(ps: PropertySet) -> None:
    ps["int"] = 42
    ps["float"] = 3.14
    ps["list"] = [1, 2]
    ps["tuple"] = (1, 2)
    ps["obj"] = object()
"#,
            5,
        )),
        false,
    );

    // Real Windows runtime check + deterministic temp handle release + rejection of ambiguous inputs
    run_python_script(
        &fixture,
        r#"from datetime import datetime, timedelta, timezone
from enum import StrEnum
from uuid import UUID
import dynwinrt
from dynwinrt import DynWinRTValue, RoApartment, WinGUID, projected_lifetime_scope
from dynwinrt.values import Double, Int32, Int32Array, Point, Single, UInt32
from dynwinrt import _projection_v1 as rt
from sdk.windows.foundation import Uri
from sdk.windows.foundation.collections import PropertySet

class Color(StrEnum):
    RED = "red"

with RoApartment(1), projected_lifetime_scope():
    ps = PropertySet()
    u = UUID("12345678-1234-5678-1234-567812345678")
    g = WinGUID.parse("12345678-1234-5678-1234-567812345678")
    dt = datetime(2025, 1, 2, 3, 4, 5, tzinfo=timezone.utc)
    td = timedelta(seconds=7)

    # Spy on temp handle allocation to prove deterministic release upon method exit!
    created_temps = []
    orig_box = rt._dynwinrt_runtime_to_winrt_object
    def spy_box(*args, **kwargs):
        boxed = orig_box(*args, **kwargs)
        created_temps.append(boxed)
        return boxed
    rt._dynwinrt_runtime_to_winrt_object = spy_box
    try:
        ps["s"] = "hello"
        ps["b"] = True
        ps["uuid"] = u
        ps["guid"] = g
        ps["dt"] = dt
        ps["td"] = td
        ps["bytes"] = b"\x01\x02"
        ps["ba"] = bytearray(b"\x03\x04")
        ps["mv"] = memoryview(b"\x05\x06")
        ps["i32"] = Int32(-1)
        ps["u32"] = UInt32(42)
        ps["f32"] = Single(1.5)
        ps["f64"] = Double(2.5)
        ps["pt"] = Point(1.0, 2.0)
        ps["arr"] = Int32Array([10, 20])
        ps["none"] = None
        ps["uri"] = Uri("https://example.com/boxed")
    finally:
        rt._dynwinrt_runtime_to_winrt_object = orig_box

    assert len(created_temps) == 15
    assert all(t.is_released() for t in created_temps), "temp boxed handles were leaked!"

    assert ps["s"].unbox() == "hello"
    assert ps["b"].unbox() is True
    assert ps["uuid"].unbox() == u
    assert ps["guid"].unbox() == u
    assert ps["dt"].unbox() == dt
    assert ps["td"].unbox() == td
    assert ps["bytes"].unbox() == b"\x01\x02"
    assert ps["ba"].unbox() == b"\x03\x04"
    assert ps["mv"].unbox() == b"\x05\x06"
    assert ps["i32"].unbox() == -1
    assert ps["u32"].unbox() == 42 and isinstance(ps["u32"].unbox(preserve_type=True), UInt32)
    assert ps["f32"].unbox() == 1.5 and isinstance(ps["f32"].unbox(preserve_type=True), Single)
    assert ps["f64"].unbox() == 2.5 and type(ps["f64"].unbox(preserve_type=True)) is float
    assert ps["pt"].unbox() == Point(1.0, 2.0)
    assert ps["arr"].unbox() == [10, 20]
    assert ps["none"] is None
    assert isinstance(ps["uri"], Uri) and ps["uri"].host == "example.com"

    # Ambiguous inputs must raise TypeError and leave the map unchanged
    for bad in (42, 3.14, [1, 2], (1, 2), object(), Color.RED):
        try:
            ps["bad"] = bad
        except TypeError:
            pass
        else:
            raise AssertionError(f"ambiguous value {bad!r} was unexpectedly accepted")
        assert "bad" not in ps
"#,
    );
}

#[test]
fn upgrade4_unbox_method_on_value_and_iproperty_value() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        return;
    };
    let fixture = Fixture::new("w6-u4");
    let pkg = fixture.0.join("sdk");
    let out = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--class-name",
            "Windows.Foundation.PropertyValue,Windows.Foundation.IPropertyValue,Windows.Foundation.Collections.PropertySet,Windows.Foundation.Uri",
            "--lang",
            "py",
            "--output",
        ])
        .arg(&pkg)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", diagnostics(&out));

    run_mypy_and_pyright_pair(
        &fixture,
        &["sdk"],
        r#"from dynwinrt import DynWinRTValue, unbox_object
from sdk.windows.foundation import IPropertyValue, Uri

def check(raw: DynWinRTValue, pv: IPropertyValue, uri: Uri) -> None:
    _a = raw.unbox()
    _b = raw.unbox(preserve_type=True)
    _c = pv.unbox()
    _d = pv.unbox(preserve_type=True)
    _e = unbox_object(pv)
    _f = unbox_object(pv, preserve_type=True)
    _g = unbox_object(uri)
    _h = unbox_object(None)
    _ = (_a, _b, _c, _d, _e, _f, _g, _h)
"#,
        Some((
            r#"from dynwinrt import unbox_object

def reject() -> None:
    unbox_object(42)
    unbox_object("hi")
    unbox_object(object())
"#,
            3,
        )),
        false,
    );

    run_python_script(
        &fixture,
        r#"from dynwinrt import DynWinRTValue, RoApartment, projected_lifetime_scope, unbox_object
from dynwinrt.values import UInt32
from sdk.windows.foundation import IPropertyValue, Uri
from sdk.windows.foundation.collections import PropertySet

with RoApartment(1), projected_lifetime_scope():
    ps = PropertySet()
    ps["s"] = "hello"
    ps["u"] = UInt32(42)

    raw_s = ps["s"]
    assert isinstance(raw_s, DynWinRTValue)
    assert raw_s.unbox() == "hello"
    assert raw_s.unbox(preserve_type=True) == "hello"

    raw_u = ps["u"]
    assert isinstance(raw_u, DynWinRTValue)
    assert raw_u.unbox() == 42
    preserved = raw_u.unbox(preserve_type=True)
    assert isinstance(preserved, UInt32) and preserved == 42

    pv = IPropertyValue.from_value(raw_u)
    assert pv.unbox() == 42
    pv_preserved = pv.unbox(preserve_type=True)
    assert isinstance(pv_preserved, UInt32) and pv_preserved == 42
    assert unbox_object(pv) == 42
    assert isinstance(unbox_object(pv, preserve_type=True), UInt32)

    # Non-IPropertyValue behaves identically to unbox_object(raw) and preserves wrapper identity
    uri = Uri("https://example.com")
    assert uri._obj.unbox() is uri._obj
    assert unbox_object(uri._obj) is uri._obj
    assert unbox_object(uri) is uri
    assert unbox_object(uri, preserve_type=True) is uri
"#,
    );
}

#[test]
fn upgrade5_observable_collections_ergonomics() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        return;
    };
    let fixture = Fixture::new("w6-u5");
    let pkg = fixture.0.join("sdk");
    let out = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--class-name",
            "Windows.Foundation.Collections.PropertySet,\
             Windows.Foundation.Collections.StringMap,\
             Windows.Media.Playback.MediaPlaybackList",
            "--lang",
            "py",
            "--output",
        ])
        .arg(&pkg)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", diagnostics(&out));

    let obs_obj_mod = common::python_module(TypeIdentity::closed_generic(
        TypeIdentityKind::Interface,
        "Windows.Foundation.Collections",
        "IObservableMap`2",
        [
            TypeMeta::String.type_identity(),
            TypeMeta::Object.type_identity(),
        ],
    ));
    let obs_str_mod = common::python_module(TypeIdentity::closed_generic(
        TypeIdentityKind::Interface,
        "Windows.Foundation.Collections",
        "IObservableMap`2",
        [
            TypeMeta::String.type_identity(),
            TypeMeta::String.type_identity(),
        ],
    ));
    let obs_vec_mod = common::python_module(TypeIdentity::closed_generic(
        TypeIdentityKind::Interface,
        "Windows.Foundation.Collections",
        "IObservableVector`1",
        [TypeIdentity::named(
            TypeIdentityKind::Class,
            "Windows.Media.Playback",
            "MediaPlaybackItem",
        )],
    ));

    run_mypy_and_pyright_pair(
        &fixture,
        &["sdk"],
        &format!(
            r#"from sdk.windows.foundation.collections import (
    IMap_String_Object,
    IMap_String_String,
    IObservableMap_String_Object,
    IObservableMap_String_String,
    IObservableVector_MediaPlaybackItem,
    IVector_MediaPlaybackItem,
    PropertySet,
    StringMap,
)
from sdk.{obs_obj_mod} import IObservableMap_String_ObjectLike
from sdk.{obs_str_mod} import IObservableMap_String_StringLike
from sdk.{obs_vec_mod} import IObservableVector_MediaPlaybackItemLike
from sdk.windows.media.playback import MediaPlaybackItem

def accept_obs_obj_like(m: IObservableMap_String_ObjectLike) -> int:
    return m.size

def accept_obs_str_like(m: IObservableMap_String_StringLike) -> int:
    return m.size

def accept_obs_vec_like(v: IObservableVector_MediaPlaybackItemLike) -> int:
    return v.size

def check(
    obs_obj: IObservableMap_String_Object,
    obs_str: IObservableMap_String_String,
    obs_vec: IObservableVector_MediaPlaybackItem,
    props: PropertySet,
    strings: StringMap,
    item: MediaPlaybackItem,
) -> None:
    # Full IMap + MutableMapping + as_map() on IObservableMap
    map_view: IMap_String_Object = obs_obj
    _ = map_view.size
    _ = obs_obj.has_key("k")
    _ = obs_obj.insert("k", "v")
    _ = obs_obj.lookup("k")
    _ = obs_obj.as_map()
    obs_obj["k"] = True
    obs_obj.update({{"a": "b"}})
    obs_obj.remove("k")
    obs_obj.clear()

    str_map: IMap_String_String = obs_str
    _ = str_map.size
    _ = obs_str.as_map()
    obs_str["k"] = "v"

    # Full IVector + MutableSequence + as_vector() on IObservableVector
    vec_view: IVector_MediaPlaybackItem = obs_vec
    _ = vec_view.size
    _ = obs_vec.get_at(0)
    obs_vec.append(item)
    obs_vec.insert_at(0, item)
    _ = obs_vec.as_vector()

    # *Like protocol acceptance
    _ = accept_obs_obj_like(obs_obj)
    _ = accept_obs_obj_like(props)
    _ = accept_obs_str_like(obs_str)
    _ = accept_obs_str_like(strings)
    _ = accept_obs_vec_like(obs_vec)
"#
        ),
        None,
        false,
    );

    run_python_script(
        &fixture,
        r#"from collections.abc import MutableMapping
from dynwinrt import RoApartment, projected_lifetime_scope
from sdk.windows.foundation.collections import (
    IMap_String_Object,
    IObservableMap_String_Object,
    PropertySet,
    StringMap,
    IObservableMap_String_String,
)

with RoApartment(1), projected_lifetime_scope():
    ps = PropertySet()
    obs = ps.as_interface(IObservableMap_String_Object)
    assert isinstance(obs, MutableMapping)
    assert isinstance(obs, IMap_String_Object)
    events = []
    unsub = obs.subscribe_map_changed(lambda sender, args: events.append(args.key))
    obs["k1"] = "hello"
    assert obs.has_key("k1") and obs.size == 1 and len(obs) == 1
    assert obs.lookup("k1").unbox() == "hello"
    assert obs["k1"].unbox() == "hello"
    m = obs.as_map()
    assert isinstance(m, IMap_String_Object) and m["k1"].unbox() == "hello"
    obs["k2"] = True
    assert events == ["k1", "k2"]
    obs.remove("k1")
    assert len(obs) == 1
    obs.clear()
    assert len(obs) == 0
    unsub()

    sm = StringMap()
    obs_s = sm.as_interface(IObservableMap_String_String)
    obs_s["a"] = "b"
    assert obs_s.lookup("a") == "b" and obs_s.as_map()["a"] == "b"
"#,
    );
}
