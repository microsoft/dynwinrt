// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! End-to-end CLI tests verifying that malformed `GuidAttribute` and
//! `DefaultAttribute` metadata fail closed with a clean error exit (`!= 0`,
//! `!= 101`, no Rust panic) and a contextual diagnostic naming the offending type.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use windows_metadata::{MethodCallAttributes, Signature, Type, TypeAttributes, Value, writer};

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "{prefix}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_malformed_winmd(path: &Path) {
    let mut file = writer::File::new("MalformedCliMetadata.winmd");
    let object = file.TypeRef("System", "Object");
    let value_type = file.TypeRef("System", "ValueType");
    let winrt_guid = file.TypeRef("Windows.Foundation.Metadata", "GuidAttribute");
    let com_guid = file.TypeRef("Windows.Win32.Foundation.Metadata", "GuidAttribute");
    let default_attr = file.TypeRef("Windows.Foundation.Metadata", "DefaultAttribute");

    let valid_sig = Signature {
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
    };
    let one_arg_sig = Signature {
        flags: MethodCallAttributes::HASTHIS,
        return_type: Type::Void,
        types: vec![Type::U32],
    };
    let ten_arg_sig = Signature {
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
        ],
    };

    let winrt_valid_ctor = file.MemberRef(
        ".ctor",
        &valid_sig,
        writer::MemberRefParent::TypeRef(winrt_guid),
    );
    let winrt_one_arg_ctor = file.MemberRef(
        ".ctor",
        &one_arg_sig,
        writer::MemberRefParent::TypeRef(winrt_guid),
    );
    let winrt_ten_arg_ctor = file.MemberRef(
        ".ctor",
        &ten_arg_sig,
        writer::MemberRefParent::TypeRef(winrt_guid),
    );
    let com_valid_ctor = file.MemberRef(
        ".ctor",
        &valid_sig,
        writer::MemberRefParent::TypeRef(com_guid),
    );
    let com_one_arg_ctor = file.MemberRef(
        ".ctor",
        &one_arg_sig,
        writer::MemberRefParent::TypeRef(com_guid),
    );
    let default_ctor = file.MemberRef(
        ".ctor",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::Void,
            types: vec![],
        },
        writer::MemberRefParent::TypeRef(default_attr),
    );

    let valid_guid = |id: u32| -> Vec<(String, Value)> {
        vec![
            (String::new(), Value::U32(id)),
            (String::new(), Value::U16(0x1000)),
            (String::new(), Value::U16(0x2000)),
            (String::new(), Value::U8(1)),
            (String::new(), Value::U8(2)),
            (String::new(), Value::U8(3)),
            (String::new(), Value::U8(4)),
            (String::new(), Value::U8(5)),
            (String::new(), Value::U8(6)),
            (String::new(), Value::U8(7)),
            (String::new(), Value::U8(8)),
        ]
    };

    let iface_flags = TypeAttributes::Public
        | TypeAttributes::Abstract
        | TypeAttributes::Interface
        | TypeAttributes::WindowsRuntime;
    let class_flags =
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime;

    // 1. WinRT interface with malformed 1-arg GuidAttribute
    let one_arg_iface = file.TypeDef(
        "Tests.CliFail",
        "IOneArgGuid",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    file.Attribute(
        writer::HasAttribute::TypeDef(one_arg_iface),
        writer::AttributeType::MemberRef(winrt_one_arg_ctor),
        &[(String::new(), Value::U32(0x1234))],
    );

    // 2. WinRT interface with 10 positional + 1 named U8 GuidAttribute
    let named_arg_iface = file.TypeDef(
        "Tests.CliFail",
        "INamedArgGuid",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    file.Attribute(
        writer::HasAttribute::TypeDef(named_arg_iface),
        writer::AttributeType::MemberRef(winrt_ten_arg_ctor),
        &[
            (String::new(), Value::U32(0x1234)),
            (String::new(), Value::U16(1)),
            (String::new(), Value::U16(2)),
            (String::new(), Value::U8(3)),
            (String::new(), Value::U8(4)),
            (String::new(), Value::U8(5)),
            (String::new(), Value::U8(6)),
            (String::new(), Value::U8(7)),
            (String::new(), Value::U8(8)),
            (String::new(), Value::U8(9)),
            ("Extra".to_string(), Value::U8(10)),
        ],
    );

    // 3. Valid WinRT interfaces for conflicting DefaultAttribute test
    for (name, id) in [("IFirst", 0xaaaa_0001u32), ("ISecond", 0xbbbb_0002u32)] {
        let iface = file.TypeDef(
            "Tests.CliFail",
            name,
            writer::TypeDefOrRef::default(),
            iface_flags,
        );
        file.Attribute(
            writer::HasAttribute::TypeDef(iface),
            writer::AttributeType::MemberRef(winrt_valid_ctor),
            &valid_guid(id),
        );
    }

    let conflicting_class = file.TypeDef(
        "Tests.CliFail",
        "ConflictingDefaultClass",
        writer::TypeDefOrRef::TypeRef(object),
        class_flags,
    );
    for target in ["IFirst", "ISecond"] {
        let impl_row = file.InterfaceImpl(conflicting_class, &Type::named("Tests.CliFail", target));
        file.Attribute(
            writer::HasAttribute::InterfaceImpl(impl_row),
            writer::AttributeType::MemberRef(default_ctor),
            &[],
        );
    }

    // 4. WinRT runtime class with [Default] targeting an existing unattributed interface
    let _no_guid_iface = file.TypeDef(
        "Tests.CliFail",
        "INoGuidDefault",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    let unattributed_default_class = file.TypeDef(
        "Tests.CliFail",
        "UnattributedDefaultClass",
        writer::TypeDefOrRef::TypeRef(object),
        class_flags,
    );
    let impl_row = file.InterfaceImpl(
        unattributed_default_class,
        &Type::named("Tests.CliFail", "INoGuidDefault"),
    );
    file.Attribute(
        writer::HasAttribute::InterfaceImpl(impl_row),
        writer::AttributeType::MemberRef(default_ctor),
        &[],
    );
    let _derived_from_unattributed = file.TypeDef(
        "Tests.CliFail",
        "DerivedFromUnattributedParentClass",
        writer::TypeDefOrRef::TypeDef(unattributed_default_class),
        class_flags,
    );

    // 4b. WinRT runtime classes with [Default] IAsyncOperation<IMissing> and IVector<IMissing>
    let async_op_iface = file.TypeDef(
        "Windows.Foundation",
        "IAsyncOperation`1",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    file.GenericParam(
        "TResult",
        writer::TypeOrMethodDef::TypeDef(async_op_iface),
        0,
        Default::default(),
    );
    file.Attribute(
        writer::HasAttribute::TypeDef(async_op_iface),
        writer::AttributeType::MemberRef(winrt_valid_ctor),
        &valid_guid(0x9fc2_b0bb),
    );
    let vector_iface = file.TypeDef(
        "Windows.Foundation.Collections",
        "IVector`1",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    file.GenericParam(
        "T",
        writer::TypeOrMethodDef::TypeDef(vector_iface),
        0,
        Default::default(),
    );
    file.Attribute(
        writer::HasAttribute::TypeDef(vector_iface),
        writer::AttributeType::MemberRef(winrt_valid_ctor),
        &valid_guid(0x9133_37e9),
    );

    let broken_async_class = file.TypeDef(
        "Tests.CliFail",
        "BrokenAsyncDefaultClass",
        writer::TypeDefOrRef::TypeRef(object),
        class_flags,
    );
    let broken_async_impl = file.InterfaceImpl(
        broken_async_class,
        &Type::Name(windows_metadata::TypeName {
            namespace: "Windows.Foundation".into(),
            name: "IAsyncOperation`1".into(),
            generics: vec![Type::named("Tests.CliFail", "IMissingGenericArg")],
        }),
    );
    file.Attribute(
        writer::HasAttribute::InterfaceImpl(broken_async_impl),
        writer::AttributeType::MemberRef(default_ctor),
        &[],
    );

    let broken_vector_class = file.TypeDef(
        "Tests.CliFail",
        "BrokenVectorDefaultClass",
        writer::TypeDefOrRef::TypeRef(object),
        class_flags,
    );
    let broken_vector_impl = file.InterfaceImpl(
        broken_vector_class,
        &Type::Name(windows_metadata::TypeName {
            namespace: "Windows.Foundation.Collections".into(),
            name: "IVector`1".into(),
            generics: vec![Type::named("Tests.CliFail", "IMissingGenericArg")],
        }),
    );
    file.Attribute(
        writer::HasAttribute::InterfaceImpl(broken_vector_impl),
        writer::AttributeType::MemberRef(default_ctor),
        &[],
    );

    // 5. Classic COM coclass whose associated interface has a malformed 1-arg GuidAttribute
    let _iunknown = file.TypeDef(
        "Windows.Win32.System.Com",
        "IUnknown",
        writer::TypeDefOrRef::default(),
        TypeAttributes::Public | TypeAttributes::Abstract | TypeAttributes::Interface,
    );
    let bad_com_iface = file.TypeDef(
        "Tests.CliFail",
        "IBadComWidget",
        writer::TypeDefOrRef::default(),
        TypeAttributes::Public | TypeAttributes::Abstract | TypeAttributes::Interface,
    );
    file.InterfaceImpl(
        bad_com_iface,
        &Type::named("Windows.Win32.System.Com", "IUnknown"),
    );
    file.Attribute(
        writer::HasAttribute::TypeDef(bad_com_iface),
        writer::AttributeType::MemberRef(com_one_arg_ctor),
        &[(String::new(), Value::U32(0x5555))],
    );
    let bad_com_coclass = file.TypeDef(
        "Tests.CliFail",
        "BadComWidget",
        writer::TypeDefOrRef::TypeRef(value_type),
        TypeAttributes::Public | TypeAttributes::Sealed,
    );
    file.Attribute(
        writer::HasAttribute::TypeDef(bad_com_coclass),
        writer::AttributeType::MemberRef(com_valid_ctor),
        &valid_guid(0xcccc_0003),
    );

    fs::write(path, file.into_stream()).unwrap();
}

#[test]
fn malformed_metadata_cli_fails_closed_without_panicking() {
    let temp = TempDir::new("dynwinrt-cli-malformed-metadata");
    let winmd = temp.0.join("malformed.winmd");
    write_malformed_winmd(&winmd);

    let cases: &[(&str, &str, bool, &[&str])] = &[
        (
            "IOneArgGuid",
            "js",
            false,
            &["Tests.CliFail.IOneArgGuid", "malformed GuidAttribute"],
        ),
        (
            "IOneArgGuid",
            "py",
            false,
            &["Tests.CliFail.IOneArgGuid", "malformed GuidAttribute"],
        ),
        (
            "INamedArgGuid",
            "py",
            false,
            &[
                "Tests.CliFail.INamedArgGuid",
                "malformed GuidAttribute",
                "11 positional arguments",
            ],
        ),
        (
            "ConflictingDefaultClass",
            "js",
            false,
            &[
                "Tests.CliFail.ConflictingDefaultClass",
                "conflicting DefaultAttribute",
                "Tests.CliFail.IFirst",
                "Tests.CliFail.ISecond",
            ],
        ),
        (
            "ConflictingDefaultClass",
            "py",
            false,
            &[
                "Tests.CliFail.ConflictingDefaultClass",
                "conflicting DefaultAttribute",
            ],
        ),
        (
            "UnattributedDefaultClass",
            "py",
            true,
            &[
                "Tests.CliFail.UnattributedDefaultClass",
                "Tests.CliFail.INoGuidDefault",
                "missing GuidAttribute",
            ],
        ),
        (
            "DerivedFromUnattributedParentClass",
            "py",
            true,
            &[
                "Tests.CliFail.UnattributedDefaultClass",
                "Tests.CliFail.INoGuidDefault",
                "missing GuidAttribute",
            ],
        ),
        (
            "DerivedFromUnattributedParentClass",
            "js",
            true,
            &[
                "Tests.CliFail.UnattributedDefaultClass",
                "Tests.CliFail.INoGuidDefault",
                "missing GuidAttribute",
            ],
        ),
        (
            "BrokenAsyncDefaultClass",
            "py",
            true,
            &[
                "Tests.CliFail.BrokenAsyncDefaultClass",
                "unresolved generic argument",
            ],
        ),
        (
            "BrokenVectorDefaultClass",
            "js",
            true,
            &[
                "Tests.CliFail.BrokenVectorDefaultClass",
                "unresolved generic argument",
            ],
        ),
        (
            "BadComWidget",
            "js",
            false,
            &["Tests.CliFail.IBadComWidget", "malformed GuidAttribute"],
        ),
    ];

    for (index, &(target, lang, dry_run, expected_snippets)) in cases.iter().enumerate() {
        let out_dir = temp.0.join(format!("out-{index}-{target}-{lang}"));
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"));
        cmd.args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--namespace",
            "Tests.CliFail",
            "--class-name",
            target,
            "--lang",
            lang,
            "--output",
        ])
        .arg(&out_dir);
        if dry_run {
            cmd.arg("--dry-run");
        }
        let output = cmd.output().expect("invoke dynwinrt-codegen");
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            output.status.code(),
            Some(1),
            "case {target} ({lang}, dry_run={dry_run}) expected exit code 1:\n{combined}"
        );
        assert!(
            !combined.contains("panicked at"),
            "case {target} ({lang}) emitted a Rust panic:\n{combined}"
        );
        for snippet in expected_snippets {
            assert!(
                combined.contains(snippet),
                "case {target} ({lang}) missing expected diagnostic `{snippet}`:\n{combined}"
            );
        }
    }
}

fn build_valid_single_guid_winmd() -> Vec<u8> {
    let mut file = writer::File::new("CorruptBlobCli.winmd");
    let winrt_guid = file.TypeRef("Windows.Foundation.Metadata", "GuidAttribute");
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
        writer::MemberRefParent::TypeRef(winrt_guid),
    );
    let iface = file.TypeDef(
        "Tests.CorruptCli",
        "ICorruptTarget",
        writer::TypeDefOrRef::default(),
        TypeAttributes::Public
            | TypeAttributes::Abstract
            | TypeAttributes::Interface
            | TypeAttributes::WindowsRuntime,
    );
    file.Attribute(
        writer::HasAttribute::TypeDef(iface),
        writer::AttributeType::MemberRef(ctor),
        &[
            (String::new(), Value::U32(0xdead_beef)),
            (String::new(), Value::U16(0x1111)),
            (String::new(), Value::U16(0x2222)),
            (String::new(), Value::U8(0x33)),
            (String::new(), Value::U8(0x44)),
            (String::new(), Value::U8(0x55)),
            (String::new(), Value::U8(0x66)),
            (String::new(), Value::U8(0x77)),
            (String::new(), Value::U8(0x88)),
            (String::new(), Value::U8(0x99)),
            (String::new(), Value::U8(0xaa)),
        ],
    );
    file.into_stream()
}

fn patch_custom_attribute_value_blob_index(bytes: &mut [u8], new_index: u16) {
    // Locate BSJB metadata root and find #~ and #Blob stream offsets.
    let bsjb = bytes
        .windows(4)
        .position(|w| w == b"BSJB")
        .expect("locate BSJB header");
    let version_len = u32::from_le_bytes(bytes[bsjb + 12..bsjb + 16].try_into().unwrap()) as usize;
    let stream_count = u16::from_le_bytes(
        bytes[bsjb + 18 + version_len..bsjb + 20 + version_len]
            .try_into()
            .unwrap(),
    ) as usize;
    let mut cursor = bsjb + 20 + version_len;
    let mut tables_off = 0usize;
    let mut tables_len = 0usize;
    let mut blob_off = 0usize;
    for _ in 0..stream_count {
        let off = u32::from_le_bytes(bytes[cursor..cursor + 4].try_into().unwrap()) as usize;
        let len = u32::from_le_bytes(bytes[cursor + 4..cursor + 8].try_into().unwrap()) as usize;
        let name_start = cursor + 8;
        let nul = bytes[name_start..].iter().position(|&b| b == 0).unwrap();
        let name = &bytes[name_start..name_start + nul];
        if name == b"#~" {
            tables_off = bsjb + off;
            tables_len = len;
        } else if name == b"#Blob" {
            blob_off = bsjb + off;
        }
        let aligned = (nul + 4) & !3;
        cursor = name_start + aligned;
    }
    assert!(tables_off > 0 && blob_off > 0);
    let val_pattern: [u8; 21] = [
        0x14, 0x01, 0x00, 0xef, 0xbe, 0xad, 0xde, 0x11, 0x11, 0x22, 0x22, 0x33, 0x44, 0x55, 0x66,
        0x77, 0x88, 0x99, 0xaa, 0x00, 0x00,
    ];
    let val_abs = bytes
        .windows(val_pattern.len())
        .position(|w| w == val_pattern)
        .expect("locate GuidAttribute value blob");
    let old_idx = u16::try_from(val_abs - blob_off)
        .expect("2-byte #Blob index")
        .to_le_bytes();
    // In this minimal WinMD, the CustomAttribute row is at the end of #~ and ends with `old_idx`.
    let tables = &mut bytes[tables_off..tables_off + tables_len];
    let patch_pos = tables
        .windows(2)
        .rposition(|w| w == old_idx)
        .expect("locate CustomAttribute.Value #Blob index in #~");
    tables[patch_pos..patch_pos + 2].copy_from_slice(&new_index.to_le_bytes());
}

#[test]
fn corrupt_guid_ctor_and_blob_metadata_cli_fails_closed_with_exit_1() {
    let temp = TempDir::new("dynwinrt-cli-corrupt-blobs");
    let base = build_valid_single_guid_winmd();

    // 1. Truncated ctor signature claiming 12 params with only 11 param bytes.
    let sig_pattern: [u8; 15] = [
        0x0E, 0x20, 0x0B, 0x01, 0x09, 0x07, 0x07, 0x05, 0x05, 0x05, 0x05, 0x05, 0x05, 0x05, 0x05,
    ];
    let sig_pos = base
        .windows(sig_pattern.len())
        .position(|w| w == sig_pattern)
        .expect("locate GuidAttribute ctor signature");
    let mut truncated_ctor = base.clone();
    truncated_ctor[sig_pos + 2] = 0x0C;

    // 2. Reserved #Blob compressed-length prefix (0xE0) on GuidAttribute value blob.
    let val_pattern: [u8; 21] = [
        0x14, 0x01, 0x00, 0xef, 0xbe, 0xad, 0xde, 0x11, 0x11, 0x22, 0x22, 0x33, 0x44, 0x55, 0x66,
        0x77, 0x88, 0x99, 0xaa, 0x00, 0x00,
    ];
    let val_pos = base
        .windows(val_pattern.len())
        .position(|w| w == val_pattern)
        .expect("locate GuidAttribute value blob");
    let mut reserved_blob_len = base.clone();
    reserved_blob_len[val_pos] = 0xE0;

    // 3. Out-of-bounds #Blob offset (0xFFFF) on CustomAttribute.Value.
    let mut oob_blob_offset = base;
    patch_custom_attribute_value_blob_index(&mut oob_blob_offset, 0xFFFF);

    let fixtures: &[(&str, &[u8], &[&str])] = &[
        (
            "truncated-ctor.winmd",
            &truncated_ctor,
            &[
                "Tests.CorruptCli.ICorruptTarget",
                "malformed GuidAttribute",
                "expected 11 positional arguments, found 12",
            ],
        ),
        (
            "reserved-blob-len.winmd",
            &reserved_blob_len,
            &["#Blob", "compressed length prefix"],
        ),
        (
            "oob-blob-offset.winmd",
            &oob_blob_offset,
            &["#Blob", "out of bounds"],
        ),
    ];

    for (name, bytes, expected_snippets) in fixtures {
        let fixture_dir = temp.0.join(name.trim_end_matches(".winmd"));
        fs::create_dir_all(&fixture_dir).unwrap();
        let winmd_path = fixture_dir.join(name);
        fs::write(&winmd_path, bytes).unwrap();
        for lang in ["js", "py"] {
            let out_dir = temp.0.join(format!("out-{name}-{lang}"));
            let output = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
                .args([
                    "generate",
                    "--winmd",
                    winmd_path.to_str().unwrap(),
                    "--namespace",
                    "Tests.CorruptCli",
                    "--class-name",
                    "ICorruptTarget",
                    "--lang",
                    lang,
                    "--output",
                ])
                .arg(&out_dir)
                .output()
                .expect("invoke dynwinrt-codegen");
            let combined = format!(
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(
                output.status.code(),
                Some(1),
                "corrupt fixture {name} ({lang}) expected exit code 1:\n{combined}"
            );
            assert!(
                !combined.contains("panicked at"),
                "corrupt fixture {name} ({lang}) panicked:\n{combined}"
            );
            for snippet in *expected_snippets {
                assert!(
                    combined.contains(snippet),
                    "corrupt fixture {name} ({lang}) missing `{snippet}`:\n{combined}"
                );
            }
        }
    }
}

fn build_valid_generic_default_winmd() -> Vec<u8> {
    let mut file = writer::File::new("CorruptInterfaceImplCli.winmd");
    let object = file.TypeRef("System", "Object");
    let default_attr = file.TypeRef("Windows.Foundation.Metadata", "DefaultAttribute");
    let default_ctor = file.MemberRef(
        ".ctor",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::Void,
            types: vec![],
        },
        writer::MemberRefParent::TypeRef(default_attr),
    );
    let class = file.TypeDef(
        "Tests.CorruptDefault",
        "CorruptDefaultClass",
        writer::TypeDefOrRef::TypeRef(object),
        TypeAttributes::Public | TypeAttributes::WindowsRuntime,
    );
    let impl_row = file.InterfaceImpl(
        class,
        &Type::Name(windows_metadata::TypeName {
            namespace: "Windows.Foundation.Collections".into(),
            name: "IVector`1".into(),
            generics: vec![Type::named("Tests.CorruptDefault", "DummyArg")],
        }),
    );
    file.Attribute(
        writer::HasAttribute::InterfaceImpl(impl_row),
        writer::AttributeType::MemberRef(default_ctor),
        &[],
    );
    let _derived = file.TypeDef(
        "Tests.CorruptDefault",
        "DerivedChildClass",
        writer::TypeDefOrRef::TypeDef(class),
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
    );
    file.into_stream()
}

fn patch_interface_impl_interface_coded_index(bytes: &mut [u8], new_code: u16) {
    // In `build_valid_generic_default_winmd`, there is a single TypeSpec (RID 1),
    // so `InterfaceImpl.Interface` encodes TypeSpec #1 as `(1 << 2) | 2 = 6` (`0x0006`).
    // Locate `#~`, find the InterfaceImpl row `(Class=TypeDef RID 2 [0x0002], Interface=0x0006)`,
    // and replace `0x0006` with `new_code`.
    let bsjb = bytes
        .windows(4)
        .position(|w| w == b"BSJB")
        .expect("locate BSJB header");
    let version_len = u32::from_le_bytes(bytes[bsjb + 12..bsjb + 16].try_into().unwrap()) as usize;
    let stream_count = u16::from_le_bytes(
        bytes[bsjb + 18 + version_len..bsjb + 20 + version_len]
            .try_into()
            .unwrap(),
    ) as usize;
    let mut cursor = bsjb + 20 + version_len;
    let mut tables_off = 0usize;
    let mut tables_len = 0usize;
    for _ in 0..stream_count {
        let off = u32::from_le_bytes(bytes[cursor..cursor + 4].try_into().unwrap()) as usize;
        let len = u32::from_le_bytes(bytes[cursor + 4..cursor + 8].try_into().unwrap()) as usize;
        let name_start = cursor + 8;
        let nul = bytes[name_start..].iter().position(|&b| b == 0).unwrap();
        if &bytes[name_start..name_start + nul] == b"#~" {
            tables_off = bsjb + off;
            tables_len = len;
            break;
        }
        cursor = name_start + ((nul + 4) & !3);
    }
    assert!(tables_off > 0 && tables_len > 0);
    let tables = &mut bytes[tables_off..tables_off + tables_len];
    let row_pattern: [u8; 4] = [0x02, 0x00, 0x06, 0x00];
    let pos = tables
        .windows(4)
        .position(|w| w == row_pattern)
        .expect("locate InterfaceImpl row (Class=2, Interface=TypeSpec#1)");
    tables[pos + 2..pos + 4].copy_from_slice(&new_code.to_le_bytes());
}

#[test]
fn corrupt_typespec_and_interface_impl_metadata_cli_fails_closed_with_exit_1() {
    let temp = TempDir::new("dynwinrt-cli-corrupt-typespec");
    let base = build_valid_generic_default_winmd();

    // 1. In-bounds truncated TypeSpec.Signature blob: original GENERICINST for
    //    `IVector<DummyArg>` is `[0x06, 0x15, 0x12, <IVector1_tok>, 0x01, 0x11, <DummyArg_tok>]`.
    //    Shrink length byte from 6 to 2 -> in-bounds `[0x15, 0x12]` (truncated GENERICINST).
    let sig_pos = base
        .windows(7)
        .position(|w| w[0] == 0x06 && w[1] == 0x15 && w[2] == 0x12 && w[4] == 0x01 && w[5] == 0x11)
        .expect("locate TypeSpec GENERICINST blob");
    let mut truncated_typespec = base.clone();
    truncated_typespec[sig_pos] = 0x02;

    // 2. In-bounds empty TypeSpec.Signature blob (length byte = 0x00).
    let mut empty_typespec = base.clone();
    empty_typespec[sig_pos] = 0x00;

    // 3. `[Default]` pointing to a `TypeSpec` with `ELEMENT_TYPE_SZARRAY` (`[0x1D, 0x08]`).
    let mut szarray_typespec = base.clone();
    szarray_typespec[sig_pos..sig_pos + 3].copy_from_slice(&[0x02, 0x1D, 0x08]);

    // 4. `[Default]` pointing to a `TypeSpec` with `ELEMENT_TYPE_MVAR` (`[0x1E, 0x00]`).
    let mut mvar_typespec = base.clone();
    mvar_typespec[sig_pos..sig_pos + 3].copy_from_slice(&[0x02, 0x1E, 0x00]);

    // 5. `[Default]` pointing to `IVector<VAR(99)>` (`[0x15, 0x12, <IVector1_tok>, 0x01, 0x13, 0x63]`)
    //    on a 0-generic-param runtime class — passes WinMD preflight (VAR is legal on generic
    //    definitions) and must be rejected cleanly by `find_default_interface_name` without panic.
    let mut var99_typespec = base.clone();
    var99_typespec[sig_pos + 5] = 0x13;
    var99_typespec[sig_pos + 6] = 0x63;

    // 6. Invalid / out-of-bounds InterfaceImpl.Interface coded index (`0xFFFF`, tag 3).
    let mut invalid_iface_impl = base;
    patch_interface_impl_interface_coded_index(&mut invalid_iface_impl, 0xFFFF);

    let fixtures: &[(&str, &str, &[u8], &[&str])] = &[
        (
            "truncated-typespec.winmd",
            "CorruptDefaultClass",
            &truncated_typespec,
            &["TypeSpec.Signature", "truncated"],
        ),
        (
            "empty-typespec.winmd",
            "CorruptDefaultClass",
            &empty_typespec,
            &["TypeSpec.Signature", "empty"],
        ),
        (
            "szarray-typespec.winmd",
            "CorruptDefaultClass",
            &szarray_typespec,
            &["TypeSpec.Signature", "unsupported element type 0x1d"],
        ),
        (
            "mvar-typespec.winmd",
            "CorruptDefaultClass",
            &mvar_typespec,
            &["TypeSpec.Signature", "unsupported element type 0x1e"],
        ),
        (
            "var99-default-typespec.winmd",
            "CorruptDefaultClass",
            &var99_typespec,
            &[
                "Tests.CorruptDefault.CorruptDefaultClass",
                "malformed DefaultAttribute",
                "open generic",
                "VAR",
            ],
        ),
        (
            "var99-derived-child.winmd",
            "DerivedChildClass",
            &var99_typespec,
            &[
                "Tests.CorruptDefault.CorruptDefaultClass",
                "malformed DefaultAttribute",
                "open generic",
                "VAR",
            ],
        ),
        (
            "invalid-interface-impl.winmd",
            "CorruptDefaultClass",
            &invalid_iface_impl,
            &["InterfaceImpl.Interface", "TypeDefOrRef"],
        ),
    ];

    for (name, class_name, bytes, expected_snippets) in fixtures {
        let fixture_dir = temp.0.join(name.trim_end_matches(".winmd"));
        fs::create_dir_all(&fixture_dir).unwrap();
        let winmd_path = fixture_dir.join(name);
        fs::write(&winmd_path, bytes).unwrap();
        for lang in ["js", "py"] {
            let out_dir = temp.0.join(format!("out-{name}-{lang}"));
            let output = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
                .args([
                    "generate",
                    "--winmd",
                    winmd_path.to_str().unwrap(),
                    "--namespace",
                    "Tests.CorruptDefault",
                    "--class-name",
                    class_name,
                    "--lang",
                    lang,
                    "--output",
                ])
                .arg(&out_dir)
                .output()
                .expect("invoke dynwinrt-codegen");
            let combined = format!(
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(
                output.status.code(),
                Some(1),
                "corrupt fixture {name} ({lang}) expected exit code 1:\n{combined}"
            );
            assert!(
                !combined.contains("panicked at"),
                "corrupt fixture {name} ({lang}) panicked:\n{combined}"
            );
            for snippet in *expected_snippets {
                assert!(
                    combined.contains(snippet),
                    "corrupt fixture {name} ({lang}) missing `{snippet}`:\n{combined}"
                );
            }
        }
    }
}
