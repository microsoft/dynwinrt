// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::{BTreeMap, BTreeSet};

use dynwinrt_codegen::{
    codegen::win32::{self, shared::ir::OmissionCode},
    win32_metadata,
};
use serde::Serialize;

#[derive(Default, Serialize)]
struct HostParity {
    checked_namespaces: usize,
    supported_namespaces: usize,
    synchronous_plans: usize,
    async_functions: usize,
    enumeration_snapshots: usize,
    pod_structs: usize,
    enums: usize,
    constants: usize,
}

#[derive(Serialize)]
struct Census {
    metadata: String,
    eligible_functions: usize,
    complete_functions: usize,
    omitted_functions: usize,
    coverage_percent: f64,
    omission_reasons: BTreeMap<String, usize>,
    detailed_omitted_reasons: BTreeMap<OmissionCode, usize>,
    host_parity: HostParity,
    #[serde(skip_serializing_if = "Option::is_none")]
    omissions: Option<Vec<win32::OmittedFunction>>,
}

pub(super) fn run(winmd: &str, json: bool, include_omissions: bool) -> Result<(), String> {
    let containers = win32_metadata::parse_all_apis(winmd)
        .ok_or_else(|| format!("Failed to load flat Win32 metadata from {winmd}"))?;
    let mut checked = BTreeSet::new();
    let mut supported = BTreeSet::new();
    let mut parity = HostParity::default();
    let mut eligible = 0;
    let mut complete = 0;
    let mut reasons = BTreeMap::new();
    let mut detailed = BTreeMap::new();
    let mut omissions = include_omissions.then(Vec::new);
    for raw in containers {
        let js = win32::project_apis(&raw);
        let py = win32::project_apis_py(&raw);
        win32::verify_host_parity(&js, &py)?;
        if js.complete_count() + js.omitted.len() != raw.functions.len() {
            return Err(format!(
                "Incomplete Win32 export accounting in {}.{}",
                raw.namespace, raw.class_name
            ));
        }
        checked.insert(raw.namespace.clone());
        eligible += raw.functions.len();
        complete += js.complete_count();
        if js.complete_count() != 0 {
            supported.insert(raw.namespace);
            let projected = js.projected;
            parity.synchronous_plans += projected.functions.len();
            parity.async_functions += projected.async_functions.len();
            parity.enumeration_snapshots += projected.enumerations.len();
            parity.pod_structs += projected.pod_structs.len();
            parity.enums += projected.enums.len();
            parity.constants += projected.constants.len();
        }
        for omission in js.omitted {
            *reasons
                .entry(legacy_reason_code(&omission.reason).to_string())
                .or_insert(0) += 1;
            *detailed.entry(omission.code).or_insert(0) += 1;
            if let Some(report) = &mut omissions {
                report.push(omission);
            }
        }
    }
    parity.checked_namespaces = checked.len();
    parity.supported_namespaces = supported.len();
    if let Some(report) = &mut omissions {
        report.sort_by(|a, b| {
            (&a.identity, a.code, &a.reason).cmp(&(&b.identity, b.code, &b.reason))
        });
    }
    let result = Census {
        metadata: winmd.into(),
        eligible_functions: eligible,
        complete_functions: complete,
        omitted_functions: eligible - complete,
        coverage_percent: if eligible == 0 {
            0.0
        } else {
            complete as f64 * 100.0 / eligible as f64
        },
        omission_reasons: reasons,
        detailed_omitted_reasons: detailed,
        host_parity: parity,
        omissions,
    };
    if json {
        println!(
            "{}",
            serde_json::to_string(&result)
                .map_err(|error| format!("Failed to serialize Win32 census: {error}"))?
        );
    } else {
        println!(
            "Flat Win32 complete functions: {}/{} ({:.6}%)",
            result.complete_functions, result.eligible_functions, result.coverage_percent
        );
        for (reason, count) in result.omission_reasons {
            println!("  {count:>5}  {reason}");
        }
    }
    Ok(())
}

// Preserve the original histogram exactly for existing consumers. New categories
// come from the typed rejection at the failing check, never from this text.
fn legacy_reason_code(reason: &str) -> &'static str {
    if reason.contains("calling convention") {
        "calling-convention"
    } else if reason.contains("variadic") {
        "variadic"
    } else if reason.contains("both x64 and ARM64") {
        "architecture"
    } else if reason.contains("System32 DLL") {
        "module-policy"
    } else if reason.contains("explicit audited function contract") {
        "explicit-function-contract"
    } else if reason.contains("callback thunk") {
        "callback"
    } else if reason.contains("cleanup") {
        "cleanup"
    } else if reason.contains("pointer return lifetime") {
        "return-ownership"
    } else if reason.contains("native buffer") || reason.contains("count parameter") {
        "buffer-contract"
    } else if reason.contains("writable pointer") {
        "writable-pointer"
    } else if reason.contains("NativeStruct") {
        "native-layout"
    } else if reason.contains("pointer depth") || reason.contains("void is not") {
        "pointer-contract"
    } else if reason.contains("enum underlying") {
        "enum-abi"
    } else if reason.contains("unknown") || reason.contains("Unknown") {
        "unknown-native-type"
    } else {
        "other"
    }
}

#[test]
fn unsupported_enum_keeps_legacy_histogram_key() {
    assert_eq!(
        legacy_reason_code("enum underlying type is not representable as a JS number enum"),
        "enum-abi"
    );
}
