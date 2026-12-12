// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::common;

use std::collections::HashSet;

use dynwinrt_codegen::meta::{ClassMeta, InterfaceMeta};

fn imemory_buffer() -> InterfaceMeta {
    InterfaceMeta {
        name: "IMemoryBuffer".into(),
        namespace: "Windows.Foundation".into(),
        iid: "fbc4dd2a-245b-11e4-af98-689423260cf8".into(),
        ..Default::default()
    }
}

fn imemory_buffer_reference() -> InterfaceMeta {
    InterfaceMeta {
        name: "IMemoryBufferReference".into(),
        namespace: "Windows.Foundation".into(),
        iid: "fbc4dd29-245b-11e4-af98-689423260cf8".into(),
        ..Default::default()
    }
}

fn memory_buffer_class() -> ClassMeta {
    ClassMeta {
        name: "MemoryBuffer".into(),
        namespace: "Windows.Foundation".into(),
        full_name: "Windows.Foundation.MemoryBuffer".into(),
        default_interface: Some(imemory_buffer()),
        ..Default::default()
    }
}

fn bitmap_buffer_class() -> ClassMeta {
    ClassMeta {
        name: "BitmapBuffer".into(),
        namespace: "Windows.Graphics.Imaging".into(),
        full_name: "Windows.Graphics.Imaging.BitmapBuffer".into(),
        default_interface: Some(InterfaceMeta {
            name: "IBitmapBuffer".into(),
            namespace: "Windows.Graphics.Imaging".into(),
            iid: "a53e04c4-399c-438c-b28f-a63a6b83d1a1".into(),
            ..Default::default()
        }),
        required_interfaces: vec![imemory_buffer()],
        ..Default::default()
    }
}

#[test]
fn python_projects_memory_buffer_interfaces_and_classes_with_buffer_protocol() {
    let known = HashSet::from([
        "MemoryBuffer".into(),
        "IMemoryBuffer".into(),
        "IMemoryBufferReference".into(),
        "BitmapBuffer".into(),
    ]);

    // 1. Windows.Foundation.MemoryBuffer (default interface = IMemoryBuffer)
    let mem_class = memory_buffer_class();
    let implementation =
        common::generate_class(&mem_class, &known, &HashSet::new(), &HashSet::new());
    let stub = common::generate_class_stub(&mem_class, &known, &HashSet::new(), &HashSet::new());
    assert!(implementation.contains("from dynwinrt.dynwinrt import _DynWinRTBufferBase"));
    assert!(implementation.contains("class MemoryBuffer(_DynWinRTBufferBase, _ProjectedBase):"));
    assert!(!implementation.contains("def from_bytes"));
    assert!(!implementation.contains("def to_bytes"));
    assert!(stub.contains("def __buffer__(self, flags: int, /) -> memoryview: ..."));
    assert!(stub.contains("def __release_buffer__(self, buffer: memoryview, /) -> None: ..."));
    assert!(!stub.contains("def from_bytes"));
    assert!(!stub.contains("def to_bytes"));

    // 2. Runtime class implementing IMemoryBuffer via required_interfaces (e.g., BitmapBuffer)
    let bitmap_class = bitmap_buffer_class();
    let implementation =
        common::generate_class(&bitmap_class, &known, &HashSet::new(), &HashSet::new());
    let stub = common::generate_class_stub(&bitmap_class, &known, &HashSet::new(), &HashSet::new());
    assert!(implementation.contains("from dynwinrt.dynwinrt import _DynWinRTBufferBase"));
    assert!(implementation.contains("class BitmapBuffer(_DynWinRTBufferBase, _RuntimeClassBase):"));
    assert!(stub.contains("def __buffer__(self, flags: int, /) -> memoryview: ..."));
    assert!(stub.contains("def __release_buffer__(self, buffer: memoryview, /) -> None: ..."));

    // 3. Standalone IMemoryBuffer and IMemoryBufferReference interfaces
    for iface in [imemory_buffer(), imemory_buffer_reference()] {
        let implementation = common::generate_interface(&iface, &known, &HashSet::new());
        let stub = common::generate_interface_stub(&iface, &known, &HashSet::new());
        assert!(implementation.contains("from dynwinrt.dynwinrt import _DynWinRTBufferBase"));
        assert!(implementation.contains(&format!(
            "class {}(_DynWinRTBufferBase, _ImplementableInterfaceBase):",
            iface.name
        )));
        assert!(!implementation.contains("def from_bytes"));
        assert!(!implementation.contains("def to_bytes"));
        assert!(stub.contains("def __buffer__(self, flags: int, /) -> memoryview: ..."));
        assert!(stub.contains("def __release_buffer__(self, buffer: memoryview, /) -> None: ..."));
        assert!(!stub.contains("def from_bytes"));
        assert!(!stub.contains("def to_bytes"));
    }
}

#[test]
fn lookalike_memory_buffer_interfaces_and_classes_do_not_receive_buffer_protocol() {
    let mut wrong_ns = imemory_buffer();
    wrong_ns.namespace = "Contoso".into();
    let mut wrong_iid = imemory_buffer_reference();
    wrong_iid.iid = "11111111-2222-3333-4444-555555555555".into();

    for iface in [wrong_ns.clone(), wrong_iid] {
        let known = HashSet::from([iface.name.clone()]);
        let implementation = common::generate_interface(&iface, &known, &HashSet::new());
        let stub = common::generate_interface_stub(&iface, &known, &HashSet::new());
        assert!(!implementation.contains("_DynWinRTBufferBase"));
        assert!(!stub.contains("def __buffer__"));
    }

    let lookalike_class = ClassMeta {
        name: "FakeMemoryBuffer".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.FakeMemoryBuffer".into(),
        default_interface: Some(wrong_ns),
        ..Default::default()
    };
    let known = HashSet::from(["FakeMemoryBuffer".into()]);
    let implementation =
        common::generate_class(&lookalike_class, &known, &HashSet::new(), &HashSet::new());
    let stub =
        common::generate_class_stub(&lookalike_class, &known, &HashSet::new(), &HashSet::new());
    assert!(!implementation.contains("_DynWinRTBufferBase"));
    assert!(!stub.contains("def __buffer__"));
}

#[test]
fn memory_buffer_and_dynwinrt_array_buffer_stubs_pass_mypy_strict_and_pyright() {
    let Some(winmd) = common::resolve_windows_winmd() else {
        return;
    };
    let mypy_python = common::resolve_mypy();
    let pyright = common::resolve_pyright();
    if mypy_python.is_none() && pyright.is_none() {
        return;
    }

    let root =
        std::env::temp_dir().join(format!("dynwinrt-membuf-typecheck-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let pkg = root.join("membuf_pkg");

    let codegen_out = std::process::Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--namespace",
            "Windows.Foundation",
            "--class-name",
            "MemoryBuffer,IMemoryBuffer",
            "--lang",
            "py",
            "--output",
        ])
        .arg(&pkg)
        .output()
        .unwrap();
    assert!(
        codegen_out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&codegen_out.stdout),
        String::from_utf8_lossy(&codegen_out.stderr)
    );

    let consumer = root.join("consumer.py");
    std::fs::write(
        &consumer,
        r#"from dynwinrt import DynWinRTArray, DynWinRTType
from membuf_pkg.windows.foundation import IMemoryBuffer, IMemoryBufferReference, MemoryBuffer


def check_positive() -> None:
    mem: MemoryBuffer = MemoryBuffer(32)
    iface: IMemoryBuffer = mem.as_interface(IMemoryBuffer)
    ref: IMemoryBufferReference = mem.create_reference()
    with memoryview(mem) as mv_mem, memoryview(iface) as mv_iface, memoryview(ref) as mv_ref:
        arr: DynWinRTArray = DynWinRTArray.from_buffer(mv_mem, DynWinRTType.u8_type())
        with memoryview(arr) as mv_arr:
            _ = (len(mv_mem), len(mv_iface), len(mv_ref), len(mv_arr))
"#,
    )
    .unwrap();

    let consumer_neg = root.join("consumer_neg.py");
    std::fs::write(
        &consumer_neg,
        r#"from dynwinrt import DynWinRTArray, DynWinRTType


def check_negative() -> None:
    DynWinRTArray.from_buffer(123, DynWinRTType.u8_type())
"#,
    )
    .unwrap();

    if let Some(python) = mypy_python {
        let mypy_path = common::python_fixture_mypy_path(&root, true);
        let out = std::process::Command::new(&python)
            .args([
                "-m",
                "mypy",
                "--strict",
                "--follow-imports",
                "silent",
                "--no-incremental",
                "--show-error-codes",
                "--cache-dir",
            ])
            .arg(root.join(".mypy_cache"))
            .arg(common::python_fixture_package(&pkg))
            .arg(&consumer)
            .env("MYPYPATH", &mypy_path)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "mypy --strict failed:\n{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );

        let neg = std::process::Command::new(&python)
            .args([
                "-m",
                "mypy",
                "--strict",
                "--follow-imports",
                "silent",
                "--no-incremental",
                "--show-error-codes",
                "--cache-dir",
            ])
            .arg(root.join(".mypy_cache"))
            .arg(&consumer_neg)
            .env("MYPYPATH", &mypy_path)
            .output()
            .unwrap();
        let neg_out = format!(
            "{}\n{}",
            String::from_utf8_lossy(&neg.stdout),
            String::from_utf8_lossy(&neg.stderr)
        );
        assert!(
            !neg.status.success() && neg_out.contains("[arg-type]"),
            "mypy --strict must reject non-buffer argument to from_buffer:\n{neg_out}"
        );
    }

    if let Some(pyright_bin) = pyright {
        common::python_fixture_pyright_config_with_runtime(&root, true);
        let out = std::process::Command::new(&pyright_bin)
            .arg("--project")
            .arg(root.join("pyrightconfig.json"))
            .arg(&consumer)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "pyright failed:\n{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );

        let neg = std::process::Command::new(&pyright_bin)
            .arg("--project")
            .arg(root.join("pyrightconfig.json"))
            .arg(&consumer_neg)
            .output()
            .unwrap();
        let neg_out = format!(
            "{}\n{}",
            String::from_utf8_lossy(&neg.stdout),
            String::from_utf8_lossy(&neg.stderr)
        );
        assert!(
            !neg.status.success(),
            "pyright must reject non-buffer argument to from_buffer:\n{neg_out}"
        );
    }

    let _ = std::fs::remove_dir_all(&root);
}
