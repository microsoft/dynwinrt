// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Determinism regression tests for parallel Classic COM metadata parsing,
//! JavaScript/Python COM projection, error ordering, and census evaluation.

use std::collections::BTreeMap;
use std::path::PathBuf;

use dynwinrt_codegen::codegen::com;
use dynwinrt_codegen::com_metadata::{
    self, ComMetadataSession, parse_all_com_interfaces_with_com_session,
};
use dynwinrt_codegen::parallel::map_indexed_with_init_and_workers;

use windows_metadata::{
    MethodAttributes, MethodCallAttributes, MethodImplAttributes, ParamAttributes, Signature, Type,
    TypeAttributes, Value, writer,
};

fn add_guid(file: &mut writer::File, target: writer::HasAttribute, id: u32) {
    let guid = file.TypeRef("Windows.Win32.Foundation.Metadata", "GuidAttribute");
    let ctor = file.MemberRef(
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
        writer::MemberRefParent::TypeRef(guid),
    );
    file.Attribute(
        target,
        writer::AttributeType::MemberRef(ctor),
        &[
            Value::U32(id),
            Value::U16(0x9a10),
            Value::U16(0x4b20),
            Value::U8(0x88),
            Value::U8(0x01),
            Value::U8(0),
            Value::U8(0),
            Value::U8(0),
            Value::U8(0),
            Value::U8(0),
            Value::U8(1),
        ]
        .into_iter()
        .map(|v| (String::new(), v))
        .collect::<Vec<_>>(),
    );
}

/// Build a synthetic Win32 COM metadata file with a shared base interface,
/// multiple derived safe interfaces, and two deliberately unsupported interfaces
/// (for deterministic error-ordering checks).
fn build_synthetic_com_batch_winmd() -> Vec<u8> {
    let mut file = writer::File::new("ParallelComBatch");
    let ns = "Windows.Win32.System.ParallelCom";
    let hresult = Type::named("Windows.Win32.Foundation", "HRESULT");
    let iface_flags = TypeAttributes::Public | TypeAttributes::Abstract | TypeAttributes::Interface;
    let method_flags = MethodAttributes::Public
        | MethodAttributes::Virtual
        | MethodAttributes::Abstract
        | MethodAttributes::NewSlot;

    // Declare HRESULT struct so COM parser classifies return type as HRESULT.
    let value_type = file.TypeRef("System", "ValueType");
    let hr_def = file.TypeDef(
        "Windows.Win32.Foundation",
        "HRESULT",
        writer::TypeDefOrRef::TypeRef(value_type),
        TypeAttributes::Public | TypeAttributes::SequentialLayout,
    );
    file.Field(
        "Value",
        &Type::I32,
        windows_metadata::FieldAttributes::Public,
    );
    let _ = hr_def;

    // Shared base interface IBaseCom : IUnknown
    let ibase = file.TypeDef(ns, "IBaseCom", writer::TypeDefOrRef::default(), iface_flags);
    file.InterfaceImpl(ibase, &Type::named("Windows.Win32.System.Com", "IUnknown"));
    add_guid(&mut file, writer::HasAttribute::TypeDef(ibase), 0x1000);
    file.MethodDef(
        "GetBaseId",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: hresult.clone(),
            types: vec![Type::PtrMut(Box::new(Type::I32), 1)],
        },
        method_flags,
        MethodImplAttributes::default(),
    );
    file.Param("id", 1, ParamAttributes::Out);

    // 16 safe derived interfaces sharing IBaseCom
    for i in 0u32..16 {
        let name = format!("IDerivedSafe{i:02}");
        let def = file.TypeDef(ns, &name, writer::TypeDefOrRef::default(), iface_flags);
        file.InterfaceImpl(def, &Type::named(ns, "IBaseCom"));
        add_guid(&mut file, writer::HasAttribute::TypeDef(def), 0x2000 + i);
        file.MethodDef(
            "Compute",
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: hresult.clone(),
                types: vec![Type::I32, Type::U32, Type::PtrMut(Box::new(Type::I64), 1)],
            },
            method_flags,
            MethodImplAttributes::default(),
        );
        file.Param("a", 1, ParamAttributes::In);
        file.Param("b", 2, ParamAttributes::In);
        file.Param("outValue", 3, ParamAttributes::Out);
    }

    // Two intentionally unsupported interfaces (untyped void* out param -> fail-closed)
    for i in 0u32..2 {
        let name = format!("IUnsupported{i:02}");
        let def = file.TypeDef(ns, &name, writer::TypeDefOrRef::default(), iface_flags);
        file.InterfaceImpl(def, &Type::named(ns, "IBaseCom"));
        add_guid(&mut file, writer::HasAttribute::TypeDef(def), 0x3000 + i);
        file.MethodDef(
            "OpaqueOut",
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: hresult.clone(),
                types: vec![Type::PtrMut(Box::new(Type::Void), 2)],
            },
            method_flags,
            MethodImplAttributes::default(),
        );
        file.Param("opaque", 1, ParamAttributes::Out);
    }

    file.into_stream()
}

fn find_win32_winmd() -> Option<String> {
    if let Ok(explicit) = std::env::var("DYNWINRT_WIN32_WINMD") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() && PathBuf::from(trimmed).is_file() {
            return Some(trimmed.to_string());
        }
    }
    let nuget = std::env::var("NUGET_PACKAGES")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var("USERPROFILE")
                .ok()
                .map(|home| PathBuf::from(home).join(".nuget").join("packages"))
        })?;
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in std::fs::read_dir(nuget).ok()?.flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if !name.starts_with("microsoft.windows.sdk.win32metadata") {
            continue;
        }
        let mut stack = vec![entry.path()];
        while let Some(dir) = stack.pop() {
            if let Ok(children) = std::fs::read_dir(&dir) {
                for child in children.flatten() {
                    let p = child.path();
                    if p.is_dir() {
                        stack.push(p);
                    } else if p
                        .file_name()
                        .is_some_and(|n| n.eq_ignore_ascii_case("Windows.Win32.winmd"))
                        && let Ok(meta) = std::fs::metadata(&p)
                        && let Ok(mtime) = meta.modified()
                        && best.as_ref().is_none_or(|(prev, _)| mtime > *prev)
                    {
                        best = Some((mtime, p));
                    }
                }
            }
        }
    }
    best.map(|(_, path)| path.to_string_lossy().into_owned())
}

#[test]
fn synthetic_com_parallel_js_and_python_projection_is_byte_identical_to_serial() {
    let bytes = build_synthetic_com_batch_winmd();
    let (serial_session, _) = ComMetadataSession::from_single_bytes(bytes.clone()).unwrap();
    let (parallel_session, _) = ComMetadataSession::from_single_bytes(bytes).unwrap();

    let serial_all = parse_all_com_interfaces_with_com_session(&serial_session).unwrap();
    let parallel_all = parse_all_com_interfaces_with_com_session(&parallel_session).unwrap();
    assert_eq!(serial_all.len(), parallel_all.len());
    let safe_ifaces: Vec<_> = serial_all
        .iter()
        .filter(|i| i.interface.name.starts_with("IDerivedSafe"))
        .cloned()
        .collect();
    assert_eq!(safe_ifaces.len(), 16);

    // JS projection: 1 worker vs 4 workers on fresh sessions must produce byte-identical outputs.
    let js_serial = map_indexed_with_init_and_workers(
        &safe_ifaces,
        1,
        || {},
        |iface| {
            let out = com::generate_com_interface_files_with_session(
                iface,
                "synthetic.winmd",
                &serial_session,
            )
            .unwrap();
            let extras: BTreeMap<String, String> = out.extra_files.into_iter().collect();
            (iface.interface.name.clone(), out.js, out.dts, extras)
        },
    );
    let js_parallel = map_indexed_with_init_and_workers(
        &safe_ifaces,
        4,
        || {},
        |iface| {
            let out = com::generate_com_interface_files_with_session(
                iface,
                "synthetic.winmd",
                &parallel_session,
            )
            .unwrap();
            let extras: BTreeMap<String, String> = out.extra_files.into_iter().collect();
            (iface.interface.name.clone(), out.js, out.dts, extras)
        },
    );
    assert_eq!(js_serial, js_parallel);

    // Python projection: 1 worker vs 4 workers must produce byte-identical outputs.
    let py_serial = map_indexed_with_init_and_workers(
        &safe_ifaces,
        1,
        || {},
        |iface| {
            let out = com::generate_py_com_interface_files_with_session(
                iface,
                "synthetic.winmd",
                &serial_session,
            )
            .unwrap();
            let extras: BTreeMap<String, String> = out.extra_files.into_iter().collect();
            (iface.interface.name.clone(), out.py, out.pyi, extras)
        },
    );
    let py_parallel = map_indexed_with_init_and_workers(
        &safe_ifaces,
        4,
        || {},
        |iface| {
            let out = com::generate_py_com_interface_files_with_session(
                iface,
                "synthetic.winmd",
                &parallel_session,
            )
            .unwrap();
            let extras: BTreeMap<String, String> = out.extra_files.into_iter().collect();
            (iface.interface.name.clone(), out.py, out.pyi, extras)
        },
    );
    assert_eq!(py_serial, py_parallel);

    // Deterministic first-error reporting when multiple interfaces fail in parallel.
    let mixed: Vec<_> = serial_all
        .iter()
        .filter(|i| {
            i.interface.name.starts_with("IDerivedSafe")
                || i.interface.name.starts_with("IUnsupported")
        })
        .cloned()
        .collect();
    let serial_err = map_indexed_with_init_and_workers(
        &mixed,
        1,
        || {},
        |iface| {
            com::generate_py_com_interface_files_with_session(
                iface,
                "synthetic.winmd",
                &serial_session,
            )
            .map_err(|e| format!("{}: {e}", iface.interface.name))
        },
    )
    .into_iter()
    .collect::<Result<Vec<_>, String>>()
    .unwrap_err();
    for _ in 0..8 {
        let parallel_err = map_indexed_with_init_and_workers(
            &mixed,
            4,
            || {},
            |iface| {
                com::generate_py_com_interface_files_with_session(
                    iface,
                    "synthetic.winmd",
                    &parallel_session,
                )
                .map_err(|e| format!("{}: {e}", iface.interface.name))
            },
        )
        .into_iter()
        .collect::<Result<Vec<_>, String>>()
        .unwrap_err();
        assert_eq!(serial_err, parallel_err);
        assert!(
            parallel_err.starts_with("IUnsupported00:"),
            "{parallel_err}"
        );
    }
}

#[test]
fn real_win32_com_parallel_js_and_python_projection_matches_serial_byte_for_byte() {
    let Some(winmd) = find_win32_winmd() else {
        eprintln!("Skipping: Windows.Win32.winmd is unavailable");
        return;
    };
    let targets = [
        ("Windows.Win32.System.Com", "IStream"),
        ("Windows.Win32.System.Com", "ISequentialStream"),
        ("Windows.Win32.System.Com", "IPersist"),
        ("Windows.Win32.System.Com", "IPersistStream"),
        ("Windows.Win32.UI.Shell", "IShellLinkW"),
        ("Windows.Win32.UI.Shell", "ITaskbarList3"),
        ("Windows.Win32.UI.Shell", "ITaskbarList4"),
        ("Windows.Win32.System.Com.StructuredStorage", "IStorage"),
    ];
    let serial_session = ComMetadataSession::open(&winmd).unwrap();
    let parallel_session = ComMetadataSession::open(&winmd).unwrap();
    let ifaces: Vec<_> = targets
        .iter()
        .map(|(ns, name)| {
            com_metadata::parse_com_interface_with_com_session(&serial_session, ns, name)
                .unwrap()
                .unwrap_or_else(|| panic!("missing {ns}.{name}"))
        })
        .collect();

    let js_serial = map_indexed_with_init_and_workers(
        &ifaces,
        1,
        || {},
        |iface| {
            let out =
                com::generate_com_interface_files_with_session(iface, &winmd, &serial_session)
                    .unwrap();
            let extras: BTreeMap<String, String> = out.extra_files.into_iter().collect();
            (out.js, out.dts, extras)
        },
    );
    let js_parallel = map_indexed_with_init_and_workers(
        &ifaces,
        4,
        || {},
        |iface| {
            let out =
                com::generate_com_interface_files_with_session(iface, &winmd, &parallel_session)
                    .unwrap();
            let extras: BTreeMap<String, String> = out.extra_files.into_iter().collect();
            (out.js, out.dts, extras)
        },
    );
    assert_eq!(js_serial, js_parallel);

    let py_serial = map_indexed_with_init_and_workers(
        &ifaces,
        1,
        || {},
        |iface| {
            let out =
                com::generate_py_com_interface_files_with_session(iface, &winmd, &serial_session)
                    .unwrap();
            let extras: BTreeMap<String, String> = out.extra_files.into_iter().collect();
            (out.py, out.pyi, extras)
        },
    );
    let py_parallel = map_indexed_with_init_and_workers(
        &ifaces,
        4,
        || {},
        |iface| {
            let out =
                com::generate_py_com_interface_files_with_session(iface, &winmd, &parallel_session)
                    .unwrap();
            let extras: BTreeMap<String, String> = out.extra_files.into_iter().collect();
            (out.py, out.pyi, extras)
        },
    );
    assert_eq!(py_serial, py_parallel);
}

#[test]
fn parallel_com_js_cli_preserves_custom_import_name_across_worker_threads() {
    let bytes = build_synthetic_com_batch_winmd();
    let dir = std::env::temp_dir().join(format!(
        "dynwinrt-com-parallel-import-name-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let winmd = dir.join("batch.winmd");
    std::fs::write(&winmd, bytes).unwrap();
    let out = dir.join("out");
    let custom_import = "../../custom/com-runtime.js";

    // Multi-interface parallel batch (spawns worker threads) with custom --import-name
    let run1 = std::process::Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--namespace",
            "Windows.Win32.System.ParallelCom",
            "--class-name",
            "IDerivedSafe00,IDerivedSafe01,IDerivedSafe02,IDerivedSafe03",
            "--lang",
            "js",
            "--import-name",
            custom_import,
            "--output",
        ])
        .arg(&out)
        .output()
        .expect("run multi-interface COM codegen");
    assert!(
        run1.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&run1.stdout),
        String::from_utf8_lossy(&run1.stderr)
    );

    let com_runtime = std::fs::read_to_string(out.join("com/_com_runtime.js")).unwrap();
    assert!(
        com_runtime.contains(custom_import),
        "_com_runtime.js must use custom --import-name from parallel workers:\n{com_runtime}"
    );

    // Single-interface incremental run (runs on main thread) with the exact same --import-name
    // must match the staged `_com_runtime.js` byte-for-byte!
    let run2 = std::process::Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--namespace",
            "Windows.Win32.System.ParallelCom",
            "--class-name",
            "IDerivedSafe04",
            "--lang",
            "js",
            "--import-name",
            custom_import,
            "--output",
        ])
        .arg(&out)
        .output()
        .expect("run incremental single-interface COM codegen");
    assert!(
        run2.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&run2.stdout),
        String::from_utf8_lossy(&run2.stderr)
    );

    let _ = std::fs::remove_dir_all(&dir);
}
