// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::*;
use serde_json::{Value, json};

fn function_entry() -> FunctionEntry {
    Registry::builtin()
        .unwrap()
        .functions
        .get(&(
            "Windows.Win32.Foundation".into(),
            "Apis".into(),
            "FreeLibrary".into(),
        ))
        .unwrap()
        .clone()
}

fn aggregate_entry() -> TypeEntry {
    Registry::builtin()
        .unwrap()
        .type_entry("Windows.Win32.Security", "SECURITY_ATTRIBUTES")
        .unwrap()
        .clone()
}

fn load_modified_group(name: &str, edit: impl FnOnce(&mut Value)) -> Result<Registry, String> {
    let mut files = FILES
        .iter()
        .map(|(name, data)| ((*name).to_owned(), (*data).to_owned()))
        .collect::<Vec<_>>();
    let selected = files
        .iter_mut()
        .find(|(candidate, _)| candidate == name)
        .unwrap();
    let mut group: Value = serde_json::from_str(&selected.1).unwrap();
    edit(&mut group);
    selected.1 = group.to_string();
    let digest = sha256(selected.1.as_bytes());
    let mut manifest: Value = serde_json::from_str(MANIFEST).unwrap();
    manifest["files"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|file| file["file"] == name)
        .unwrap()["sha256"] = digest.into();
    Registry::load(
        &manifest.to_string(),
        SCHEMA,
        &files
            .iter()
            .map(|(name, data)| (name.as_str(), data.as_str()))
            .collect::<Vec<_>>(),
    )
}

#[test]
fn every_closed_function_effect_has_typed_json_and_rejects_extra_or_missing_fields() {
    let cases: Vec<(Value, fn(FunctionEffect) -> bool)> = vec![
        (
            json!({"kind":"counted-buffer","parameter":0,"countParameter":1,"nullable":true}),
            |e| {
                matches!(
                    e,
                    FunctionEffect::CountedBuffer {
                        parameter: 0,
                        count_parameter: 1,
                        nullable: true
                    }
                )
            },
        ),
        (
            json!({"kind":"unsupported-count-unit","parameter":1}),
            |e| matches!(e, FunctionEffect::UnsupportedCountUnit { parameter: 1 }),
        ),
        (json!({"kind":"owned-return","cleanup":"local-free"}), |e| {
            matches!(
                e,
                FunctionEffect::OwnedReturn {
                    cleanup: Cleanup::LocalFree
                }
            )
        }),
        (json!({"kind":"borrowed-return"}), |e| {
            matches!(e, FunctionEffect::BorrowedReturn {})
        }),
        (
            json!({"kind":"owned-output","parameter":2,"cleanup":"close-handle"}),
            |e| {
                matches!(
                    e,
                    FunctionEffect::OwnedOutput {
                        parameter: 2,
                        cleanup: Cleanup::CloseHandle
                    }
                )
            },
        ),
        (
            json!({"kind":"consumed-input","parameter":0,"cleanup":"free-library"}),
            |e| {
                matches!(
                    e,
                    FunctionEffect::ConsumedInput {
                        parameter: 0,
                        cleanup: Cleanup::FreeLibrary
                    }
                )
            },
        ),
        (
            json!({"kind":"borrowed-resource-input","parameter":0,"cleanup":"find-close"}),
            |e| {
                matches!(
                    e,
                    FunctionEffect::BorrowedResourceInput {
                        parameter: 0,
                        cleanup: Cleanup::FindClose
                    }
                )
            },
        ),
        (json!({"kind":"raw-handle-input","parameter":1}), |e| {
            matches!(e, FunctionEffect::RawHandleInput { parameter: 1 })
        }),
        (json!({"kind":"call-scoped-com-input","parameter":0}), |e| {
            matches!(e, FunctionEffect::CallScopedComInput { parameter: 0 })
        }),
        (json!({"kind":"fixed-com-iid","parameter":1}), |e| {
            matches!(e, FunctionEffect::FixedComIid { parameter: 1 })
        }),
        (json!({"kind":"return-status","status":"zero"}), |e| {
            matches!(
                e,
                FunctionEffect::ReturnStatus {
                    status: StatusMeaning::Zero
                }
            )
        }),
        (json!({"kind":"mutable-string","parameter":1}), |e| {
            matches!(e, FunctionEffect::MutableString { parameter: 1 })
        }),
        (json!({"kind":"reserved-zero","parameter":0}), |e| {
            matches!(e, FunctionEffect::ReservedZero { parameter: 0 })
        }),
        (
            json!({"kind":"call-contract","contract":{}}),
            |e| matches!(e, FunctionEffect::CallContract { contract } if contract.is_empty()),
        ),
        (
            json!({"kind":"result-contract","contract":{
                "target":{"kind":"return"},
                "onSuccess":{"kind":"defined","ownership":{"kind":"owned","cleanup":"close-handle"},"delivery":"deliver"},
                "onFailure":{"kind":"defined","ownership":{"kind":"owned","cleanup":"close-handle"},"delivery":"discard"}
            }}),
            |e| matches!(e, FunctionEffect::ResultContract { contract } if contract.target == ResultTarget::Return {} && contract.may_be_unavailable()),
        ),
        (
            json!({"kind":"synchronous-enumeration","operation":"windows","callback":0,"context":1}),
            |e| {
                matches!(
                    e,
                    FunctionEffect::SynchronousEnumeration {
                        operation: crate::codegen::win32::shared::ir::EnumerationKind::Windows,
                        callback: 0,
                        context: 1,
                    }
                )
            },
        ),
        (
            json!({"kind":"overlapped-io","operation":"read","roles":["file","buffer","count","transferred","overlapped"]}),
            |e| {
                matches!(
                    e,
                    FunctionEffect::OverlappedIo {
                        operation: AsyncIoKind::Read,
                        roles
                    } if roles == AsyncIoKind::Read.roles()
                )
            },
        ),
        (json!({"kind":"subsystem","subsystem":"winsock"}), |e| {
            matches!(
                e,
                FunctionEffect::Subsystem {
                    subsystem: Subsystem::Winsock
                }
            )
        }),
        (json!({"kind":"subsystem-exempt"}), |e| {
            matches!(e, FunctionEffect::SubsystemExempt {})
        }),
        (
            json!({"kind":"managed-lifecycle","subsystem":"media-foundation"}),
            |e| {
                matches!(
                    e,
                    FunctionEffect::ManagedLifecycle {
                        subsystem: Subsystem::MediaFoundation
                    }
                )
            },
        ),
        (
            json!({"kind":"managed-resource-cleanup","cleanup":"cert-close-store"}),
            |e| {
                matches!(
                    e,
                    FunctionEffect::ManagedResourceCleanup {
                        cleanup: Cleanup::CertCloseStore
                    }
                )
            },
        ),
    ];
    let schema: Value = serde_json::from_str(SCHEMA).unwrap();
    for (value, accepts) in cases {
        let parsed = serde_json::from_value::<FunctionEffect>(value.clone()).unwrap();
        assert!(accepts(parsed), "{value}");
        let definition = schema["$defs"]["effect"]["oneOf"]
            .as_array()
            .unwrap()
            .iter()
            .find(|definition| definition["properties"]["kind"]["const"] == value["kind"])
            .unwrap();
        assert_eq!(definition["additionalProperties"], false);
        let required = definition["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect::<BTreeSet<_>>();
        assert_eq!(
            required,
            value
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect()
        );
        for field in value.as_object().unwrap().keys() {
            let mut missing = value.clone();
            missing.as_object_mut().unwrap().remove(field);
            assert!(
                serde_json::from_value::<FunctionEffect>(missing).is_err(),
                "missing {field}: {value}"
            );
        }
        let mut extra = value;
        extra["runtimeMethod"] = "unchecked".into();
        assert!(serde_json::from_value::<FunctionEffect>(extra).is_err());
    }
}

#[test]
fn call_scoped_com_input_rejects_other_selectors_and_parameters() {
    let audited = Registry::builtin()
        .unwrap()
        .functions
        .get(&(
            "Windows.Win32.System.Com".into(),
            "Apis".into(),
            "CoIsHandlerConnected".into(),
        ))
        .unwrap();
    let schema: Value = serde_json::from_str(SCHEMA).unwrap();
    assert_eq!(
        schema["$defs"]["functionEntry"]["then"]["properties"]["selector"]["const"],
        serde_json::to_value(&audited.selector).unwrap()
    );
    for change in [
        (|entry: &mut FunctionEntry| entry.selector.name = "CoDisconnectObject".into())
            as fn(&mut FunctionEntry),
        |entry| entry.selector.entry_point = "CoDisconnectObject".into(),
        |entry| entry.selector.source_fingerprint = "B".repeat(64),
        |entry| entry.contracts[0] = FunctionEffect::CallScopedComInput { parameter: 1 },
    ] {
        let mut invalid = audited.clone();
        change(&mut invalid);
        assert!(Registry::validate(vec![invalid], vec![], vec![]).is_err());
    }
}

#[test]
fn every_closed_type_and_aggregate_field_meaning_is_typed() {
    let cases: Vec<(Value, fn(TypeMeaning) -> bool)> = vec![
        (json!({"kind":"scalar","scalar":"bool32"}), |t| {
            matches!(
                t,
                TypeMeaning::Scalar {
                    scalar: RawScalar::Bool32
                }
            )
        }),
        (json!({"kind":"handle"}), |t| {
            matches!(t, TypeMeaning::Handle {})
        }),
        (json!({"kind":"data-pointer"}), |t| {
            matches!(t, TypeMeaning::DataPointer {})
        }),
        (
            json!({"kind":"string-pointer","encoding":"utf16","isConst":true}),
            |t| {
                matches!(
                    t,
                    TypeMeaning::StringPointer {
                        encoding: Encoding::Utf16,
                        is_const: true
                    }
                )
            },
        ),
        (
            json!({"kind":"string-pointer","encoding":"ansi","isConst":false}),
            |t| {
                matches!(
                    t,
                    TypeMeaning::StringPointer {
                        encoding: Encoding::Ansi,
                        is_const: false
                    }
                )
            },
        ),
        (json!({"kind":"function-pointer"}), |t| {
            matches!(t, TypeMeaning::FunctionPointer {})
        }),
        (json!({"kind":"unsupported"}), |t| {
            matches!(t, TypeMeaning::Unsupported {})
        }),
    ];
    for (mut value, accepts) in cases {
        assert!(accepts(serde_json::from_value(value.clone()).unwrap()));
        value["typescript"] = "unknown".into();
        assert!(serde_json::from_value::<TypeMeaning>(value).is_err());
    }
    for (token, expected) in [
        ("bool8", RawScalar::Bool8),
        ("i8", RawScalar::I8),
        ("u8", RawScalar::U8),
        ("i16", RawScalar::I16),
        ("u16", RawScalar::U16),
        ("i32", RawScalar::I32),
        ("u32", RawScalar::U32),
        ("i64", RawScalar::I64),
        ("u64", RawScalar::U64),
        ("f32", RawScalar::F32),
        ("f64", RawScalar::F64),
        ("char16", RawScalar::Char16),
        ("bool32", RawScalar::Bool32),
        ("native-isize", RawScalar::NativeIsize),
        ("native-usize", RawScalar::NativeUsize),
    ] {
        let value =
            serde_json::from_value::<TypeMeaning>(json!({"kind":"scalar","scalar":token})).unwrap();
        assert!(
            matches!(value,TypeMeaning::Scalar { scalar } if scalar == expected),
            "{token}"
        );
    }
    let fields: Vec<(Value, fn(FieldContract) -> bool)> = vec![
        (
            json!({"kind":"retained-pointer","nullable":true,"optional":false}),
            |v| {
                matches!(
                    v,
                    FieldContract::RetainedPointer {
                        nullable: true,
                        optional: false
                    }
                )
            },
        ),
        (json!({"kind":"null-pointer"}), |v| {
            matches!(v, FieldContract::NullPointer {})
        }),
        (json!({"kind":"borrowed-handle"}), |v| {
            matches!(v, FieldContract::BorrowedHandle { required: false })
        }),
        (json!({"kind":"borrowed-handle","required":true}), |v| {
            matches!(v, FieldContract::BorrowedHandle { required: true })
        }),
        (json!({"kind":"inline-utf16","capacity":128}), |v| {
            matches!(v, FieldContract::InlineUtf16 { capacity: 128 })
        }),
        (json!({"kind":"guid-input"}), |v| {
            matches!(v, FieldContract::GuidInput {})
        }),
        (
            json!({"kind":"u32-union-input","member":"uVersion"}),
            |v| matches!(v, FieldContract::U32UnionInput { member } if member == "uVersion"),
        ),
        (
            json!({"kind":"owned-handle","cleanup":"close-handle"}),
            |v| {
                matches!(
                    v,
                    FieldContract::OwnedHandle {
                        cleanup: Cleanup::CloseHandle
                    }
                )
            },
        ),
        (json!({"kind":"boolean-input","optional":true}), |v| {
            matches!(v, FieldContract::BooleanInput { optional: true })
        }),
        (json!({"kind":"output-u32"}), |v| {
            matches!(v, FieldContract::OutputU32 {})
        }),
    ];
    for (mut value, accepts) in fields {
        assert!(accepts(serde_json::from_value(value.clone()).unwrap()));
        value["allocatorCode"] = "not data".into();
        assert!(serde_json::from_value::<FieldContract>(value).is_err());
    }
    for value in [
        json!({"kind":"scalar","scalar":"i128"}),
        json!({"kind":"string-pointer","encoding":"utf8","isConst":true}),
        json!({"kind":"union","rust":"native_wrapper()"}),
        json!({"kind":"scalar","scalar":{"u32":null}}),
    ] {
        assert!(serde_json::from_value::<TypeMeaning>(value).is_err());
    }
}

#[test]
fn manifest_and_group_validation_rejects_each_integrity_and_schema_boundary() {
    let mutations: &[fn(&mut Value)] = &[
        |v| v["schemaVersion"] = 1.into(),
        |v| v["metadata"]["package"] = "unreviewed".into(),
        |v| v["metadata"]["version"] = "new".into(),
        |v| v["metadata"]["sha256"] = "0".repeat(64).into(),
        |v| v["schema"]["file"] = "other.json".into(),
        |v| v["schema"]["sha256"] = "0".repeat(64).into(),
        |v| {
            v["files"].as_array_mut().unwrap().pop();
        },
        |v| v["files"][1] = v["files"][0].clone(),
        |v| v["files"][0]["file"] = "..\\outside.json".into(),
        |v| v["files"][0]["sha256"] = "not a digest".into(),
        |v| v["metadata"]["unknown"] = true.into(),
        |v| v["files"][0]["unknown"] = true.into(),
    ];
    for (index, mutate) in mutations.iter().enumerate() {
        let mut manifest = serde_json::from_str::<Value>(MANIFEST).unwrap();
        mutate(&mut manifest);
        assert!(
            Registry::load(&manifest.to_string(), SCHEMA, FILES).is_err(),
            "manifest mutation {index}"
        );
    }
    for (name, _) in FILES {
        if *name == "call-contract.schema.json" {
            continue;
        }
        assert!(
            load_modified_group(name, |group| group["schemaVersion"] = 0.into()).is_err(),
            "{name}"
        );
        assert!(
            load_modified_group(name, |group| group["extra"] = true.into()).is_err(),
            "{name}"
        );
        assert!(
            load_modified_group(name, |group| group["entries"][0]["extra"] = true.into()).is_err(),
            "{name}"
        );
    }
    let mut manifest = serde_json::from_str::<Value>(MANIFEST).unwrap();
    manifest["files"].as_array_mut().unwrap().reverse();
    assert!(Registry::load(&manifest.to_string(), SCHEMA, FILES).is_ok());
    assert!(
        load_modified_group("function-contracts.json", |group| {
            let mut entry = group["entries"][0].clone();
            entry["id"] = "tests.additional-existing-kind.v1".into();
            entry["selector"]["name"] = "AdditionalCleanup".into();
            entry["selector"]["entryPoint"] = "AdditionalCleanup".into();
            group["entries"].as_array_mut().unwrap().push(entry);
        })
        .is_ok(),
        "same-kind additions must not require a Rust manifest checksum change"
    );
}

#[test]
fn contract_conflicts_and_invalid_roles_are_rejected_not_prioritized() {
    let base = function_entry();
    let mut same_id = base.clone();
    same_id.selector.name += "Different";
    assert!(Registry::validate(vec![base.clone(), same_id], Vec::new(), Vec::new()).is_err());
    for effects in [
        vec![
            FunctionEffect::OwnedReturn {
                cleanup: Cleanup::LocalFree,
            },
            FunctionEffect::BorrowedReturn {},
        ],
        vec![FunctionEffect::CountedBuffer {
            parameter: 0,
            count_parameter: 0,
            nullable: true,
        }],
        vec![
            FunctionEffect::CountedBuffer {
                parameter: 0,
                count_parameter: 1,
                nullable: true,
            },
            FunctionEffect::UnsupportedCountUnit { parameter: 0 },
        ],
        vec![
            FunctionEffect::OwnedOutput {
                parameter: 1,
                cleanup: Cleanup::CloseHandle,
            },
            FunctionEffect::ConsumedInput {
                parameter: 1,
                cleanup: Cleanup::CloseHandle,
            },
        ],
        vec![
            FunctionEffect::ConsumedInput {
                parameter: 0,
                cleanup: Cleanup::FindClose,
            },
            FunctionEffect::BorrowedResourceInput {
                parameter: 0,
                cleanup: Cleanup::FindClose,
            },
        ],
        vec![
            FunctionEffect::RawHandleInput { parameter: 0 },
            FunctionEffect::BorrowedResourceInput {
                parameter: 0,
                cleanup: Cleanup::DestroyMenu,
            },
        ],
        vec![FunctionEffect::BorrowedResourceInput {
            parameter: 0,
            cleanup: Cleanup::None,
        }],
        vec![FunctionEffect::ManagedResourceCleanup {
            cleanup: Cleanup::None,
        }],
        vec![FunctionEffect::OwnedReturn {
            cleanup: Cleanup::None,
        }],
        vec![FunctionEffect::ConsumedInput {
            parameter: 1024,
            cleanup: Cleanup::CloseHandle,
        }],
        vec![FunctionEffect::CallContract {
            contract: CallContract {
                outputs: vec![OutputRule {
                    parameter: 0,
                    when: Condition::default(),
                    action: OutputAction::AliasInput { parameter: 0 },
                }],
                resource_effects: Vec::new(),
                ..CallContract::default()
            },
        }],
        vec![FunctionEffect::OverlappedIo {
            operation: AsyncIoKind::Read,
            roles: vec![AsyncIoRole::File, AsyncIoRole::File],
        }],
        vec![
            FunctionEffect::Subsystem {
                subsystem: Subsystem::Winsock,
            },
            FunctionEffect::SubsystemExempt {},
        ],
    ] {
        let mut entry = base.clone();
        entry.contracts = effects;
        assert!(Registry::validate(vec![entry], Vec::new(), Vec::new()).is_err());
    }
    let base = aggregate_entry();
    let mutations: &[fn(&mut TypeEntry)] = &[
        |e| e.selector.namespace = "Untrusted".into(),
        |e| e.selector.name = "../Unsafe".into(),
        |e| e.selector.source_fingerprint = "not a digest".into(),
        |e| e.meaning = Some(TypeMeaning::Handle {}),
        |e| {
            e.handle_cleanup = Some(HandleCleanupPolicy::Authoritative {
                cleanup: Cleanup::CertCloseStore,
            })
        },
        |e| {
            e.aggregate = None;
            e.meaning = Some(TypeMeaning::Handle {});
            e.handle_cleanup = Some(HandleCleanupPolicy::InputOnly {
                cleanup: Cleanup::None,
            });
        },
        |e| {
            let a = e.aggregate.as_mut().unwrap();
            a.fields.push(a.fields[0].clone());
        },
        |e| {
            e.aggregate.as_mut().unwrap().fields[0].contract = FieldContract::OwnedHandle {
                cleanup: Cleanup::None,
            }
        },
        |e| e.aggregate.as_mut().unwrap().size_field = Some("not.a.field".into()),
    ];
    for mutate in mutations {
        let mut entry = base.clone();
        mutate(&mut entry);
        assert!(Registry::validate(Vec::new(), vec![entry], Vec::new()).is_err());
    }
    let mut duplicate = base.clone();
    duplicate.id += ".another";
    assert!(Registry::validate(Vec::new(), vec![base, duplicate], Vec::new()).is_err());
    let domain_evidence = || {
        vec![Citation::MicrosoftLearn {
            url: "https://learn.microsoft.com/windows/win32/api/winsock/nf-winsock-wsastartup"
                .into(),
        }]
    };
    for domains in [
        vec![DomainPolicy::ProviderLifecycle {
            dll: "..\\mapi32.dll".into(),
        }],
        vec![DomainPolicy::Subsystem {
            namespace: "Unknown".into(),
            subsystem: Subsystem::Winsock,
            default_dlls: vec!["WS2_32.dll".into()],
            require_explicit_function_contract: false,
            evidence: domain_evidence(),
        }],
        vec![DomainPolicy::Subsystem {
            namespace: "Windows.Win32.Networking.WinSock".into(),
            subsystem: Subsystem::Winsock,
            default_dlls: Vec::new(),
            require_explicit_function_contract: false,
            evidence: domain_evidence(),
        }],
        vec![DomainPolicy::Subsystem {
            namespace: "Windows.Win32.Networking.WinSock".into(),
            subsystem: Subsystem::Winsock,
            default_dlls: vec!["..\\WS2_32.dll".into()],
            require_explicit_function_contract: false,
            evidence: domain_evidence(),
        }],
        vec![DomainPolicy::Subsystem {
            namespace: "Windows.Win32.Media.MediaFoundation".into(),
            subsystem: Subsystem::MediaFoundation,
            default_dlls: vec!["MFPlat.dll".into(), "MFPlat.DLL".into()],
            require_explicit_function_contract: false,
            evidence: domain_evidence(),
        }],
        vec![DomainPolicy::Subsystem {
            namespace: "Windows.Win32.Networking.WinSock".into(),
            subsystem: Subsystem::Winsock,
            default_dlls: vec!["WS2_32.dll".into()],
            require_explicit_function_contract: false,
            evidence: Vec::new(),
        }],
        vec![DomainPolicy::Subsystem {
            namespace: "Windows.Win32.Networking.WinSock".into(),
            subsystem: Subsystem::Winsock,
            default_dlls: vec!["WS2_32.dll".into()],
            require_explicit_function_contract: false,
            evidence: vec![Citation::MicrosoftLearn {
                url: "https://example.com/not-learn".into(),
            }],
        }],
        vec![
            DomainPolicy::Subsystem {
                namespace: "Windows.Win32.Networking.WinSock".into(),
                subsystem: Subsystem::Winsock,
                default_dlls: vec!["WS2_32.dll".into()],
                require_explicit_function_contract: false,
                evidence: domain_evidence(),
            },
            DomainPolicy::Subsystem {
                namespace: "Windows.Win32.Networking.WinSock".into(),
                subsystem: Subsystem::Winsock,
                default_dlls: vec!["MSWSOCK.dll".into()],
                require_explicit_function_contract: false,
                evidence: domain_evidence(),
            },
        ],
        vec![
            DomainPolicy::Subsystem {
                namespace: "Windows.Win32.Networking.WinSock".into(),
                subsystem: Subsystem::Winsock,
                default_dlls: vec!["MAPI32.dll".into()],
                require_explicit_function_contract: false,
                evidence: domain_evidence(),
            },
            DomainPolicy::ProviderLifecycle {
                dll: "mapi32.dll".into(),
            },
        ],
        vec![
            DomainPolicy::ProviderLifecycle {
                dll: "mapi32.dll".into(),
            },
            DomainPolicy::ProviderLifecycle {
                dll: "MAPI32.dll".into(),
            },
        ],
    ] {
        assert!(Registry::validate(Vec::new(), Vec::new(), domains).is_err());
    }
}

#[test]
fn every_closed_domain_policy_has_typed_json_and_rejects_extra_or_missing_fields() {
    let cases: Vec<(Value, fn(DomainPolicy) -> bool)> = vec![
        (
            json!({
                "kind": "subsystem",
                "namespace": "Windows.Win32.Networking.WinSock",
                "subsystem": "winsock",
                "defaultDlls": ["WS2_32.dll"],
                "evidence": [{"kind": "microsoft-learn", "url": "https://learn.microsoft.com/windows/win32/api/winsock/nf-winsock-wsastartup"}]
            }),
            |d| {
                matches!(
                    d,
                    DomainPolicy::Subsystem {
                        namespace,
                        subsystem: Subsystem::Winsock,
                        default_dlls,
                        require_explicit_function_contract: false,
                        evidence,
                    } if namespace == "Windows.Win32.Networking.WinSock"
                        && default_dlls == ["WS2_32.dll"]
                        && evidence.len() == 1
                )
            },
        ),
        (
            json!({
                "kind": "provider-lifecycle",
                "dll": "mapi32.dll"
            }),
            |d| matches!(d, DomainPolicy::ProviderLifecycle { dll } if dll == "mapi32.dll"),
        ),
    ];
    let schema: Value = serde_json::from_str(SCHEMA).unwrap();
    for (value, accepts) in cases {
        let parsed = serde_json::from_value::<DomainPolicy>(value.clone()).unwrap();
        assert!(accepts(parsed), "{value}");
        let definition = schema["$defs"]["domain"]["oneOf"]
            .as_array()
            .unwrap()
            .iter()
            .find(|definition| definition["properties"]["kind"]["const"] == value["kind"])
            .unwrap();
        assert_eq!(definition["additionalProperties"], false);
        let required = definition["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect::<BTreeSet<_>>();
        assert_eq!(
            required,
            value
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect()
        );
        for field in value.as_object().unwrap().keys() {
            let mut missing = value.clone();
            missing.as_object_mut().unwrap().remove(field);
            assert!(
                serde_json::from_value::<DomainPolicy>(missing).is_err(),
                "missing {field}: {value}"
            );
        }
        let mut extra = value;
        extra["fallback"] = "unchecked".into();
        assert!(serde_json::from_value::<DomainPolicy>(extra).is_err());
    }
    let strict_domain = serde_json::from_value::<DomainPolicy>(json!({
        "kind": "subsystem",
        "namespace": "Windows.Win32.Graphics.GdiPlus",
        "subsystem": "gdi-plus",
        "defaultDlls": ["gdiplus.dll"],
        "requireExplicitFunctionContract": true,
        "evidence": [{"kind": "sdk-header", "file": "gdiplusflat.h"}]
    }))
    .unwrap();
    assert!(matches!(
        strict_domain,
        DomainPolicy::Subsystem {
            require_explicit_function_contract: true,
            ..
        }
    ));
}

#[test]
fn subsystem_domain_defaults_overrides_and_conflicts_are_enforced() {
    use crate::codegen::win32::test_support::synthetic_function;
    use crate::win32_metadata::{RawFunctionEvidence, function_shape_fingerprint};
    use std::sync::Arc;

    let domains = || {
        vec![
            DomainPolicy::Subsystem {
                namespace: "Windows.Win32.Media.MediaFoundation".into(),
                subsystem: Subsystem::MediaFoundation,
                default_dlls: vec!["MFPlat.dll".into()],
                require_explicit_function_contract: false,
                evidence: vec![Citation::MicrosoftLearn {
                    url: "https://learn.microsoft.com/windows/win32/api/mfapi/nf-mfapi-mfstartup"
                        .into(),
                }],
            },
            DomainPolicy::Subsystem {
                namespace: "Windows.Win32.Graphics.GdiPlus".into(),
                subsystem: Subsystem::GdiPlus,
                default_dlls: vec!["gdiplus.dll".into()],
                require_explicit_function_contract: true,
                evidence: vec![
                    Citation::MicrosoftLearn {
                        url: "https://learn.microsoft.com/windows/win32/gdiplus/-gdiplus-flatapi-flat"
                            .into(),
                    },
                    Citation::SdkHeader {
                        file: "gdiplusflat.h".into(),
                    },
                ],
            },
            DomainPolicy::ProviderLifecycle {
                dll: "mapi32.dll".into(),
            },
        ]
    };
    let make_raw = |namespace: &str, name: &str, dll: &str| {
        let mut raw = synthetic_function(name);
        raw.namespace = namespace.into();
        raw.dll = dll.into();
        let selector = FunctionSelector {
            namespace: raw.namespace.clone(),
            container: raw.container.clone(),
            name: raw.name.clone(),
            dll: raw.dll.clone(),
            entry_point: raw.entry_point.clone(),
            calling_convention: "system".into(),
            architectures: 7,
            source_fingerprint: "B".repeat(64),
        };
        raw.evidence = Some(Arc::new(RawFunctionEvidence {
            selector,
            metadata_sha256: METADATA_SHA256.into(),
            shape_fingerprint: function_shape_fingerprint(&raw),
        }));
        raw
    };
    let make_entry = |id: &str, raw: &RawFunction, contracts: Vec<FunctionEffect>| {
        let mut entry = function_entry();
        entry.id = id.into();
        entry.selector = raw.evidence.as_ref().unwrap().selector.clone();
        entry.contracts = contracts;
        entry
    };

    // Redundant Subsystem override matching domain default DLL (exact and case-insensitive).
    for (id, dll) in [
        ("tests.redundant.exact.v1", "MFPlat.dll"),
        ("tests.redundant.case.v1", "MFPlat.DLL"),
    ] {
        let raw = make_raw("Windows.Win32.Media.MediaFoundation", "MFDefaultFn", dll);
        let entry = make_entry(
            id,
            &raw,
            vec![FunctionEffect::Subsystem {
                subsystem: Subsystem::MediaFoundation,
            }],
        );
        let err = Registry::validate(vec![entry], Vec::new(), domains())
            .err()
            .unwrap();
        assert!(err.contains("redundant subsystem override"), "{err}");
    }

    // Conflicting Subsystem or ManagedLifecycle override in a domain namespace.
    let raw_conflict = make_raw(
        "Windows.Win32.Media.MediaFoundation",
        "MFWrongSubsystem",
        "Other.dll",
    );
    for effect in [
        FunctionEffect::Subsystem {
            subsystem: Subsystem::Winsock,
        },
        FunctionEffect::ManagedLifecycle {
            subsystem: Subsystem::Winsock,
        },
    ] {
        let entry = make_entry("tests.conflict.v1", &raw_conflict, vec![effect]);
        assert!(Registry::validate(vec![entry], Vec::new(), domains()).is_err());
    }

    // Redundant SubsystemExempt outside any subsystem domain.
    let raw_outside = make_raw("Windows.Win32.Tests", "OutsideExempt", "KERNEL32.dll");
    let outside_exempt = make_entry(
        "tests.outside.exempt.v1",
        &raw_outside,
        vec![FunctionEffect::SubsystemExempt {}],
    );
    assert!(Registry::validate(vec![outside_exempt], Vec::new(), domains()).is_err());

    // Subsystem / SubsystemExempt / ManagedLifecycle override conflicting with ProviderLifecycle DLL.
    let raw_mapi = make_raw(
        "Windows.Win32.Media.MediaFoundation",
        "MapiConflict",
        "MAPI32.dll",
    );
    for effect in [
        FunctionEffect::Subsystem {
            subsystem: Subsystem::MediaFoundation,
        },
        FunctionEffect::SubsystemExempt {},
        FunctionEffect::ManagedLifecycle {
            subsystem: Subsystem::MediaFoundation,
        },
    ] {
        let entry = make_entry("tests.mapi.conflict.v1", &raw_mapi, vec![effect]);
        assert!(Registry::validate(vec![entry], Vec::new(), domains()).is_err());
    }

    // Valid overrides: non-default DLL Subsystem, SubsystemExempt, ManagedLifecycle,
    // cross-namespace Subsystem, and a non-subsystem contract inheriting the domain default.
    let raw_non_default_override = make_raw(
        "Windows.Win32.Media.MediaFoundation",
        "MFCustomDllFn",
        "CustomMF.dll",
    );
    let raw_exempt = make_raw(
        "Windows.Win32.Media.MediaFoundation",
        "MFExemptFn",
        "MFPlat.dll",
    );
    let raw_managed = make_raw(
        "Windows.Win32.Media.MediaFoundation",
        "MFStartFn",
        "MFPlat.dll",
    );
    let raw_cross_ns = make_raw("Windows.Win32.Tests", "CrossNsWinsock", "WS2_32.dll");
    let mut raw_with_return_contract = make_raw(
        "Windows.Win32.Media.MediaFoundation",
        "MFBorrowedReturnFn",
        "MFPlat.dll",
    );
    raw_with_return_contract.return_type = crate::win32_metadata::RawType {
        base: RawBaseType::Named {
            namespace: "Windows.Win32.Foundation".into(),
            name: "HANDLE".into(),
            kind: RawNamedKind::Handle {
                cleanup: Some("CloseHandle".into()),
            },
        },
        pointer_depth: 0,
        constness: RawConstness::Unspecified,
    };
    raw_with_return_contract.evidence = Some(Arc::new(RawFunctionEvidence {
        selector: raw_with_return_contract
            .evidence
            .as_ref()
            .unwrap()
            .selector
            .clone(),
        metadata_sha256: METADATA_SHA256.into(),
        shape_fingerprint: function_shape_fingerprint(&raw_with_return_contract),
    }));

    let registry = Registry::validate(
        vec![
            make_entry(
                "tests.non-default-dll.v1",
                &raw_non_default_override,
                vec![FunctionEffect::Subsystem {
                    subsystem: Subsystem::MediaFoundation,
                }],
            ),
            make_entry(
                "tests.exempt.v1",
                &raw_exempt,
                vec![FunctionEffect::SubsystemExempt {}],
            ),
            make_entry(
                "tests.managed.v1",
                &raw_managed,
                vec![FunctionEffect::ManagedLifecycle {
                    subsystem: Subsystem::MediaFoundation,
                }],
            ),
            make_entry(
                "tests.cross-ns.v1",
                &raw_cross_ns,
                vec![FunctionEffect::Subsystem {
                    subsystem: Subsystem::Winsock,
                }],
            ),
            make_entry(
                "tests.borrowed-in-domain.v1",
                &raw_with_return_contract,
                vec![FunctionEffect::BorrowedReturn {}],
            ),
        ],
        Vec::new(),
        domains(),
    )
    .unwrap();

    // Domain default inheritance (exact case + uppercase .DLL).
    let raw_default = make_raw(
        "Windows.Win32.Media.MediaFoundation",
        "MFInherited",
        "MFPlat.DLL",
    );
    let inherited = registry.function_policy(&raw_default).unwrap();
    assert!(inherited.entry.is_none());
    assert_eq!(inherited.subsystem, Some(Subsystem::MediaFoundation));

    // Non-subsystem FunctionEntry in a subsystem domain still inherits the domain default.
    let combined = registry.function_policy(&raw_with_return_contract).unwrap();
    assert!(combined.borrowed_return());
    assert_eq!(combined.subsystem, Some(Subsystem::MediaFoundation));

    // Explicit overrides take effect cleanly.
    assert_eq!(
        registry
            .function_policy(&raw_non_default_override)
            .unwrap()
            .subsystem,
        Some(Subsystem::MediaFoundation)
    );
    assert_eq!(
        registry.function_policy(&raw_exempt).unwrap().subsystem,
        None
    );
    assert!(
        registry
            .function_policy(&raw_managed)
            .err()
            .unwrap()
            .contains("lifecycle")
    );
    assert_eq!(
        registry.function_policy(&raw_cross_ns).unwrap().subsystem,
        Some(Subsystem::Winsock)
    );

    // Unlisted DLL in a subsystem domain fails closed.
    let raw_unlisted = make_raw(
        "Windows.Win32.Media.MediaFoundation",
        "MFUnexpectedDll",
        "Unexpected.dll",
    );
    assert_eq!(
        registry.function_policy(&raw_unlisted).err().unwrap(),
        "win32.missing-subsystem-evidence"
    );

    // ProviderLifecycle DLL inside a subsystem domain still fails closed as MAPI.
    assert!(
        registry
            .function_policy(&raw_mapi)
            .err()
            .unwrap()
            .contains("MAPI")
    );

    // Domain with require_explicit_function_contract=true marks policies and rejects
    // uncontracted functions during model validation while admitting explicit contracts.
    let raw_gdip_uncontracted = make_raw(
        "Windows.Win32.Graphics.GdiPlus",
        "GdipUncontractedFn",
        "gdiplus.dll",
    );
    let gdip_policy = registry.function_policy(&raw_gdip_uncontracted).unwrap();
    assert!(gdip_policy.entry.is_none());
    assert_eq!(gdip_policy.subsystem, Some(Subsystem::GdiPlus));
    assert!(gdip_policy.require_explicit_function_contract);
    let err =
        crate::codegen::win32::validate_function_with_policy(&raw_gdip_uncontracted, &gdip_policy)
            .unwrap_err();
    assert!(
        err.contains("explicit audited function contract"),
        "unexpected error: {err}"
    );
    let raw_gdip_contracted = make_raw(
        "Windows.Win32.Graphics.GdiPlus",
        "GdipContractedFn",
        "gdiplus.dll",
    );
    let gdip_registry = Registry::validate(
        vec![make_entry(
            "tests.gdip-contracted.v1",
            &raw_gdip_contracted,
            vec![FunctionEffect::ResultContract {
                contract: ResultContract {
                    target: ResultTarget::Return {},
                    on_success: ResultPolicy::delivered(ResultOwnership::Value {}),
                    on_failure: ResultPolicy::delivered(ResultOwnership::Value {}),
                    overrides: Vec::new(),
                },
            }],
        )],
        Vec::new(),
        domains(),
    )
    .unwrap();
    let contracted_policy = gdip_registry.function_policy(&raw_gdip_contracted).unwrap();
    assert!(contracted_policy.entry.is_some());
    assert!(contracted_policy.require_explicit_function_contract);
    assert!(
        crate::codegen::win32::validate_function_with_policy(
            &raw_gdip_contracted,
            &contracted_policy,
        )
        .is_ok()
    );

    // Domain default inheritance fails closed when evidence is missing, hash-mismatched, or drifted.
    let mut missing_evidence = raw_default.clone();
    missing_evidence.evidence = None;
    assert_eq!(
        registry.function_policy(&missing_evidence).err().unwrap(),
        "win32.missing-raw-evidence"
    );
    let mut wrong_hash = raw_default.clone();
    Arc::make_mut(wrong_hash.evidence.as_mut().unwrap()).metadata_sha256 = "0".repeat(64);
    assert_eq!(
        registry.function_policy(&wrong_hash).err().unwrap(),
        "win32.metadata-hash-mismatch"
    );
    let mut mismatched_selector = raw_default.clone();
    Arc::make_mut(mismatched_selector.evidence.as_mut().unwrap())
        .selector
        .dll = "Different.dll".into();
    assert!(
        registry
            .function_policy(&mismatched_selector)
            .err()
            .unwrap()
            .contains("win32.signature-drift")
    );
    let mut mutated_dll = raw_default;
    mutated_dll.dll = "Unexpected.dll".into();
    assert!(
        registry
            .function_policy(&mutated_dll)
            .err()
            .unwrap()
            .contains("win32.signature-drift")
    );
}

#[test]
fn ordinary_registry_data_can_override_direct_and_output_result_policies() {
    use crate::codegen::win32::test_support::{
        parameter, pointer, project_with_policy, scalar, synthetic_function,
    };
    use crate::win32_metadata::{RawFunctionEvidence, RawType, function_shape_fingerprint};
    use std::sync::Arc;

    let handle = RawType {
        base: RawBaseType::Named {
            namespace: "Windows.Win32.Foundation".into(),
            name: "HANDLE".into(),
            kind: RawNamedKind::Handle {
                cleanup: Some("CloseHandle".into()),
            },
        },
        pointer_depth: 0,
        constness: RawConstness::Unspecified,
    };
    let mut raw = synthetic_function("ResultEvidenceFixture");
    raw.namespace = "Windows.Win32.Tests".into();
    raw.return_type = handle.clone();
    raw.parameters = vec![
        parameter("source", handle.clone(), RawDirection::In),
        parameter(
            "count",
            pointer(scalar(RawScalar::U32), 1, RawConstness::Mutable),
            RawDirection::InOut,
        ),
        parameter(
            "result",
            pointer(handle, 1, RawConstness::Mutable),
            RawDirection::Out,
        ),
    ];
    let mut entry = function_entry();
    entry.id = "tests.result-evidence.v2".into();
    entry.selector.namespace = raw.namespace.clone();
    entry.selector.name = raw.name.clone();
    entry.selector.entry_point = raw.entry_point.clone();
    entry.selector.dll = raw.dll.clone();
    entry.selector.source_fingerprint = "A".repeat(64);
    raw.evidence = Some(Arc::new(RawFunctionEvidence {
        selector: entry.selector.clone(),
        metadata_sha256: METADATA_SHA256.into(),
        shape_fingerprint: function_shape_fingerprint(&raw),
    }));
    let effects = json!([
        {"kind":"call-contract","contract":{"outputs":[{
            "parameter":1,
            "when":{"returnValue":0},
            "action":{"kind":"unavailable"}
        }]}},
        {"kind":"result-contract","contract":{
            "target":{"kind":"return"},
            "onSuccess":{"kind":"defined","ownership":{"kind":"owned","cleanup":"close-handle"},"delivery":"deliver"},
            "onFailure":{"kind":"defined","ownership":{"kind":"owned","cleanup":"close-handle"},"delivery":"discard"}
        }},
        {"kind":"result-contract","contract":{
            "target":{"kind":"parameter","index":2},
            "onSuccess":{"kind":"defined","ownership":{"kind":"owned","cleanup":"close-handle"},"delivery":"discard"},
            "onFailure":{"kind":"defined","ownership":{"kind":"owned","cleanup":"close-handle"},"delivery":"deliver"},
            "overrides":[{
                "when":{"succeeded":true,"inputs":[{"kind":"handle-in","parameter":0,"values":[-2147483646]}]},
                "policy":{"kind":"defined","ownership":{"kind":"alias-input","parameter":0},"delivery":"deliver"}
            }]
        }}
    ]);
    entry.contracts = serde_json::from_value(effects).unwrap();
    let registry = Registry::validate(vec![entry.clone()], Vec::new(), Vec::new()).unwrap();
    let policy = registry.function_policy(&raw).unwrap();
    assert_eq!(policy.owned_return(), Some(Cleanup::CloseHandle));
    assert_eq!(policy.output_cleanup(2), Some(Cleanup::CloseHandle));
    let projected = project_with_policy(&raw, &policy).unwrap();
    let contract = &projected.runtime.call_contract;
    assert_eq!(contract.version, dynwinrt_win32_contracts::CURRENT_VERSION);
    assert!(contract.outputs.is_empty());
    assert_eq!(contract.results.len(), 3);
    assert_eq!(
        contract.result(ResultTarget::Return {}).unwrap().on_failure,
        ResultPolicy::discarded(ResultOwnership::Owned {
            cleanup: Cleanup::CloseHandle
        })
    );
    assert_eq!(
        contract
            .result(ResultTarget::Parameter { index: 1 })
            .unwrap()
            .overrides[0]
            .policy,
        ResultPolicy::Undefined {}
    );
    let output = contract
        .result(ResultTarget::Parameter { index: 2 })
        .unwrap();
    assert_eq!(
        output.on_success,
        ResultPolicy::discarded(ResultOwnership::Owned {
            cleanup: Cleanup::CloseHandle
        })
    );
    assert_eq!(
        output.on_failure,
        ResultPolicy::delivered(ResultOwnership::Owned {
            cleanup: Cleanup::CloseHandle
        })
    );
    assert!(output.may_alias());
    assert!(matches!(&projected.return_shape, ReturnShape::Object {
        return_value: Some((SurfaceType::Resource(_), Conversion::Resource)),
        return_may_be_unavailable: true, outputs, ..
    } if outputs[1].conversion == Conversion::ResourceOrHandle && outputs[1].may_be_unavailable));

    let mut duplicate = entry.clone();
    duplicate.contracts.push(duplicate.contracts[1].clone());
    assert!(Registry::validate(vec![duplicate], Vec::new(), Vec::new()).is_err());
    let mut conflicting = entry.clone();
    let FunctionEffect::ResultContract { contract } = &mut conflicting.contracts[1] else {
        unreachable!()
    };
    contract.on_success = ResultPolicy::delivered(ResultOwnership::Owned {
        cleanup: Cleanup::RegCloseKey,
    });
    let conflicting = Registry::validate(vec![conflicting], Vec::new(), Vec::new()).unwrap();
    assert!(project_with_policy(&raw, &conflicting.function_policy(&raw).unwrap()).is_err());
    let mut asynchronous = entry;
    asynchronous.contracts.push(FunctionEffect::OverlappedIo {
        operation: AsyncIoKind::Read,
        roles: AsyncIoKind::Read.roles().to_vec(),
    });
    assert!(Registry::validate(vec![asynchronous], Vec::new(), Vec::new()).is_err());
}

#[test]
fn anonymous_layout_recipes_are_bounded_and_retain_native_field_identity() {
    let mut recipe = LayoutRecipe {
        name: "Anonymous".into(),
        kind: RecordKind::Union,
        fields: vec![RecipeField {
            name: "value".into(),
            typ: RecipeType::Scalar {
                scalar: RawScalar::U32,
            },
        }],
    };
    assert!(validate_recipe(&recipe, 0).is_ok());
    assert!(validate_recipe(&recipe, 17).is_err());
    recipe.fields.push(recipe.fields[0].clone());
    assert!(validate_recipe(&recipe, 0).is_err());
    recipe.fields.pop();
    recipe.fields[0].typ = RecipeType::Named {
        namespace: "Tests".into(),
        name: "Unproven".into(),
    };
    assert!(validate_recipe(&recipe, 0).is_err());
    recipe.fields.clear();
    assert!(validate_recipe(&recipe, 0).is_err());
}

#[test]
fn real_aggregate_provenance_and_nested_field_drift_fail_closed() {
    let Some(path) = metadata() else { return };
    let raw = metadata_function(&path, "Windows.Win32.System.Threading", "CreateProcessW");
    let RawBaseType::Named {
        kind: RawNamedKind::NativeStruct { layout },
        ..
    } = &raw.parameters[2].typ.base
    else {
        panic!("SECURITY_ATTRIBUTES retains its native layout");
    };
    let registry = Registry::builtin().unwrap();
    assert!(registry.layout_contract(layout).unwrap().is_some());
    let mutations: &[fn(&mut crate::win32_metadata::RawNativeLayoutSet)] = &[
        |l| l.variants[0].fields[0].name.push('x'),
        |l| l.variants[0].fields[1].typ.pointer_depth += 1,
        |l| l.variants[0].declared_size = Some(1),
        |l| l.variants[0].packing = crate::win32_metadata::RawPacking::Explicit(1),
        |l| std::sync::Arc::make_mut(l.evidence.as_mut().unwrap()).metadata_sha256 = "0".repeat(64),
        |l| {
            std::sync::Arc::make_mut(l.evidence.as_mut().unwrap())
                .selector
                .source_fingerprint = "0".repeat(64)
        },
    ];
    for mutate in mutations {
        let mut changed = (**layout).clone();
        mutate(&mut changed);
        assert!(registry.layout_contract(&changed).is_err());
    }
}

#[test]
fn real_aggregate_result_evidence_targets_logical_fields_not_physical_output_cells() {
    let Some(path) = metadata() else { return };
    let raw = metadata_function(&path, "Windows.Win32.System.Threading", "CreateProcessW");
    let registry = Registry::builtin().unwrap();
    for field in 0..4 {
        let target = ResultTarget::AggregateField {
            parameter: 9,
            field,
        };
        assert!(raw_result_target(registry, &raw, target));
        let contract = ResultContract {
            target,
            on_success: ResultPolicy::Undefined {},
            on_failure: ResultPolicy::Undefined {},
            overrides: Vec::new(),
        };
        let effect = FunctionEffect::ResultContract { contract };
        assert_eq!(effect.key(), format!("result:aggregate-field:9:{field}"));
        let encoded = serde_json::to_value(&effect).unwrap();
        assert_eq!(encoded["contract"]["target"]["kind"], "aggregate-field");
        assert!(serde_json::from_value::<FunctionEffect>(encoded).is_ok());
    }
    for target in [
        ResultTarget::AggregateField {
            parameter: 9,
            field: 4,
        },
        ResultTarget::AggregateField {
            parameter: 4,
            field: 0,
        },
        ResultTarget::AggregateField {
            parameter: 99,
            field: 0,
        },
    ] {
        assert!(!raw_result_target(registry, &raw, target));
    }
    let target = ResultTarget::AggregateField {
        parameter: 9,
        field: 0,
    };
    let mut input = raw.clone();
    input.parameters[9].direction = RawDirection::In;
    assert!(!raw_result_target(registry, &input, target));
    let mut indirect = raw;
    indirect.parameters[9].typ.pointer_depth = 2;
    assert!(!raw_result_target(registry, &indirect, target));
}
