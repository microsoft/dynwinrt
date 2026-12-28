// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::*;
#[path = "call_contract_json_tests.rs"]
mod call_contract_json;
#[path = "contract_validation_tests.rs"]
mod validation;

use crate::codegen::win32::{
    ir::{
        AbiType, CallingConvention, Condition, Conversion, Direction, EnumUnderlying,
        InputExpression, InputPredicate, OutputAction, OutputRule, ProjectedOutput, ResourceEffect,
        ReturnShape, RuntimeParameter, RuntimePlan, StringEncoding, SuccessRule, SurfaceParameter,
        SurfaceType, ValueType,
    },
    test_support::{metadata, metadata_function, project_one, semantic},
};
use crate::win32_metadata::{
    RawBaseType, RawBufferSize, RawCallingConvention, RawConstness, RawDirection, RawNamedKind,
    RawStatusSemantics,
};

#[test]
fn win32_call_scoped_com_input_is_not_inferred_from_iunknown() {
    use crate::codegen::win32::{generate_apis_files, generate_apis_py_files, test_support::apis};
    let Some(path) = metadata() else { return };
    for (name, scoped) in [
        ("CoIsHandlerConnected", true),
        ("CoDisconnectObject", false),
    ] {
        let raw = metadata_function(&path, "Windows.Win32.System.Com", name);
        assert_eq!(semantic(&raw).parameters[0].call_scoped_com_input, scoped);
        let container = apis(vec![raw]);
        let (js, _) = generate_apis_files(&container, "@test/runtime/win32");
        let (py, _) = generate_apis_py_files(&container);
        for (source, helper, args) in [
            (
                js.js,
                "DynWin32.comObject(",
                if scoped { "false, true" } else { "false" },
            ),
            (
                py.py,
                "_DynWin32.com_object(",
                if scoped { "False, True" } else { "False" },
            ),
        ] {
            let (_, call) = source
                .split_once(helper)
                .unwrap_or_else(|| panic!("{name}: missing {helper}"));
            assert!(
                call.split_once(", ").unwrap().1.starts_with(&format!(
                    "\"00000000-0000-0000-c000-000000000046\", {args})"
                )),
                "{name}: {call}"
            );
        }
    }
}

#[test]
fn win32_fixed_iid_rejects_missing_or_mismatched_ownership() {
    use crate::codegen::win32::test_support::{
        parameter, project_with_policy, scalar, synthetic_function,
    };
    use crate::win32_metadata::RawType;
    let mut raw = synthetic_function("CreateAntiMoniker");
    raw.namespace = "Windows.Win32.System.Com".into();
    raw.dll = "OLE32.dll".into();
    raw.return_type = scalar(RawScalar::I32);
    raw.return_status = RawStatusSemantics::SignedNonNegativeIsSuccess;
    raw.parameters.push(parameter(
        "ppmk",
        RawType {
            base: RawBaseType::Named {
                namespace: raw.namespace.clone(),
                name: "IMoniker".into(),
                kind: RawNamedKind::ComInterface {
                    iid: "0000000f-0000-0000-c000-000000000046".into(),
                },
            },
            pointer_depth: 1,
            constness: RawConstness::Mutable,
        },
        RawDirection::Out,
    ));
    let registry = Registry::builtin().unwrap();
    assert!(registry.function_policy(&raw).is_err());
    let mut entry = registry.function_entry(&raw).unwrap().clone();
    let project = |entry: &FunctionEntry| {
        project_with_policy(
            &raw,
            &FunctionPolicy {
                entry: Some(entry),
                subsystem: None,
                require_explicit_function_contract: false,
            },
        )
    };
    let projected = project(&entry).unwrap();
    assert!(
        matches!(projected.return_shape, ReturnShape::Object { status: true, outputs, .. }
        if matches!(&outputs[..], [ProjectedOutput { conversion: Conversion::OwnedCom, may_be_unavailable: true, .. }]))
    );
    for ownership in [
        ResultOwnership::OwnedCom { iid: [1; 16] },
        ResultOwnership::Borrowed {},
    ] {
        let FunctionEffect::ResultContract { contract } = &mut entry.contracts[0] else {
            unreachable!()
        };
        contract.on_success = ResultPolicy::delivered(ownership);
        assert!(project(&entry).is_err());
    }
    entry.contracts.clear();
    assert!(project(&entry).is_err());
}

#[test]
fn win32_refiid_factories_hide_only_the_audited_guid() {
    use crate::codegen::win32::{
        generate_apis_files, generate_apis_py_files,
        test_support::{apis, project_with_policy},
    };
    let Some(path) = metadata() else { return };
    let registry = Registry::builtin().unwrap();
    for (namespace, name, field, py_field) in [
        (
            "Windows.Win32.UI.Shell",
            "SHCreateItemFromParsingName",
            "shellItem",
            "shell_item",
        ),
        (
            "Windows.Win32.Graphics.Direct2D",
            "D2D1CreateFactory",
            "factory",
            "factory",
        ),
        (
            "Windows.Win32.Graphics.DirectWrite",
            "DWriteCreateFactory",
            "factory",
            "factory",
        ),
    ] {
        let raw = metadata_function(&path, namespace, name);
        let factory = dynwinrt_win32_contracts::ComFactory::lookup(&raw.dll, name).unwrap();
        let projected = project_one(raw.clone());
        assert_eq!(projected.subsystem, None);
        assert_eq!(projected.parameters.len(), factory.output - 1);
        assert!(matches!(
            projected.inputs[factory.input],
            InputExpression::FixedIid(_)
        ));
        let mut entry = registry.function_entry(&raw).unwrap().clone();
        let project = |raw: &crate::win32_metadata::RawFunction, entry: &FunctionEntry| {
            project_with_policy(
                raw,
                &FunctionPolicy {
                    entry: Some(entry),
                    subsystem: None,
                    require_explicit_function_contract: false,
                },
            )
        };
        let mut drift = raw.clone();
        drift.parameters[factory.input].typ.pointer_depth = 0;
        assert!(project(&drift, &entry).is_err());
        let mut drift = raw.clone();
        drift.parameters[factory.output].typ.pointer_depth = 1;
        assert!(project(&drift, &entry).is_err());
        let FunctionEffect::ResultContract { contract } = &mut entry.contracts[1] else {
            panic!("missing factory result contract")
        };
        contract.on_success = ResultPolicy::delivered(ResultOwnership::OwnedCom { iid: [1; 16] });
        assert!(project(&raw, &entry).is_err());
        entry.contracts.remove(0);
        assert!(project(&raw, &entry).is_err());
        let container = apis(vec![raw]);
        let (js, _) = generate_apis_files(&container, "@test/runtime/win32");
        let (py, _) = generate_apis_py_files(&container);
        assert!(js.dts.contains(&format!("{field}: DynWinRtValue | null")));
        assert!(py.pyi.contains(&format!("{py_field}: _DynComValue | None")));
    }
}

#[test]
fn win32_fixed_iid_factory_contracts() {
    use crate::codegen::win32::{generate_apis_files, generate_apis_py_files, test_support::apis};
    let Some(path) = metadata() else { return };
    let com = "Windows.Win32.System.Com";
    let shell = "Windows.Win32.UI.Shell";
    let mf = "Windows.Win32.Media.MediaFoundation";
    for (namespace, name, index, interface, js_field, py_field) in [
        (
            shell,
            "SHCreateStreamOnFileW",
            2,
            "IStream",
            "stream",
            "stream",
        ),
        (
            shell,
            "SHCreateStreamOnFileEx",
            5,
            "IStream",
            "stream",
            "stream",
        ),
        (com, "CreateBindCtx", 1, "IBindCtx", "bindCtx", "bind_ctx"),
        (
            com,
            "CreateFileMoniker",
            1,
            "IMoniker",
            "moniker",
            "moniker",
        ),
        (
            com,
            "CreateItemMoniker",
            2,
            "IMoniker",
            "moniker",
            "moniker",
        ),
        (
            com,
            "CreateAntiMoniker",
            0,
            "IMoniker",
            "moniker",
            "moniker",
        ),
        (mf, "MFCreateSample", 0, "IMFSample", "sample", "sample"),
        (
            mf,
            "MFCreateMediaType",
            0,
            "IMFMediaType",
            "mediaType",
            "media_type",
        ),
    ] {
        let raw = metadata_function(&path, namespace, name);
        let projected = project_one(raw.clone());
        assert_eq!(
            projected.subsystem,
            (namespace == mf).then_some(Subsystem::MediaFoundation)
        );
        assert_eq!(
            projected.runtime.success_rule,
            SuccessRule::SignedNonNegative
        );
        let output = &projected.runtime.parameters[index];
        assert_eq!(
            (output.abi, output.direction, output.cleanup),
            (AbiType::Pointer, Direction::Out, Cleanup::None)
        );
        let RawBaseType::Named {
            name: native,
            kind: RawNamedKind::ComInterface { iid },
            ..
        } = &raw.parameters[index].typ.base
        else {
            panic!("{name}")
        };
        assert_eq!(native, interface);
        let iid = u128::from_str_radix(&iid.replace('-', ""), 16)
            .unwrap()
            .to_be_bytes();
        let result = projected
            .runtime
            .call_contract
            .result(ResultTarget::Parameter { index })
            .unwrap();
        assert_eq!(
            result.on_success,
            ResultPolicy::delivered(ResultOwnership::OwnedCom { iid })
        );
        assert_eq!(result.on_failure, ResultPolicy::Undefined {});
        match name {
            "CreateBindCtx" => assert_eq!(projected.inputs, [InputExpression::Zero(AbiType::U32)]),
            "SHCreateStreamOnFileEx" => {
                assert!(raw.parameters[4].nullable);
                assert_eq!(projected.inputs[4], InputExpression::NullPointer);
            }
            _ => {}
        }
        let container = apis(vec![raw]);
        let (js, _) = generate_apis_files(&container, "@test/runtime/win32");
        let (py, _) = generate_apis_py_files(&container);
        assert!(js.js.contains("DynWin32.toComObject("));
        assert!(py.py.contains("_DynWin32.to_com_object("));
        assert!(
            js.dts
                .contains(&format!("{js_field}: DynWinRtValue | null")),
            "{}",
            js.dts
        );
        assert!(
            py.pyi.contains(&format!("{py_field}: _DynComValue | None")),
            "{}",
            py.pyi
        );
    }
}

#[test]
fn win32_contracts_are_strict_and_integrity_checked() {
    let registry = Registry::builtin().unwrap();
    let schema: serde_json::Value = serde_json::from_str(SCHEMA).unwrap();
    let dll_pattern = regex::Regex::new(
        schema["$defs"]["functionSelector"]["properties"]["dll"]["pattern"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    for entry in registry.functions.values() {
        assert!(dll_pattern.is_match(&entry.selector.dll), "{}", entry.id);
    }
    for domain in &registry.domains {
        if let DomainPolicy::Subsystem {
            namespace,
            default_dlls,
            ..
        } = domain
        {
            for dll in default_dlls {
                assert!(dll_pattern.is_match(dll), "{namespace}: {dll}");
            }
        }
    }
    assert!(registry.functions.contains_key(&(
        "Windows.Win32.Foundation".into(),
        "Apis".into(),
        "FreeLibrary".into(),
    )));
    assert!(matches!(
        registry
            .type_entry("Windows.Win32.Foundation", "BOOL")
            .unwrap()
            .meaning,
        Some(TypeMeaning::Scalar {
            scalar: RawScalar::Bool32
        })
    ));
    assert!(Registry::load(MANIFEST, &format!("{SCHEMA} "), FILES).is_err());
    let mut changed = FILES.to_vec();
    let altered = format!("{} ", changed[0].1);
    changed[0].1 = &altered;
    assert!(Registry::load(MANIFEST, SCHEMA, &changed).is_err());
    let mut manifest: serde_json::Value = serde_json::from_str(MANIFEST).unwrap();
    manifest["unexpected"] = true.into();
    assert!(Registry::load(&manifest.to_string(), SCHEMA, FILES).is_err());
    for data in [
        r#"{"kind":"callback","body":"anything"}"#,
        r#"{"kind":"borrowed-return","js":"unsafe()"}"#,
        r#"{"kind":"owned-return","cleanup":"arbitraryCleaner"}"#,
        r#"{"kind":"owned-return","cleanup":{"close-handle":null}}"#,
        r#"{"kind":"overlapped-io","runtimeMethod":"beginWhatever"}"#,
        r#"{"kind":"reject-hkey-performance-data","parameter":0}"#,
        r#"{"kind":"hkey-performance-data-count","handleParameter":0,"countParameter":5,"undefinedOn":"more-data"}"#,
        r#"{"kind":"borrowed-predefined-hkey-output","handleParameter":0,"stringParameter":1,"outputParameter":4}"#,
        r#"{"kind":"call-contract","contract":{"outputs":[],"javascript":"unchecked()"} }"#,
    ] {
        assert!(
            serde_json::from_str::<FunctionEffect>(data).is_err(),
            "{data}"
        );
    }
    assert!(
        serde_json::from_str::<TypeMeaning>(r#"{"kind":"handle","typescript":"bigint"}"#).is_err()
    );
    assert!(
        serde_json::from_str::<TypeMeaning>(r#"{"kind":"scalar","scalar":{"u32":null}}"#).is_err()
    );
    assert!(
        serde_json::from_str::<FieldContract>(r#"{"kind":"null-pointer","snippet":"0"}"#).is_err()
    );
    let mut entries = registry.functions.values().cloned().collect::<Vec<_>>();
    entries.push(entries[0].clone());
    assert!(Registry::validate(entries.clone(), Vec::new(), Vec::new()).is_err());
    entries.last_mut().unwrap().id += ".duplicate";
    assert!(Registry::validate(entries, Vec::new(), Vec::new()).is_err());
    let mut one = registry.functions.values().next().unwrap().clone();
    one.contracts.push(one.contracts[0].clone());
    assert!(Registry::validate(vec![one], Vec::new(), Vec::new()).is_err());
}

#[test]
fn win32_contract_text_pins_use_lf_normalization_without_changing_binary_fingerprints() {
    let files = FILES
        .iter()
        .map(|(name, contents)| (*name, contents.replace('\n', "\r\n")))
        .collect::<Vec<_>>();
    let files = files
        .iter()
        .map(|(name, contents)| (*name, contents.as_str()))
        .collect::<Vec<_>>();
    Registry::load(
        &MANIFEST.replace('\n', "\r\n"),
        &SCHEMA.replace('\n', "\r\n"),
        &files,
    )
    .unwrap();
    assert_ne!(sha256(b"native\r\nbytes"), sha256(b"native\nbytes"));
}

#[test]
fn win32_contracts_pin_every_official_selector() {
    let Some(path) = metadata() else {
        return;
    };
    let bytes = std::fs::read(path).unwrap();
    assert_eq!(sha256(&bytes), METADATA_SHA256);
    let index = reader::Index::new(vec![reader::File::new(bytes).unwrap()]);
    let registry = Registry::builtin().unwrap();
    let mut found = BTreeSet::new();
    for definition in index.all() {
        for method in definition.methods() {
            let key = (
                definition.namespace().to_string(),
                definition.name().to_string(),
                method.name().to_string(),
            );
            let Some(entry) = registry.functions.get(&key) else {
                continue;
            };
            assert_eq!(
                method_fingerprint(definition.namespace(), definition.name(), &method),
                entry.selector.source_fingerprint,
                "{}",
                entry.id
            );
            let import = method.impl_map().unwrap();
            assert_eq!(import.import_scope().name(), entry.selector.dll);
            assert_eq!(import.import_name(), entry.selector.entry_point);
            assert!(found.insert(key), "duplicate official declaration");
        }
    }
    assert_eq!(found.len(), registry.functions.len());
    for entry in registry.types.values() {
        assert_eq!(
            type_fingerprint(&index, &entry.selector.namespace, &entry.selector.name),
            entry.selector.source_fingerprint,
            "{}",
            entry.id
        );
    }
}

#[test]
fn win32_subsystem_domain_defaults_preserve_exact_metadata_equivalence() {
    use crate::win32_metadata::{RawFunctionEvidence, function_shape_fingerprint};
    use std::sync::Arc;

    let Some(path) = metadata() else {
        return;
    };
    let registry = Registry::builtin().unwrap();

    // subsystem-policies.json must contain strictly the non-default overrides (0 default Subsystem entries).
    let override_entries: Vec<FunctionEntry> = group(
        FILES
            .iter()
            .find(|(n, _)| *n == "subsystem-policies.json")
            .unwrap()
            .1,
    )
    .unwrap();
    assert_eq!(override_entries.len(), 9);
    assert!(override_entries.iter().all(|entry| {
        entry.contracts.iter().all(|effect| {
            matches!(
                effect,
                FunctionEffect::ManagedLifecycle { .. } | FunctionEffect::SubsystemExempt {}
            )
        })
    }));

    let all_functions = crate::win32_metadata::parse_all_functions(&path).unwrap();
    assert_eq!(all_functions.len(), 18_321);

    let expected_managed = BTreeSet::from([
        ("Windows.Win32.Graphics.GdiPlus", "GdiplusNotificationHook"),
        (
            "Windows.Win32.Graphics.GdiPlus",
            "GdiplusNotificationUnhook",
        ),
        ("Windows.Win32.Graphics.GdiPlus", "GdiplusShutdown"),
        ("Windows.Win32.Graphics.GdiPlus", "GdiplusStartup"),
        ("Windows.Win32.Media.MediaFoundation", "MFShutdown"),
        ("Windows.Win32.Media.MediaFoundation", "MFStartup"),
        ("Windows.Win32.Networking.WinSock", "WSACleanup"),
        ("Windows.Win32.Networking.WinSock", "WSAStartup"),
    ]);
    let expected_exempt = BTreeSet::from([("Windows.Win32.Networking.WinSock", "WSAGetLastError")]);
    let expected_domains = BTreeMap::from([
        (
            "Windows.Win32.Graphics.GdiPlus",
            (Subsystem::GdiPlus, 625usize),
        ),
        (
            "Windows.Win32.Media.MediaFoundation",
            (Subsystem::MediaFoundation, 243usize),
        ),
        (
            "Windows.Win32.Networking.WinSock",
            (Subsystem::Winsock, 200usize),
        ),
    ]);

    let mut seen_managed = BTreeSet::new();
    let mut seen_exempt = BTreeSet::new();
    let mut default_counts = BTreeMap::<&str, usize>::new();
    let mut sample_per_domain = BTreeMap::<&str, RawFunction>::new();
    let mut display_dxva2_count = 0usize;
    let mut wfp_fwpuclnt_count = 0usize;
    let mut mfplat_upper_count = 0usize;

    for raw in &all_functions {
        let key = (raw.namespace.as_str(), raw.name.as_str());
        if let Some(&(expected_subsystem, _)) = expected_domains.get(raw.namespace.as_str()) {
            if expected_managed.contains(&key) {
                let err = registry.function_policy(raw).err().unwrap_or_else(|| {
                    panic!(
                        "managed-lifecycle function {}::{} must remain blocked",
                        raw.namespace, raw.name
                    )
                });
                assert!(err.contains("lifecycle"), "{key:?}: {err}");
                assert!(seen_managed.insert(key));
            } else if expected_exempt.contains(&key) {
                let policy = registry.function_policy(raw).unwrap();
                assert_eq!(policy.subsystem, None, "{key:?} must remain exempt");
                assert!(seen_exempt.insert(key));
            } else {
                let policy = registry.function_policy(raw).unwrap_or_else(|err| {
                    panic!(
                        "default subsystem function {}::{} ({}) failed: {err}",
                        raw.namespace, raw.name, raw.dll
                    )
                });
                assert_eq!(policy.subsystem, Some(expected_subsystem), "{key:?}");
                assert_eq!(
                    policy.require_explicit_function_contract,
                    expected_subsystem == Subsystem::GdiPlus,
                    "{key:?}"
                );
                *default_counts
                    .entry(
                        expected_domains
                            .get_key_value(raw.namespace.as_str())
                            .unwrap()
                            .0,
                    )
                    .or_default() += 1;
                if raw.dll == "MFPlat.DLL" {
                    mfplat_upper_count += 1;
                }
                sample_per_domain
                    .entry(
                        expected_domains
                            .get_key_value(raw.namespace.as_str())
                            .unwrap()
                            .0,
                    )
                    .or_insert_with(|| raw.clone());
            }
        } else {
            // Non-subsystem namespaces sharing DLL names (dxva2.dll, fwpuclnt.dll) must stay unaffected.
            if raw.namespace == "Windows.Win32.Devices.Display"
                && raw.dll.eq_ignore_ascii_case("dxva2.dll")
            {
                let policy = registry.function_policy(raw).unwrap();
                assert_eq!(policy.subsystem, None);
                display_dxva2_count += 1;
            } else if raw.namespace == "Windows.Win32.NetworkManagement.WindowsFilteringPlatform"
                && raw.dll.eq_ignore_ascii_case("fwpuclnt.dll")
            {
                let policy = registry.function_policy(raw).unwrap();
                assert_eq!(policy.subsystem, None);
                wfp_fwpuclnt_count += 1;
            }
        }
    }

    assert_eq!(seen_managed, expected_managed);
    assert_eq!(seen_exempt, expected_exempt);
    for (namespace, (_, expected_count)) in &expected_domains {
        assert_eq!(
            default_counts.get(namespace).copied().unwrap_or(0),
            *expected_count,
            "{namespace}"
        );
    }
    assert_eq!(mfplat_upper_count, 2);
    assert_eq!(display_dxva2_count, 32);
    assert_eq!(wfp_fwpuclnt_count, 188);

    // Any function in a subsystem namespace from an unlisted DLL must still fail closed.
    for (namespace, mut sample) in sample_per_domain {
        sample.dll = "UnlistedSubsystem.dll".into();
        let mut selector = sample.evidence.as_ref().unwrap().selector.clone();
        selector.dll = sample.dll.clone();
        sample.evidence = Some(Arc::new(RawFunctionEvidence {
            selector,
            metadata_sha256: METADATA_SHA256.into(),
            shape_fingerprint: function_shape_fingerprint(&sample),
        }));
        assert_eq!(
            registry.function_policy(&sample).err().unwrap(),
            "win32.missing-subsystem-evidence",
            "{namespace} unlisted DLL must fail closed"
        );
    }
}

#[test]
fn win32_contract_drift_and_forged_facts_fail_closed() {
    let Some(path) = metadata() else {
        return;
    };
    let raw = crate::win32_metadata::parse_apis(&path, "Windows.Win32.System.Registry", "Apis")
        .unwrap()
        .functions
        .into_iter()
        .find(|f| f.name == "RegOpenKeyExW")
        .unwrap();
    let registry = Registry::builtin().unwrap();
    registry.function_policy(&raw).unwrap();
    let key = (
        raw.namespace.clone(),
        raw.container.clone(),
        raw.name.clone(),
    );
    let entry = registry.function_entry(&raw).unwrap().clone();
    let mutations: &[fn(&mut FunctionSelector)] = &[
        |s| s.namespace.push('x'),
        |s| s.container.push('x'),
        |s| s.name.push('x'),
        |s| s.dll.push('x'),
        |s| s.entry_point.push('x'),
        |s| s.calling_convention.push('x'),
        |s| s.architectures = 1,
        |s| s.source_fingerprint = "0".repeat(64),
    ];
    for mutation in mutations {
        let mut entry = entry.clone();
        mutation(&mut entry.selector);
        let changed = Registry {
            functions: BTreeMap::from([(key.clone(), entry)]),
            types: BTreeMap::new(),
            domains: Vec::new(),
        };
        assert!(changed.function_policy(&raw).is_err());
    }

    let mutations: &[fn(&mut RawFunction)] = &[
        |f| f.parameters[0].nullable = true,
        |f| f.parameters[0].typ.pointer_depth = 1,
        |f| f.parameters[1].typ.constness = crate::win32_metadata::RawConstness::Mutable,
        |f| f.parameters[1].direction = crate::win32_metadata::RawDirection::Out,
        |f| f.parameters[4].free_with = Some("CloseHandle".into()),
        |f| f.supports_last_error = !f.supports_last_error,
        |f| f.evidence = None,
    ];
    for mutation in mutations {
        let mut changed = raw.clone();
        mutation(&mut changed);
        assert!(registry.function_policy(&changed).is_err());
    }
    let mut forged = entry;
    forged.contracts = vec![FunctionEffect::OwnedOutput {
        parameter: 0,
        cleanup: Cleanup::RegCloseKey,
    }];
    let changed = Registry {
        functions: BTreeMap::from([(key, forged)]),
        types: BTreeMap::new(),
        domains: Vec::new(),
    };
    assert!(changed.function_policy(&raw).is_err());
}

#[test]
fn win32_free_library_has_a_consuming_hmodule_abi_and_ordered_bool_result() {
    let Some(path) = metadata() else {
        return;
    };
    let raw = metadata_function(&path, "Windows.Win32.Foundation", "FreeLibrary");
    assert_eq!(raw.calling_convention, RawCallingConvention::System);
    assert!(raw.architectures.x86 && raw.architectures.x64 && raw.architectures.arm64);
    assert!(!raw.variadic);
    assert!(raw.supports_last_error);
    assert_eq!(raw.return_status, RawStatusSemantics::None);
    assert_eq!(raw.return_type.base, RawBaseType::Scalar(RawScalar::Bool32));
    let [module] = raw.parameters.as_slice() else {
        panic!("FreeLibrary takes one HMODULE")
    };
    assert_eq!(module.name, "hLibModule");
    assert_eq!(module.direction, RawDirection::In);
    assert_eq!(module.typ.pointer_depth, 0);
    assert!(!module.nullable && !module.reserved);
    assert!(
        matches!(&module.typ.base, RawBaseType::Named { namespace, name, kind:RawNamedKind::Handle { cleanup:Some(cleanup) } }
        if namespace == "Windows.Win32.Foundation" && name == "HMODULE" && cleanup == "FreeLibrary")
    );

    let projected = project_one(raw);
    assert_eq!(projected.metadata_name, "FreeLibrary");
    assert_eq!(projected.js_name, "freeLibrary");
    assert_eq!(projected.unicode_alias, None);
    assert_eq!(projected.subsystem, None);
    assert_eq!(
        projected.runtime.call_contract,
        CallContract::defaults(&projected.runtime.signature_shape(64))
    );
    assert_eq!(
        projected.parameters,
        vec![surface(
            "hLibModule",
            SurfaceType::ManagedResource(Some("HMODULE".into())),
            false,
            None
        )]
    );
    assert_eq!(
        projected.inputs,
        vec![InputExpression::Surface {
            parameter_index: 0,
            conversion: Conversion::ResourceInput(Cleanup::FreeLibrary),
        }]
    );
    let mut module = slot(
        AbiType::Handle,
        Direction::In,
        false,
        Cleanup::None,
        Cleanup::FreeLibrary,
    );
    module.consumes_resource = true;
    assert_eq!(
        projected.runtime,
        RuntimePlan {
            dll: "KERNEL32.dll".into(),
            entry_point: "FreeLibrary".into(),
            parameters: vec![module],
            return_abi: Some(AbiType::Bool32),
            return_aggregate: None,
            return_cleanup: Cleanup::None,
            success_rule: SuccessRule::ReturnNonZero,
            capture_last_error: true,
            calling_convention: CallingConvention::System,
            call_contract: projected.runtime.call_contract.clone(),
        }
    );
    assert_eq!(
        projected.return_shape,
        ReturnShape::Object {
            status: false,
            return_may_be_unavailable: false,
            return_value: Some((SurfaceType::Boolean, Conversion::Boolean)),
            outputs: Vec::new(),
            last_error: true,
        }
    );
}

#[test]
fn win32_registry_abis_keep_ownership_counts_and_status_validity_explicit() {
    let Some(path) = metadata() else {
        return;
    };
    let raw =
        crate::win32_metadata::parse_apis(&path, "Windows.Win32.System.Registry", "Apis").unwrap();
    for (suffix, encoding, conversion) in [
        ("A", StringEncoding::Ansi, Conversion::AnsiString),
        ("W", StringEncoding::Wide, Conversion::WideString),
    ] {
        let open = raw
            .functions
            .iter()
            .find(|f| f.name == format!("RegOpenKeyEx{suffix}"))
            .unwrap();
        assert_eq!(
            open.parameters
                .iter()
                .map(|p| p.direction)
                .collect::<Vec<_>>(),
            [
                RawDirection::In,
                RawDirection::In,
                RawDirection::In,
                RawDirection::In,
                RawDirection::Out
            ]
        );
        assert_eq!(
            open.parameters
                .iter()
                .map(|p| p.typ.pointer_depth)
                .collect::<Vec<_>>(),
            [0, 0, 0, 0, 1]
        );
        assert_eq!(open.parameters[1].typ.constness, RawConstness::Const);
        assert!(open.parameters[1].nullable);
        assert_eq!(open.return_status, RawStatusSemantics::ZeroIsSuccess);
        let native = semantic(open);
        assert_eq!(native.return_abi, Some(AbiType::U32));
        assert_eq!(native.success_rule, SuccessRule::ReturnZero);
        assert_eq!(native.parameters[4].cleanup, Cleanup::RegCloseKey);
        assert_eq!(native.parameters[1].typ, ValueType::StringPointer(encoding));
        let open = project_one(open.clone());
        assert_eq!(
            open.parameters,
            vec![
                surface("hKey", SurfaceType::Handle("HKEY".into()), false, None),
                surface("subKey", SurfaceType::String(encoding), true, None),
                surface("ulOptions", SurfaceType::Number, false, None),
                surface(
                    "samDesired",
                    SurfaceType::Enum("REG_SAM_FLAGS".into()),
                    false,
                    None
                ),
            ]
        );
        assert_eq!(
            open.inputs,
            vec![
                InputExpression::Surface {
                    parameter_index: 0,
                    conversion: Conversion::Handle
                },
                InputExpression::Surface {
                    parameter_index: 1,
                    conversion
                },
                InputExpression::Surface {
                    parameter_index: 2,
                    conversion: Conversion::U32
                },
                InputExpression::Surface {
                    parameter_index: 3,
                    conversion: Conversion::U32Flags
                },
            ]
        );
        assert_eq!(
            open.runtime.parameters,
            vec![
                slot(
                    AbiType::Handle,
                    Direction::In,
                    false,
                    Cleanup::None,
                    Cleanup::RegCloseKey
                ),
                slot(
                    AbiType::Pointer,
                    Direction::In,
                    true,
                    Cleanup::None,
                    Cleanup::None
                ),
                slot(
                    AbiType::U32,
                    Direction::In,
                    false,
                    Cleanup::None,
                    Cleanup::None
                ),
                slot(
                    AbiType::U32,
                    Direction::In,
                    false,
                    Cleanup::None,
                    Cleanup::None
                ),
                slot(
                    AbiType::Handle,
                    Direction::Out,
                    false,
                    Cleanup::RegCloseKey,
                    Cleanup::None
                ),
            ]
        );
        assert_status_plan(&open.runtime, &format!("RegOpenKeyEx{suffix}"));
        assert_eq!(
            open.return_shape,
            ReturnShape::Object {
                status: true,
                return_may_be_unavailable: false,
                return_value: None,
                outputs: vec![ProjectedOutput {
                    name: "key".into(),
                    output_index: 0,
                    typ: SurfaceType::ResourceOrHandle(Some("HKEY".into())),
                    conversion: Conversion::ResourceOrHandle,
                    may_be_unavailable: true,
                }],
                last_error: false,
            }
        );
        assert_eq!(
            native.call_contract,
            CallContract {
                outputs: vec![OutputRule {
                    parameter: 4,
                    when: Condition {
                        inputs: vec![
                            InputPredicate::HandleIn {
                                parameter: 0,
                                values: vec![
                                    -2147483648,
                                    -2147483647,
                                    -2147483646,
                                    -2147483645,
                                    -2147483644,
                                    -2147483643,
                                    -2147483642,
                                    -2147483568,
                                    -2147483552,
                                ],
                            },
                            InputPredicate::NullOrEmpty {
                                parameter: 1,
                                element_width: if encoding == StringEncoding::Wide {
                                    2
                                } else {
                                    1
                                },
                            },
                        ],
                        return_value: None,
                        ..Condition::default()
                    },
                    action: OutputAction::AliasInput { parameter: 0 },
                }],
                resource_effects: Vec::new(),
                ..CallContract::default()
            }
        );
        assert_eq!(
            native
                .call_contract
                .upgrade_metadata(&open.runtime.signature_shape(64))
                .unwrap(),
            open.runtime.call_contract
        );

        let query = raw
            .functions
            .iter()
            .find(|f| f.name == format!("RegQueryValueEx{suffix}"))
            .unwrap();
        assert_eq!(
            query
                .parameters
                .iter()
                .map(|p| p.direction)
                .collect::<Vec<_>>(),
            [
                RawDirection::In,
                RawDirection::In,
                RawDirection::In,
                RawDirection::Out,
                RawDirection::Out,
                RawDirection::InOut
            ]
        );
        assert_eq!(
            query
                .parameters
                .iter()
                .map(|p| p.typ.pointer_depth)
                .collect::<Vec<_>>(),
            [0, 0, 1, 1, 1, 1]
        );
        assert!(
            query.parameters[2].reserved
                && query.parameters[4].nullable
                && query.parameters[5].nullable
        );
        let buffer = query.parameters[4].buffer.as_ref().unwrap();
        assert_eq!(buffer.size, RawBufferSize::ByteCountParam(5));
        assert_eq!(buffer.element.base, RawBaseType::Scalar(RawScalar::U8));
        assert_eq!(buffer.element.pointer_depth, 0);
        let native = semantic(query);
        assert!(
            matches!(&native.parameters[3].typ, ValueType::Enum { name, underlying: EnumUnderlying::U32, .. } if name == "REG_VALUE_TYPE")
        );
        let query = project_one(query.clone());
        assert_eq!(
            query.parameters,
            vec![
                surface("hKey", SurfaceType::Handle("HKEY".into()), false, None),
                surface("valueName", SurfaceType::String(encoding), true, None),
                surface("data", SurfaceType::Buffer, true, Some(1)),
            ]
        );
        assert_eq!(
            query.inputs,
            vec![
                InputExpression::Surface {
                    parameter_index: 0,
                    conversion: Conversion::Handle
                },
                InputExpression::Surface {
                    parameter_index: 1,
                    conversion
                },
                InputExpression::NullPointer,
                InputExpression::Surface {
                    parameter_index: 2,
                    conversion: Conversion::DataPointer
                },
                InputExpression::BufferLength {
                    parameter_index: 2,
                    divisor: 1,
                    abi: AbiType::U32
                },
            ]
        );
        assert_eq!(
            query.runtime.parameters,
            vec![
                slot(
                    AbiType::Handle,
                    Direction::In,
                    false,
                    Cleanup::None,
                    Cleanup::RegCloseKey
                ),
                slot(
                    AbiType::Pointer,
                    Direction::In,
                    true,
                    Cleanup::None,
                    Cleanup::None
                ),
                slot(
                    AbiType::Pointer,
                    Direction::In,
                    true,
                    Cleanup::None,
                    Cleanup::None
                ),
                slot(
                    AbiType::U32,
                    Direction::Out,
                    false,
                    Cleanup::None,
                    Cleanup::None
                ),
                slot(
                    AbiType::Pointer,
                    Direction::In,
                    true,
                    Cleanup::None,
                    Cleanup::None
                ),
                slot(
                    AbiType::U32,
                    Direction::InOut,
                    false,
                    Cleanup::None,
                    Cleanup::None
                ),
            ]
        );
        assert_status_plan(&query.runtime, &format!("RegQueryValueEx{suffix}"));
        assert_eq!(
            query.return_shape,
            ReturnShape::Object {
                status: true,
                return_may_be_unavailable: false,
                return_value: None,
                last_error: false,
                outputs: vec![
                    ProjectedOutput {
                        name: "type".into(),
                        output_index: 0,
                        typ: SurfaceType::Enum("REG_VALUE_TYPE".into()),
                        conversion: Conversion::Number,
                        may_be_unavailable: false,
                    },
                    ProjectedOutput {
                        name: "dataSize".into(),
                        output_index: 1,
                        typ: SurfaceType::Number,
                        conversion: Conversion::Number,
                        may_be_unavailable: true,
                    },
                ],
            }
        );
        assert_eq!(
            native.call_contract,
            CallContract {
                outputs: vec![OutputRule {
                    parameter: 5,
                    when: Condition {
                        inputs: vec![InputPredicate::BitsIn {
                            parameter: 0,
                            mask: 0xffff_ffff,
                            values: vec![0x8000_0004],
                        }],
                        return_value: Some(234),
                        ..Condition::default()
                    },
                    action: OutputAction::Unavailable {},
                }],
                resource_effects: Vec::new(),
                ..CallContract::default()
            }
        );
        assert_eq!(
            native
                .call_contract
                .upgrade_metadata(&query.runtime.signature_shape(64))
                .unwrap(),
            query.runtime.call_contract
        );
        for function in [&open, &query] {
            assert_eq!(function.subsystem, None);
            assert_eq!(function.unicode_alias.is_some(), suffix == "W");
        }
    }
}

#[test]
fn win32_registry_base_open_and_get_value_use_exact_native_output_rules() {
    let Some(path) = metadata() else {
        return;
    };
    let raw =
        crate::win32_metadata::parse_apis(&path, "Windows.Win32.System.Registry", "Apis").unwrap();
    for (suffix, encoding, width) in [
        ("A", StringEncoding::Ansi, 1),
        ("W", StringEncoding::Wide, 2),
    ] {
        let open = raw
            .functions
            .iter()
            .find(|f| f.name == format!("RegOpenKey{suffix}"))
            .unwrap();
        assert_eq!(open.parameters.len(), 3);
        assert_eq!(open.parameters[0].direction, RawDirection::In);
        assert_eq!(open.parameters[0].typ.pointer_depth, 0);
        assert!(open.parameters[1].nullable);
        assert_eq!(open.parameters[1].typ.constness, RawConstness::Const);
        assert_eq!(open.parameters[2].direction, RawDirection::Out);
        assert_eq!(open.parameters[2].typ.pointer_depth, 1);
        let native = semantic(open);
        assert_eq!(native.parameters[0].resource_cleanup, Cleanup::RegCloseKey);
        assert_eq!(native.parameters[1].typ, ValueType::StringPointer(encoding));
        assert_eq!(native.parameters[2].cleanup, Cleanup::RegCloseKey);
        assert_eq!(
            native.call_contract,
            CallContract {
                outputs: vec![OutputRule {
                    parameter: 2,
                    when: Condition {
                        inputs: vec![InputPredicate::NullOrEmpty {
                            parameter: 1,
                            element_width: width,
                        }],
                        return_value: None,
                        ..Condition::default()
                    },
                    action: OutputAction::AliasInput { parameter: 0 },
                }],
                resource_effects: Vec::new(),
                ..CallContract::default()
            }
        );
        let projected = project_one(open.clone());
        assert_eq!(projected.parameters.len(), 2);
        assert_eq!(
            projected.runtime.parameters[2].cleanup,
            Cleanup::RegCloseKey
        );
        assert_eq!(
            projected.runtime.call_contract,
            native
                .call_contract
                .upgrade_metadata(&projected.runtime.signature_shape(64))
                .unwrap()
        );
        assert_status_plan(&projected.runtime, &format!("RegOpenKey{suffix}"));
        assert_eq!(
            projected.return_shape,
            ReturnShape::Object {
                status: true,
                return_may_be_unavailable: false,
                return_value: None,
                outputs: vec![ProjectedOutput {
                    name: "key".into(),
                    output_index: 0,
                    typ: SurfaceType::ResourceOrHandle(Some("HKEY".into())),
                    conversion: Conversion::ResourceOrHandle,
                    may_be_unavailable: true,
                }],
                last_error: false,
            }
        );

        let get = raw
            .functions
            .iter()
            .find(|f| f.name == format!("RegGetValue{suffix}"))
            .unwrap();
        assert_eq!(get.parameters.len(), 7);
        assert_eq!(get.parameters[5].direction, RawDirection::Out);
        assert_eq!(get.parameters[5].typ.pointer_depth, 1);
        assert_eq!(
            get.parameters[5].buffer.as_ref().unwrap().size,
            RawBufferSize::ByteCountParam(6)
        );
        assert_eq!(get.parameters[6].direction, RawDirection::InOut);
        assert_eq!(get.parameters[6].typ.pointer_depth, 1);
        assert_eq!(
            get.parameters[6].typ.base,
            RawBaseType::Scalar(RawScalar::U32)
        );
        assert!(get.parameters[5].nullable && get.parameters[6].nullable);
        let native = semantic(get);
        assert_eq!(
            native.call_contract,
            CallContract {
                outputs: vec![OutputRule {
                    parameter: 6,
                    when: Condition {
                        inputs: vec![InputPredicate::BitsIn {
                            parameter: 0,
                            mask: 0xffff_ffff,
                            values: vec![0x8000_0004],
                        }],
                        return_value: Some(234),
                        ..Condition::default()
                    },
                    action: OutputAction::Unavailable {},
                }],
                resource_effects: Vec::new(),
                ..CallContract::default()
            }
        );
        let projected = project_one(get.clone());
        assert_eq!(projected.parameters.len(), 5);
        assert_eq!(
            projected.runtime.call_contract,
            native
                .call_contract
                .upgrade_metadata(&projected.runtime.signature_shape(64))
                .unwrap()
        );
        assert_eq!(projected.runtime.parameters[6].abi, AbiType::U32);
        assert_eq!(projected.runtime.parameters[6].direction, Direction::InOut);
        assert_eq!(
            projected.inputs[3],
            InputExpression::Surface {
                parameter_index: 3,
                conversion: Conversion::U32Flags
            }
        );
        assert_eq!(
            projected.inputs[5],
            InputExpression::BufferLength {
                parameter_index: 4,
                divisor: 1,
                abi: AbiType::U32
            }
        );
        assert_status_plan(&projected.runtime, &format!("RegGetValue{suffix}"));
        let ReturnShape::Object { outputs, .. } = &projected.return_shape else {
            panic!("native status and output slots")
        };
        assert_eq!(outputs.len(), 2);
        assert!(!outputs[0].may_be_unavailable);
        assert_eq!(
            outputs[1],
            ProjectedOutput {
                name: "dataSize".into(),
                output_index: 1,
                typ: SurfaceType::Number,
                conversion: Conversion::Number,
                may_be_unavailable: true,
            }
        );
    }
}

#[test]
fn win32_file_completion_modes_declare_shared_native_resource_state() {
    let Some(path) = metadata() else {
        return;
    };
    let raw = metadata_function(
        &path,
        "Windows.Win32.Storage.FileSystem",
        "SetFileCompletionNotificationModes",
    );
    assert_eq!(raw.parameters.len(), 2);
    assert_eq!(raw.parameters[0].direction, RawDirection::In);
    assert_eq!(raw.parameters[0].typ.pointer_depth, 0);
    assert_eq!(raw.parameters[1].direction, RawDirection::In);
    assert_eq!(raw.parameters[1].typ.pointer_depth, 0);
    assert_eq!(
        raw.parameters[1].typ.base,
        RawBaseType::Scalar(RawScalar::U8)
    );
    assert_eq!(raw.return_type.base, RawBaseType::Scalar(RawScalar::Bool32));
    assert!(raw.supports_last_error);
    let native = semantic(&raw);
    assert_eq!(native.parameters[0].cleanup, Cleanup::None);
    assert_eq!(native.parameters[0].resource_cleanup, Cleanup::CloseHandle);
    assert!(!native.parameters[0].consumes_resource);
    assert_eq!(
        native.call_contract,
        CallContract {
            outputs: Vec::new(),
            resource_effects: vec![ResourceEffect::AddFileCompletionModes {
                handle_parameter: 0,
                flags_parameter: 1,
            }],
            ..CallContract::default()
        }
    );
    let projected = project_one(raw);
    assert_eq!(
        projected.runtime.call_contract,
        native
            .call_contract
            .upgrade_metadata(&projected.runtime.signature_shape(64))
            .unwrap()
    );
    assert_eq!(projected.runtime.return_abi, Some(AbiType::Bool32));
    assert_eq!(projected.runtime.success_rule, SuccessRule::ReturnNonZero);
    assert!(projected.runtime.capture_last_error);
    assert_eq!(
        projected.inputs,
        [
            InputExpression::Surface {
                parameter_index: 0,
                conversion: Conversion::Handle
            },
            InputExpression::Surface {
                parameter_index: 1,
                conversion: Conversion::U8
            },
        ]
    );
    assert_eq!(
        projected.return_shape,
        ReturnShape::Object {
            status: false,
            return_may_be_unavailable: false,
            return_value: Some((SurfaceType::Boolean, Conversion::Boolean)),
            outputs: Vec::new(),
            last_error: true,
        }
    );
}

#[test]
fn expanded_cleanup_contracts_unlock_winsock_find_token_gdi_memory_cert_and_window_apis() {
    let Some(path) = metadata() else {
        return;
    };

    // WinSock: socket/accept/WSASocketW inherit Subsystem::Winsock, return owned
    // CloseSocket resources with ReturnValidSocket (accepting valid socket 0 and
    // rejecting INVALID_SOCKET), and closesocket uses ReturnZero + ConsumedInput(CloseSocket).
    for name in ["socket", "accept", "WSASocketA", "WSASocketW"] {
        let raw = metadata_function(&path, "Windows.Win32.Networking.WinSock", name);
        let projected = project_one(raw);
        assert_eq!(projected.subsystem, Some(Subsystem::Winsock), "{name}");
        assert_eq!(
            projected.runtime.return_cleanup,
            Cleanup::CloseSocket,
            "{name}"
        );
        assert_eq!(
            projected.runtime.success_rule,
            SuccessRule::ReturnValidSocket,
            "{name}"
        );
    }
    let closesocket = project_one(metadata_function(
        &path,
        "Windows.Win32.Networking.WinSock",
        "closesocket",
    ));
    assert_eq!(closesocket.subsystem, Some(Subsystem::Winsock));
    assert_eq!(closesocket.runtime.success_rule, SuccessRule::ReturnZero);
    assert!(closesocket.runtime.parameters[0].consumes_resource);
    assert_eq!(
        closesocket.runtime.parameters[0].resource_cleanup,
        Cleanup::CloseSocket
    );

    // Directory enumeration: FindFirstFileW -> FindNextFileW -> FindClose all agree on FindClose.
    let find_first = project_one(metadata_function(
        &path,
        "Windows.Win32.Storage.FileSystem",
        "FindFirstFileW",
    ));
    assert_eq!(find_first.runtime.return_cleanup, Cleanup::FindClose);
    assert_eq!(
        find_first.runtime.success_rule,
        SuccessRule::ReturnValidHandle
    );
    let find_next = project_one(metadata_function(
        &path,
        "Windows.Win32.Storage.FileSystem",
        "FindNextFileW",
    ));
    assert!(!find_next.runtime.parameters[0].consumes_resource);
    assert_eq!(
        find_next.runtime.parameters[0].resource_cleanup,
        Cleanup::FindClose
    );
    let find_close = project_one(metadata_function(
        &path,
        "Windows.Win32.Storage.FileSystem",
        "FindClose",
    ));
    assert!(find_close.runtime.parameters[0].consumes_resource);
    assert_eq!(
        find_close.runtime.parameters[0].resource_cleanup,
        Cleanup::FindClose
    );

    // Security / Token: OpenProcessToken & OpenThreadToken produce owned CloseHandle outputs.
    for (name, out_index) in [("OpenProcessToken", 2), ("OpenThreadToken", 3)] {
        let projected = project_one(metadata_function(
            &path,
            "Windows.Win32.System.Threading",
            name,
        ));
        assert_eq!(
            projected.runtime.parameters[out_index].cleanup,
            Cleanup::CloseHandle,
            "{name}"
        );
        assert_eq!(
            projected.runtime.parameters[out_index].direction,
            Direction::Out,
            "{name}"
        );
    }

    // GDI: CreateCompatibleDC returns DeleteDC; CreateCompatibleBitmap borrows DeleteDC HDC
    // and returns DeleteObject HBITMAP; DeleteDC/DeleteObject consume their exact cleanups;
    // GetDC remains borrowed (no regression).
    let create_dc = project_one(metadata_function(
        &path,
        "Windows.Win32.Graphics.Gdi",
        "CreateCompatibleDC",
    ));
    assert_eq!(create_dc.runtime.return_cleanup, Cleanup::DeleteDC);
    let create_bmp = project_one(metadata_function(
        &path,
        "Windows.Win32.Graphics.Gdi",
        "CreateCompatibleBitmap",
    ));
    assert_eq!(
        create_bmp.runtime.parameters[0].resource_cleanup,
        Cleanup::DeleteDC
    );
    assert_eq!(create_bmp.runtime.return_cleanup, Cleanup::DeleteObject);
    let delete_dc = project_one(metadata_function(
        &path,
        "Windows.Win32.Graphics.Gdi",
        "DeleteDC",
    ));
    assert!(delete_dc.runtime.parameters[0].consumes_resource);
    assert_eq!(
        delete_dc.runtime.parameters[0].resource_cleanup,
        Cleanup::DeleteDC
    );
    let delete_obj = project_one(metadata_function(
        &path,
        "Windows.Win32.Graphics.Gdi",
        "DeleteObject",
    ));
    assert!(delete_obj.runtime.parameters[0].consumes_resource);
    assert_eq!(
        delete_obj.runtime.parameters[0].resource_cleanup,
        Cleanup::DeleteObject
    );
    let get_dc = project_one(metadata_function(
        &path,
        "Windows.Win32.Graphics.Gdi",
        "GetDC",
    ));
    assert_eq!(get_dc.runtime.return_cleanup, Cleanup::None);

    // Memory-mapped files: CreateFileMappingW -> MapViewOfFile -> UnmapViewOfFile.
    let mapping = project_one(metadata_function(
        &path,
        "Windows.Win32.System.Memory",
        "CreateFileMappingW",
    ));
    assert_eq!(mapping.runtime.return_cleanup, Cleanup::CloseHandle);
    let map_view = project_one(metadata_function(
        &path,
        "Windows.Win32.System.Memory",
        "MapViewOfFile",
    ));
    assert_eq!(map_view.runtime.return_cleanup, Cleanup::UnmapViewOfFile);
    let unmap_view = project_one(metadata_function(
        &path,
        "Windows.Win32.System.Memory",
        "UnmapViewOfFile",
    ));
    assert!(unmap_view.runtime.parameters[0].consumes_resource);
    assert_eq!(
        unmap_view.runtime.parameters[0].resource_cleanup,
        Cleanup::UnmapViewOfFile
    );

    // Certificates: CertOpenSystemStoreW returns an owned CertCloseStore resource;
    // direct flat CertCloseStore is intentionally omitted so callers always close via
    // resource.close() -> CertCloseStore(handle, 0) without unsafe CHECK/FORCE flags.
    let cert_open = project_one(metadata_function(
        &path,
        "Windows.Win32.Security.Cryptography",
        "CertOpenSystemStoreW",
    ));
    assert_eq!(cert_open.runtime.return_cleanup, Cleanup::CertCloseStore);
    let cert_close = metadata_function(
        &path,
        "Windows.Win32.Security.Cryptography",
        "CertCloseStore",
    );
    assert!(
        crate::codegen::win32::validate_function(&cert_close)
            .unwrap_err()
            .contains("DynWin32Resource.close()")
    );

    // Icon: CopyIcon/DestroyIcon use owned DestroyIcon resources; general safe HWND
    // ownership (CreateWindowExW/DestroyWindow) remains withheld until parent/child
    // invalidation trees are modeled.
    let create_wnd = project_one(metadata_function(
        &path,
        "Windows.Win32.UI.WindowsAndMessaging",
        "CreateWindowExW",
    ));
    assert_eq!(create_wnd.runtime.return_cleanup, Cleanup::None);
    let destroy_wnd = project_one(metadata_function(
        &path,
        "Windows.Win32.UI.WindowsAndMessaging",
        "DestroyWindow",
    ));
    assert!(!destroy_wnd.runtime.parameters[0].consumes_resource);
    let copy_icon = project_one(metadata_function(
        &path,
        "Windows.Win32.UI.WindowsAndMessaging",
        "CopyIcon",
    ));
    assert_eq!(copy_icon.runtime.return_cleanup, Cleanup::DestroyIcon);
    let ui = "Windows.Win32.UI.WindowsAndMessaging";
    let stock = project_one(metadata_function(&path, ui, "LoadIconW"));
    assert_eq!(stock.runtime.return_cleanup, Cleanup::None);
    let menu = project_one(metadata_function(&path, ui, "CreatePopupMenu"));
    assert_eq!(menu.runtime.return_cleanup, Cleanup::DestroyMenu);
    assert!(menu.runtime.capture_last_error);
    let destroy_menu = project_one(metadata_function(&path, ui, "DestroyMenu"));
    assert!(destroy_menu.runtime.parameters[0].consumes_resource);
    assert_eq!(
        destroy_menu.runtime.parameters[0].resource_cleanup,
        Cleanup::DestroyMenu
    );
    let destroy_icon = project_one(metadata_function(
        &path,
        "Windows.Win32.UI.WindowsAndMessaging",
        "DestroyIcon",
    ));
    assert!(destroy_icon.runtime.parameters[0].consumes_resource);
    assert_eq!(
        destroy_icon.runtime.parameters[0].resource_cleanup,
        Cleanup::DestroyIcon
    );

    // Uncontracted HCERTSTORE returns remain fail-closed.
    let uncontracted_cert = metadata_function(
        &path,
        "Windows.Win32.Security.Cryptography",
        "CryptGetMessageCertificates",
    );
    assert!(
        crate::codegen::win32::validate_function(&uncontracted_cert)
            .unwrap_err()
            .contains("direct handle return `HCERTSTORE`")
    );
}

#[test]
fn current_handles_are_borrowed_and_thread_description_has_hresult_cleanup() {
    use crate::codegen::win32::{generate_apis_files, generate_apis_py_files, validate_function};
    let Some(path) = metadata() else { return };
    let mut api =
        crate::win32_metadata::parse_apis(&path, "Windows.Win32.System.Threading", "Apis").unwrap();
    api.functions.retain(|f| {
        matches!(
            f.name.as_str(),
            "GetCurrentProcess" | "GetCurrentThread" | "GetThreadDescription"
        )
    });
    assert_eq!(api.functions.len(), 3);
    for raw in &api.functions {
        let plan = project_one(raw.clone()).runtime;
        assert!(!plan.capture_last_error);
        for width in [32, 64] {
            plan.call_contract
                .validate_signature(&plan.signature_shape(width))
                .unwrap();
        }
        if raw.name == "GetThreadDescription" {
            assert_eq!(plan.success_rule, SuccessRule::SignedNonNegative);
            assert_eq!(plan.parameters[1].abi, AbiType::OwnedWideString);
            assert_eq!(plan.parameters[1].cleanup, Cleanup::LocalFree);
            let output = plan
                .call_contract
                .result(ResultTarget::Parameter { index: 1 })
                .unwrap();
            let owned = ResultOwnership::Owned {
                cleanup: Cleanup::LocalFree,
            };
            assert_eq!(output.on_success, ResultPolicy::delivered(owned));
            assert_eq!(output.on_failure, ResultPolicy::discarded(owned));
        } else {
            assert_eq!(plan.success_rule, SuccessRule::Always);
            assert_eq!(plan.return_cleanup, Cleanup::None);
            assert_eq!(
                plan.call_contract
                    .result(ResultTarget::Return {})
                    .unwrap()
                    .on_success,
                ResultPolicy::delivered(ResultOwnership::Borrowed {})
            );
        }
        let mut drift = raw.clone();
        drift.supports_last_error = true;
        assert!(
            validate_function(&drift)
                .unwrap_err()
                .contains("signature-drift")
        );
    }
    let (js, omitted) = generate_apis_files(&api, "@microsoft/dynwinrt/win32");
    assert!(omitted.is_empty(), "{omitted:?}");
    let (py, omitted) = generate_apis_py_files(&api);
    assert!(omitted.is_empty(), "{omitted:?}");
    for (js_name, py_name) in [
        ("getCurrentProcess", "get_current_process"),
        ("getCurrentThread", "get_current_thread"),
    ] {
        assert!(js.dts.contains(&format!("function {js_name}(): HANDLE")));
        assert!(py.pyi.contains(&format!("def {py_name}() -> HANDLE")));
    }
    assert!(js.js.contains("DynWin32.toStringValue("));
    assert!(py.py.contains("_DynWin32.to_string_value("));
    assert!(js.dts.contains("readonly threadDescription: string | null"));
    assert!(py.pyi.contains("thread_description: str | None"));

    let std_handle = metadata_function(&path, "Windows.Win32.System.Console", "GetStdHandle");
    assert!(
        validate_function(&std_handle)
            .unwrap_err()
            .contains("success-sentinel")
    );
}

#[test]
fn menu_attachment_requires_raw_handles_but_menu_operations_borrow_resources() {
    use crate::codegen::win32::{generate_apis_files, generate_apis_py_files};
    let Some(path) = metadata() else { return };
    let mut api =
        crate::win32_metadata::parse_apis(&path, "Windows.Win32.UI.WindowsAndMessaging", "Apis")
            .unwrap();
    let cases = [
        (
            "CreateWindowExA",
            "createWindowExA",
            "create_window_ex_a",
            9,
            true,
        ),
        (
            "CreateWindowExW",
            "createWindowExW",
            "create_window_ex_w",
            9,
            true,
        ),
        ("SetMenu", "setMenu", "set_menu", 1, true),
        ("AppendMenuW", "appendMenuW", "append_menu_w", 0, false),
        ("IsMenu", "isMenu", "is_menu", 0, false),
        (
            "TrackPopupMenu",
            "trackPopupMenu",
            "track_popup_menu",
            0,
            false,
        ),
    ];
    api.functions
        .retain(|f| cases.iter().any(|c| c.0 == f.name));
    let (js, omitted) = generate_apis_files(&api, "@microsoft/dynwinrt/win32");
    assert!(omitted.is_empty(), "{omitted:?}");
    let (py, omitted) = generate_apis_py_files(&api);
    assert!(omitted.is_empty(), "{omitted:?}");
    for (name, js_name, py_name, index, raw) in cases {
        let function = project_one(
            api.functions
                .iter()
                .find(|f| f.name == name)
                .unwrap()
                .clone(),
        );
        let parameter = &function.runtime.parameters[index];
        assert!(!parameter.consumes_resource);
        assert_eq!(
            parameter.resource_cleanup,
            if raw {
                Cleanup::None
            } else {
                Cleanup::DestroyMenu
            },
            "{name}"
        );
        let ts = js
            .dts
            .lines()
            .find(|line| line.starts_with(&format!("export declare function {js_name}(")))
            .unwrap();
        let stub = py
            .pyi
            .lines()
            .find(|line| line.starts_with(&format!("def {py_name}(")))
            .unwrap();
        if raw {
            assert!(
                ts.contains(
                    "hMenu: Exclude<DynWin32HandleInput<'HMENU'>, DynWin32Resource<'HMENU'>> | null"
                ),
                "{ts}"
            );
            assert!(stub.contains("h_menu: HMENU | None"), "{stub}");
        } else {
            assert!(ts.contains("hMenu: DynWin32HandleInput<'HMENU'>"), "{ts}");
            assert!(
                stub.contains("h_menu: HMENU | _DynWin32Resource[HMENU]"),
                "{stub}"
            );
        }
    }
}

#[test]
fn notification_icon_builder_matches_shellapi_and_omits_ansi() {
    let Some(path) = metadata() else { return };
    let shell = "Windows.Win32.UI.Shell";
    let notify = semantic(&metadata_function(&path, shell, "Shell_NotifyIconW"));
    assert_eq!(notify.success_rule, SuccessRule::ReturnNonZero);
    assert_eq!(notify.parameters[1].direction, Direction::In);
    let ValueType::NativeStructPointer { layout: nid } = &notify.parameters[1].typ else {
        panic!("expected NOTIFYICONDATAW pointer");
    };
    assert_eq!(nid.x86.size, 956);
    for layout in [&nid.x64, &nid.arm64] {
        assert_eq!((layout.size, layout.alignment), (976, 8));
        assert_eq!(
            layout
                .fields
                .iter()
                .map(|f| (f.name.as_str(), f.offset, f.count))
                .collect::<Vec<_>>(),
            [
                ("cbSize", 0, 1),
                ("hWnd", 8, 1),
                ("uID", 16, 1),
                ("uFlags", 20, 1),
                ("uCallbackMessage", 24, 1),
                ("hIcon", 32, 1),
                ("szTip", 40, 128),
                ("dwState", 296, 1),
                ("dwStateMask", 300, 1),
                ("szInfo", 304, 256),
                ("Anonymous", 816, 1),
                ("szInfoTitle", 820, 64),
                ("dwInfoFlags", 948, 1),
                ("guidItem", 952, 1),
                ("hBalloonIcon", 968, 1),
            ]
        );
    }
    let ansi = metadata_function(&path, shell, "Shell_NotifyIconA");
    assert!(crate::codegen::win32::validate_function(&ansi).is_err());
}

#[test]
fn gdiplus_bitmap_conversion_retains_the_source_and_save_hides_encoder_parameters() {
    let Some(path) = metadata() else { return };
    let gdip = "Windows.Win32.Graphics.GdiPlus";
    let create = metadata_function(&path, gdip, "GdipCreateBitmapFromHBITMAP");
    let save = metadata_function(&path, gdip, "GdipSaveImageToFile");

    for (raw, index) in [(&create, 1), (&save, 3)] {
        assert!(crate::win32_contracts::supports_null_only(raw, index));
        let mut unrelated = raw.clone();
        unrelated.name.push_str("Other");
        assert!(!crate::win32_contracts::supports_null_only(
            &unrelated, index
        ));
        let mut changed = raw.clone();
        changed.parameters[index].typ.pointer_depth += 1;
        assert!(!crate::win32_contracts::supports_null_only(&changed, index));
        assert!(
            Registry::builtin()
                .unwrap()
                .function_policy(&changed)
                .is_err()
        );
    }

    let create = project_one(create);
    assert_eq!(create.parameters.len(), 1);
    assert_eq!(create.runtime.call_contract.retained_parent(2), Some(0));
    assert!(!create.runtime.parameters[0].consumes_resource);
    assert_eq!(
        create.runtime.parameters[2].cleanup,
        Cleanup::GdipDisposeImage
    );
    assert_eq!(create.runtime.success_rule, SuccessRule::ReturnZero);
    assert_eq!(
        create.inputs,
        [
            InputExpression::Surface {
                parameter_index: 0,
                conversion: Conversion::ResourceInput(Cleanup::DeleteObject),
            },
            InputExpression::NullPointer,
        ]
    );

    let save = project_one(save);
    assert_eq!(save.parameters.len(), 3);
    assert!(!save.runtime.parameters[0].consumes_resource);
    assert_eq!(
        save.runtime.parameters[0].resource_cleanup,
        Cleanup::GdipDisposeImage
    );
    assert_eq!(save.runtime.success_rule, SuccessRule::ReturnZero);
    assert_eq!(save.parameters[2].minimum_bytes, Some(16));
    assert_eq!(save.parameters[2].alignment, Some(4));
    assert!(!save.parameters[2].nullable);
    assert_eq!(save.inputs[3], InputExpression::NullPointer);

    for name in ["SelectObject", "GetDIBits"] {
        let raw = metadata_function(&path, "Windows.Win32.Graphics.Gdi", name);
        assert!(
            crate::codegen::win32::validate_function(&raw).is_err(),
            "{name}"
        );
    }
}

#[test]
fn w9_7b_builders_owned_string_outputs_and_gdiplus_opaque_handles_enforce_fail_closed_contracts() {
    let Some(path) = metadata() else {
        return;
    };

    // 1. DPAPI CryptProtectData / CryptUnprotectData unlock via explicit aggregate result contracts
    //    plus OwnedStringOut(LocalFree) on CryptUnprotectData.ppszDataDescr.
    let protect = project_one(metadata_function(
        &path,
        "Windows.Win32.Security.Cryptography",
        "CryptProtectData",
    ));
    let protect_out = protect.runtime.parameters[6]
        .pointee_aggregate
        .as_ref()
        .expect("pDataOut pointee descriptor");
    assert_eq!(protect_out.output_fields, vec!["cbData", "pbData"]);
    assert!(protect_out.require_explicit_output_contract);

    let unprotect = project_one(metadata_function(
        &path,
        "Windows.Win32.Security.Cryptography",
        "CryptUnprotectData",
    ));
    assert_eq!(
        unprotect.runtime.parameters[1].abi,
        AbiType::OwnedWideString
    );
    assert_eq!(unprotect.runtime.parameters[1].cleanup, Cleanup::LocalFree);
    assert!(unprotect.runtime.parameters[1].nullable);

    // Uncontracted [Out]/[InOut] CRYPT_INTEGER_BLOB callers remain fail-closed!
    let pfx_export = metadata_function(
        &path,
        "Windows.Win32.Security.Cryptography",
        "PFXExportCertStore",
    );
    let err = crate::codegen::win32::validate_function(&pfx_export).unwrap_err();
    assert!(
        err.contains("explicit function-level result ownership contract"),
        "PFXExportCertStore: unexpected error `{err}`"
    );
    let ctl_find = metadata_function(
        &path,
        "Windows.Win32.Security.Cryptography",
        "CertFindSubjectInSortedCTL",
    );
    assert!(crate::codegen::win32::validate_function(&ctl_find).is_err());

    // 2. SHELLEXECUTEINFOW layout matches exact Windows SDK sizes (x64/arm64=112, x86=60).
    let shell_exec = project_one(metadata_function(
        &path,
        "Windows.Win32.UI.Shell",
        "ShellExecuteExW",
    ));
    let sei_layout = shell_exec.runtime.parameters[0]
        .pointee_aggregate
        .as_ref()
        .expect("SHELLEXECUTEINFOW pointee");
    assert_eq!(sei_layout.x64.size, 112);
    assert_eq!(sei_layout.arm64.size, 112);
    assert_eq!(sei_layout.x86.size, 60);
    assert_eq!(sei_layout.output_fields, vec!["hProcess"]);

    // 3. SHGetKnownFolderPath has explicit onFailure=Discard(CoTaskMemFree) per Microsoft Learn,
    //    whereas other FreeWith/OwnedStringOut APIs default to onFailure=Undefined!
    let known_folder = project_one(metadata_function(
        &path,
        "Windows.Win32.UI.Shell",
        "SHGetKnownFolderPath",
    ));
    assert_eq!(
        known_folder.runtime.parameters[3].abi,
        AbiType::OwnedWideString
    );
    assert_eq!(
        known_folder.runtime.parameters[3].cleanup,
        Cleanup::CoTaskMemFree
    );
    assert_eq!(
        known_folder
            .runtime
            .call_contract
            .result(ResultTarget::Parameter { index: 3 })
            .unwrap()
            .on_failure,
        ResultPolicy::discarded(ResultOwnership::Owned {
            cleanup: Cleanup::CoTaskMemFree,
        })
    );

    // ConvertSidToStringSidW, StringFromCLSID, and CryptUnprotectData default to Undefined on failure.
    let sid_str = project_one(metadata_function(
        &path,
        "Windows.Win32.Security.Authorization",
        "ConvertSidToStringSidW",
    ));
    assert_eq!(sid_str.runtime.parameters[1].abi, AbiType::OwnedWideString);
    assert_eq!(sid_str.runtime.parameters[1].cleanup, Cleanup::LocalFree);
    assert_eq!(
        sid_str
            .runtime
            .call_contract
            .result(ResultTarget::Parameter { index: 1 })
            .unwrap()
            .on_failure,
        ResultPolicy::Undefined {}
    );
    let clsid_str = project_one(metadata_function(
        &path,
        "Windows.Win32.System.Com",
        "StringFromCLSID",
    ));
    assert_eq!(
        clsid_str
            .runtime
            .call_contract
            .result(ResultTarget::Parameter { index: 1 })
            .unwrap()
            .on_failure,
        ResultPolicy::Undefined {}
    );
    assert_eq!(
        unprotect
            .runtime
            .call_contract
            .result(ResultTarget::Parameter { index: 1 })
            .unwrap()
            .on_failure,
        ResultPolicy::Undefined {}
    );

    // 4. WSABUF builder works for single-pointer APIs; WSABUF[] raw byte buffers remain fail-closed!
    let wsa_disconnect = project_one(metadata_function(
        &path,
        "Windows.Win32.Networking.WinSock",
        "WSASendDisconnect",
    ));
    assert_eq!(wsa_disconnect.runtime.parameters.len(), 2);

    // Pointer-bearing non-builder struct factories (like WinSock QOS) omit raw `bytes?` parameter.
    let wsa_ioctl_qos = metadata_function(&path, "Windows.Win32.Networking.WinSock", "WSAConnect");
    let (ws_files, ws_omitted) = crate::codegen::win32::generate_apis_files(
        &crate::codegen::win32::test_support::apis(vec![wsa_ioctl_qos]),
        "@test/runtime/win32",
    );
    assert!(ws_omitted.is_empty(), "{ws_omitted:?}");
    assert!(
        ws_files.js.contains(
            "function createQOS() { return DynWin32.createNativeStruct(_nativeLayout_QOS) }"
        ),
        "pointer-bearing non-builder createQOS() must not accept bytes in JS"
    );
    assert!(
        ws_files
            .dts
            .contains("export declare function createQOS(): QOS"),
        "pointer-bearing non-builder createQOS() must not expose bytes? in .d.ts"
    );

    // 5. GDI+ opaque marker-struct pointer handles:
    //    - GdipCreateBitmapFromScan0 hides unsafe retained `scan0` pointer as NullPointerOnly.
    let create_bmp = project_one(metadata_function(
        &path,
        "Windows.Win32.Graphics.GdiPlus",
        "GdipCreateBitmapFromScan0",
    ));
    assert_eq!(create_bmp.parameters.len(), 4);
    assert_eq!(
        create_bmp.runtime.parameters[5].cleanup,
        Cleanup::GdipDisposeImage
    );
    assert_eq!(create_bmp.runtime.success_rule, SuccessRule::ReturnZero);

    //    - GdipCreateFontFamilyFromName pins `fontCollection = NULL` (system fonts only).
    let create_ff = project_one(metadata_function(
        &path,
        "Windows.Win32.Graphics.GdiPlus",
        "GdipCreateFontFamilyFromName",
    ));
    assert_eq!(create_ff.parameters.len(), 1);
    assert_eq!(create_ff.inputs[1], InputExpression::NullPointer);
    assert_eq!(
        create_ff.runtime.parameters[2].cleanup,
        Cleanup::GdipDeleteFontFamily
    );

    //    - GdipDeletePath consumes a managed GpPath resource.
    let delete_path = project_one(metadata_function(
        &path,
        "Windows.Win32.Graphics.GdiPlus",
        "GdipDeletePath",
    ));
    assert!(delete_path.runtime.parameters[0].consumes_resource);
    assert_eq!(
        delete_path.runtime.parameters[0].resource_cleanup,
        Cleanup::GdipDeletePath
    );

    let graphics = project_one(metadata_function(
        &path,
        "Windows.Win32.Graphics.GdiPlus",
        "GdipGetImageGraphicsContext",
    ));
    assert_eq!(graphics.runtime.call_contract.retained_parent(1), Some(0));
    assert_eq!(
        graphics.runtime.parameters[0].resource_cleanup,
        Cleanup::GdipDisposeImage
    );
    assert_eq!(
        graphics.runtime.parameters[1].cleanup,
        Cleanup::GdipDeleteGraphics
    );

    //    - Uncontracted GDI+ exports (missing SAL array/direction annotations), borrowed-parent
    //      constructors, shared static singleton getters, and uncounted-array APIs MUST ALL
    //      fail closed via the domain-level `requireExplicitFunctionContract: true` policy!
    for name in [
        "GdipBitmapCreateApplyEffect",
        "GdipMeasureCharacterRanges",
        "GdipDeletePrivateFontCollection",
        "GdipNewPrivateFontCollection",
        "GdipCreateFromHDC",
        "GdipCreateFromHDC2",
        "GdipCreateFromHWND",
        "GdipCreateFromHWNDICM",
        "GdipSaveImageToStream",
        "GdipCreateCachedBitmap",
        "GdipCreateBitmapFromGraphics",
        "GdipCreateBitmapFromResource",
        "GdipCreateBitmapFromStream",
        "GdipCreateBitmapFromStreamICM",
        "GdipLoadImageFromStream",
        "GdipLoadImageFromStreamICM",
        "GdipCreateMetafileFromStream",
        "GdipGetGenericFontFamilyMonospace",
        "GdipGetGenericFontFamilySansSerif",
        "GdipGetGenericFontFamilySerif",
        "GdipStringFormatGetGenericDefault",
        "GdipStringFormatGetGenericTypographic",
        "GdipCreateMatrix3",
        "GdipCreateMatrix3I",
        "GdipCreatePath2",
        "GdipCreatePath2I",
        "GdipCreatePathGradient",
        "GdipCreatePathGradientI",
        "GdipCreateRegionRgnData",
        // Un-SAL-annotated memory-unsafe stack/heap-overflow & OOB-read GDI+ exports:
        "GdipGetMatrixElements",
        "GdipGetLineColors",
        "GdipBitmapGetHistogram",
        "GdipPathIterCopyData",
        "GdipGetLineBlend",
        "GdipGetLinePresetBlend",
        "GdipGetPathGradientBlend",
        "GdipGetPathGradientPresetBlend",
        "GdipGetPenDashArray",
        "GdipGetPenCompoundArray",
        "GdipGetPropertyIdList",
        "GdipGetStringFormatTabStops",
        "GdipGetPathData",
        "GdipGetPathPoints",
        "GdipGetPathPointsI",
        "GdipGetRegionScans",
        "GdipGetRegionScansI",
        "GdipTransformMatrixPoints",
        "GdipTransformMatrixPointsI",
        "GdipWarpPath",
        "GdipImageGetFrameDimensionsList",
        "GdipDrawLines",
        "GdipDrawString",
        "GdipComment",
    ] {
        let raw = metadata_function(&path, "Windows.Win32.Graphics.GdiPlus", name);
        let err = crate::codegen::win32::validate_function(&raw)
            .expect_err(&format!("{name} must remain fail-closed"));
        assert!(
            err.contains("explicit audited function contract"),
            "{name}: expected explicit-contract omission, got `{err}`"
        );
    }

    // 6. CREDENTIALW / CredReadW remain fail-closed (nested-pointer struct ownership unmodeled).
    for name in ["CredReadW", "CredWriteW", "CredFree"] {
        let raw = metadata_function(&path, "Windows.Win32.Security.Credentials", name);
        assert!(
            crate::codegen::win32::validate_function(&raw).is_err(),
            "{name} must remain fail-closed"
        );
    }
}

fn slot(
    abi: AbiType,
    direction: Direction,
    nullable: bool,
    cleanup: Cleanup,
    resource_cleanup: Cleanup,
) -> RuntimeParameter {
    RuntimeParameter {
        abi,
        direction,
        nullable,
        cleanup,
        resource_cleanup,
        consumes_resource: false,
        aggregate: None,
        pointee_aggregate: None,
    }
}

fn surface(
    name: &str,
    typ: SurfaceType,
    nullable: bool,
    alignment: Option<usize>,
) -> SurfaceParameter {
    SurfaceParameter {
        name: name.into(),
        typ,
        nullable,
        minimum_bytes: None,
        alignment,
    }
}

fn assert_status_plan(plan: &RuntimePlan, entry: &str) {
    assert_eq!(plan.dll, "ADVAPI32.dll");
    assert_eq!(plan.entry_point, entry);
    assert_eq!(plan.calling_convention, CallingConvention::System);
    assert_eq!(plan.return_abi, Some(AbiType::U32));
    assert_eq!(plan.return_aggregate, None);
    assert_eq!(plan.return_cleanup, Cleanup::None);
    assert_eq!(plan.success_rule, SuccessRule::ReturnZero);
    assert!(!plan.capture_last_error);
}
