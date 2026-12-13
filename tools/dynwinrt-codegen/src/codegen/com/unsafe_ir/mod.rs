// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Language-neutral Classic COM `*Unsafe` companion IR, support schema, and
//! target-language renderers.

pub mod javascript;
pub mod plan;
pub mod python;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::capability::{MetadataFileIdentity, TargetCapability};

pub use javascript::{
    generate_unsafe_interface_files, generate_unsafe_interface_files_with_metadata,
    measure_stage2_coverage, render_unsafe_package_files,
};
pub use plan::{
    UnsafeAbiType, UnsafeBufferPlan, UnsafeExactInterfaceOutputCallPlan,
    UnsafeExactInterfaceOutputPlan, UnsafeExecutableMethodPlan, UnsafeHandleCleanupKind,
    UnsafeInterfacePlan, UnsafeInterfaceRoot, UnsafeMethodPlan, UnsafeMethodStatus,
    UnsafeOutputKind, UnsafeOutputPlan, UnsafeOutputSource, UnsafeParamDirection, UnsafeParamKind,
    UnsafeParamPlan, UnsafePointeePlan, UnsafePointerOwnershipKind, UnsafeReplacementPlan,
    UnsafeReturnKind, plan_unsafe_interface, plan_unsafe_interface_with_metadata,
};
pub use python::{
    PY_UNSAFE_RUNTIME_PUBLIC_EXPORTS, PyUnsafeGeneratedOutput, generate_py_unsafe_interface_files,
    generate_py_unsafe_interface_files_with_metadata, py_unsafe_module_path,
    render_py_unsafe_interface_plan, render_py_unsafe_runtime_files, validate_py_unsafe_supports,
};

pub const UNSAFE_SUPPORT_SCHEMA_VERSION: u32 = 14;

#[derive(Debug, Clone)]
pub struct UnsafeGeneratedOutput {
    pub class_name: String,
    pub module_path: String,
    pub js: Option<String>,
    pub dts: Option<String>,
    pub support: UnsafeInterfaceSupport,
    pub metadata_complete_methods: usize,
    pub manual_methods: usize,
    pub blocked_methods: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Stage2Coverage {
    pub x64_manual_interfaces: usize,
    pub x64_manual_interfaces_with_executable_method: usize,
    pub x64_manual_interfaces_with_executable_manual_method: usize,
    pub executable_manual_methods: usize,
    pub remaining_manual_methods: usize,
    pub runtime_blocked_methods: usize,
}

pub fn windows_relative_path_key(path: &str) -> Result<String, String> {
    if path.is_empty()
        || path.starts_with('/')
        || path.starts_with('\\')
        || path.contains(':')
        || path.contains('\0')
        || !path.is_ascii()
    {
        return Err(format!("Unsafe Windows relative path is invalid: `{path}`"));
    }
    let normalized = path.replace('\\', "/");
    let mut key = Vec::new();
    for segment in normalized.split('/') {
        if segment.is_empty()
            || matches!(segment, "." | "..")
            || segment.ends_with('.')
            || segment.ends_with(' ')
            || is_windows_reserved_name(segment)
        {
            return Err(format!(
                "Unsafe Windows path segment is invalid or reserved: `{segment}` in `{path}`"
            ));
        }
        key.push(segment.to_ascii_lowercase());
    }
    Ok(key.join("/"))
}

fn is_windows_reserved_name(segment: &str) -> bool {
    let base = segment
        .split_once('.')
        .map_or(segment, |(base, _)| base)
        .to_ascii_uppercase();
    matches!(
        base.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$" | "CONIN$" | "CONOUT$"
    ) || matches!(
        base.strip_prefix("COM"),
        Some("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")
    ) || matches!(
        base.strip_prefix("LPT"),
        Some("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")
    )
}

pub(crate) fn unsafe_module_path(namespace: &str, class_name: &str) -> Result<String, String> {
    super::canonical_module_path(namespace, class_name)
}

pub fn validate_unsafe_supports(supports: &[UnsafeInterfaceSupport]) -> Result<(), String> {
    let mut identities = BTreeMap::<String, &str>::new();
    for support in supports {
        if support.schema_version != UNSAFE_SUPPORT_SCHEMA_VERSION {
            return Err(format!(
                "Unsupported generated unsafe interface schema {} for {}",
                support.schema_version, support.interface_name
            ));
        }
        let (namespace, name) = support.interface_name.rsplit_once('.').ok_or_else(|| {
            format!(
                "Generated unsafe interface identity is not qualified: `{}`",
                support.interface_name
            )
        })?;
        let expected_class = format!("{name}Unsafe");
        if support.unsafe_class != expected_class {
            return Err(format!(
                "Generated unsafe class `{}` does not match interface `{}`",
                support.unsafe_class, support.interface_name
            ));
        }
        let expected_path = unsafe_module_path(namespace, &expected_class)?;
        if support.module_path != expected_path {
            return Err(format!(
                "Retained unsafe modulePath `{}` does not match derived path `{expected_path}` for {}",
                support.module_path, support.interface_name
            ));
        }
        let key = windows_relative_path_key(&support.module_path)?;
        if let Some(existing) = identities.insert(key.clone(), &support.interface_name) {
            return Err(format!(
                "Unsafe interface identities `{existing}` and `{}` collide on case-insensitive Windows path key `{key}`",
                support.interface_name
            ));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnsafeInterfaceSupport {
    pub schema_version: u32,
    pub metadata: UnsafeMetadataSupport,
    pub interface_name: String,
    pub interface_iid: String,
    pub root: String,
    pub base_iids: Vec<String>,
    pub unsafe_class: String,
    pub module_path: String,
    pub methods: Vec<UnsafeMethodSupport>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnsafeMetadataSupport {
    pub set_sha256: String,
    pub files: Vec<MetadataFileIdentity>,
    pub defining_file: Option<MetadataFileIdentity>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnsafeMethodSupport {
    pub name: String,
    pub projected_name: String,
    pub declaring_iid: String,
    pub absolute_slot: usize,
    pub signature_fingerprint: String,
    pub status: String,
    pub reasons: Vec<String>,
    pub strategy_requirements: Vec<UnsafeStrategyRequirement>,
    #[serde(default)]
    pub exact_interface_outputs: Vec<UnsafeExactInterfaceOutput>,
    #[serde(default)]
    pub exact_interface_output_call: Option<UnsafeExactInterfaceOutputCall>,
    pub targets: BTreeMap<String, TargetCapability>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnsafeExactInterfaceOutput {
    pub entry_id: String,
    pub family_id: String,
    pub contract_kind: String,
    pub parameter_index: usize,
    pub parameter_name: String,
    pub interface_iid: String,
    pub argument_optional: bool,
    pub nullable_on_success: bool,
    pub reason: String,
    pub citation: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnsafeExactInterfaceOutputCall {
    pub entry_id: String,
    pub family_id: String,
    pub contract_kind: String,
    pub source_fingerprint: String,
    pub flags_param_index: usize,
    pub context_param_index: usize,
    pub synchronous_output_param_index: Option<usize>,
    pub semisynchronous_output_param_index: Option<usize>,
    pub synchronous_flags: i32,
    pub semisynchronous_flag_value: i32,
    pub flags_option_name: String,
    pub synchronous_output_option_name: Option<String>,
    pub semisynchronous_output_option_name: Option<String>,
    pub reason: String,
    pub citation: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnsafeStrategyRequirement {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub parameter_index: Option<usize>,
    pub parameter_name: Option<String>,
    pub strategy: String,
    pub reasons: Vec<String>,
    pub direction: Option<String>,
    pub nullable: Option<bool>,
    pub pointee_layouts: Option<BTreeMap<String, Option<UnsafeNativeLayout>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed_element_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_modes: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnsafeNativeLayout {
    pub size: usize,
    pub alignment: usize,
}
