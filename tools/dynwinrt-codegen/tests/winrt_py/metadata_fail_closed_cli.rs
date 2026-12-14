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
        assert!(
            !output.status.success(),
            "case {target} ({lang}, dry_run={dry_run}) unexpectedly succeeded:\n{combined}"
        );
        assert_ne!(
            output.status.code(),
            Some(101),
            "case {target} ({lang}) panicked with exit code 101:\n{combined}"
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
