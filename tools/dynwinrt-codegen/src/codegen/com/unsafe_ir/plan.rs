// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Language-neutral semantic plan for Classic COM `*Unsafe` companions.
//!
//! Built strictly from `ComInterfaceMeta` and `capability.rs` with zero target-language
//! rendering concerns so JavaScript, Python, or any future projection consumes the
//! same validated ABI and ownership IR.

use std::collections::{BTreeMap, BTreeSet};

use crate::com_metadata::{
    ComInterfaceMeta, RawComMethod, RawComParam, RawComType, RawConstness, RawEvidence,
    RawNativeType, RawParamDirection,
};

use super::super::capability::{
    MetadataSetIdentity, MethodCapability, RawClassification, RawPointeeLayout, TargetCapability,
    buffer_element_layouts, classify_interface_methods, effective_pointer_depth,
    metadata_set_identity_for_paths, parameter_manual_reasons, parameter_pointee_layouts,
    raw_aggregate_descriptor, return_manual_reasons, type_pointee_layouts,
};
use super::super::model::metadata::census_raw_base_category;
use super::{UnsafeMetadataSupport, UnsafeNativeLayout};

/// Root COM base of an interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsafeInterfaceRoot {
    IUnknown,
    IInspectable,
    Unknown,
}

impl UnsafeInterfaceRoot {
    pub const fn key(self) -> &'static str {
        match self {
            Self::IUnknown => "IUnknown",
            Self::IInspectable => "IInspectable",
            Self::Unknown => "Unknown",
        }
    }
}

/// Overall classification status of a method on an unsafe interface companion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsafeMethodStatus {
    MetadataComplete,
    ManualContract,
    RuntimeBlocked,
}

impl UnsafeMethodStatus {
    pub const fn key(self) -> &'static str {
        match self {
            Self::MetadataComplete => RawClassification::RawMetadataComplete.key(),
            Self::ManualContract => RawClassification::RawManualContract.key(),
            Self::RuntimeBlocked => RawClassification::RawRuntimeBlocked.key(),
        }
    }
}

/// Semantic parameter direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsafeParamDirection {
    In,
    Out,
    InOut,
}

impl UnsafeParamDirection {
    pub const fn key(self) -> &'static str {
        match self {
            Self::In => "in",
            Self::Out => "out",
            Self::InOut => "inout",
        }
    }

    pub const fn is_output(self) -> bool {
        matches!(self, Self::Out | Self::InOut)
    }
}

/// Ownership contracts supported for manual pointer outputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsafePointerOwnershipKind {
    Raw,
    Borrowed,
    CoTaskMem,
    Bstr,
    LocalAlloc,
    GlobalAlloc,
    SafeArray,
    Com,
}

impl UnsafePointerOwnershipKind {
    pub const ALL: [Self; 8] = [
        Self::Raw,
        Self::Borrowed,
        Self::CoTaskMem,
        Self::Bstr,
        Self::LocalAlloc,
        Self::GlobalAlloc,
        Self::SafeArray,
        Self::Com,
    ];

    pub const fn key(self) -> &'static str {
        match self {
            Self::Raw => "raw",
            Self::Borrowed => "borrowed",
            Self::CoTaskMem => "coTaskMem",
            Self::Bstr => "bstr",
            Self::LocalAlloc => "localAlloc",
            Self::GlobalAlloc => "globalAlloc",
            Self::SafeArray => "safeArray",
            Self::Com => "com",
        }
    }
}

/// Cleanup contracts supported for manual handle outputs, covering all 6 Win32 cleanups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsafeHandleCleanupKind {
    Borrowed,
    Raw,
    CloseHandle,
    DestroyIcon,
    DeleteObject,
    RegCloseKey,
    DeleteDC,
    DestroyMenu,
}

impl UnsafeHandleCleanupKind {
    pub const ALL: [Self; 8] = [
        Self::Borrowed,
        Self::Raw,
        Self::CloseHandle,
        Self::DestroyIcon,
        Self::DeleteObject,
        Self::RegCloseKey,
        Self::DeleteDC,
        Self::DestroyMenu,
    ];

    pub const fn key(self) -> &'static str {
        match self {
            Self::Borrowed => "borrowed",
            Self::Raw => "raw",
            Self::CloseHandle => "closeHandle",
            Self::DestroyIcon => "destroyIcon",
            Self::DeleteObject => "deleteObject",
            Self::RegCloseKey => "regCloseKey",
            Self::DeleteDC => "deleteDC",
            Self::DestroyMenu => "destroyMenu",
        }
    }
}

/// Closed language-neutral ABI type for an executable unsafe parameter or return value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnsafeAbiType {
    Void,
    Bool,
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    F32,
    F64,
    ISize,
    USize,
    Guid,
    Bstr,
    HString,
    ComInterface {
        iid: String,
    },
    Handle {
        namespace: String,
        name: String,
    },
    Pointer,
    NativeAggregate {
        namespace: String,
        name: String,
        is_union: bool,
        descriptor: String,
    },
    Variant,
    PropVariant,
    DispatchParams,
    ExcepInfo,
    StatStg,
}

/// Native return convention for an executable unsafe method.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnsafeReturnKind {
    HResult { semantic: bool },
    Void,
    Value(UnsafeAbiType),
}

impl UnsafeReturnKind {
    pub const fn returns_value(&self) -> bool {
        matches!(self, Self::Value(_) | Self::HResult { semantic: true })
    }
}

/// Pointee parameter contract (`In`/`Out`/`InOut` `T*` with external, incomplete, or nested pointee storage).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsafePointeePlan {
    pub direction: UnsafeParamDirection,
    pub nullable: bool,
    pub layouts: BTreeMap<String, Option<UnsafeNativeLayout>>,
    pub reasons: Vec<String>,
}

/// Counted or caller-sized buffer parameter contract (`missing_count_relation`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsafeBufferPlan {
    pub direction: UnsafeParamDirection,
    pub nullable: bool,
    pub fixed_element_count: Option<usize>,
    pub element_layouts: BTreeMap<String, Option<UnsafeNativeLayout>>,
    pub reasons: Vec<String>,
}

/// `InOut IFoo**` interface replacement contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsafeReplacementPlan {
    pub interface_iid: Option<String>,
    pub nullable: bool,
    pub reasons: Vec<String>,
}

/// Origin of a manual pointer or handle output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnsafeOutputSource {
    Param {
        parameter_index: usize,
        parameter_name: String,
        direction: UnsafeParamDirection,
        nullable: bool,
    },
    DirectReturn,
}

/// Semantic kind of a manual output contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnsafeOutputKind {
    Pointer {
        allowed_ownerships: Vec<UnsafePointerOwnershipKind>,
        is_safe_array: bool,
        pointee_layouts: Option<BTreeMap<String, Option<UnsafeNativeLayout>>>,
    },
    Handle {
        handle_namespace: String,
        handle_name: String,
        allowed_cleanups: Vec<UnsafeHandleCleanupKind>,
    },
}

/// Unified manual output plan for both `Out`/`InOut` parameters and direct native returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsafeOutputPlan {
    pub source: UnsafeOutputSource,
    pub kind: UnsafeOutputKind,
    pub reasons: Vec<String>,
}

/// Exact registered owned COM interface output parameter contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsafeExactInterfaceOutputPlan {
    pub entry_id: String,
    pub family_id: String,
    pub contract_kind: String,
    pub interface_iid: String,
    pub argument_optional: bool,
    pub nullable_on_success: bool,
    pub reason: String,
    pub citation: String,
}

/// Exact mode-selected COM interface output call contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsafeExactInterfaceOutputCallPlan {
    pub entry_id: String,
    pub family_id: String,
    pub contract_kind: String,
    pub source_fingerprint: String,
    pub public_input_param_indices: Vec<usize>,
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

/// Semantic parameter role in an executable unsafe method.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnsafeParamKind {
    DirectValue,
    WritableStorage {
        pointee_layouts: BTreeMap<String, Option<UnsafeNativeLayout>>,
    },
    ExactInterfaceOutput(UnsafeExactInterfaceOutputPlan),
    Pointee(UnsafePointeePlan),
    Buffer(UnsafeBufferPlan),
    Output {
        output_index: usize,
    },
    Replacement(UnsafeReplacementPlan),
    /// Unmodeled manual contract fallback (zero across all official Windows.Win32.winmd interfaces).
    RawFallback {
        reasons: Vec<String>,
    },
}

/// Parameter entry in an executable unsafe method plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsafeParamPlan {
    pub index: usize,
    pub name: String,
    pub direction: UnsafeParamDirection,
    pub optional: bool,
    pub abi_type: UnsafeAbiType,
    pub kind: UnsafeParamKind,
}

/// Executable method body plan for `MetadataComplete` and `ManualContract` methods.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsafeExecutableMethodPlan {
    pub params: Vec<UnsafeParamPlan>,
    pub return_kind: UnsafeReturnKind,
    pub outputs: Vec<UnsafeOutputPlan>,
    pub direct_return_output: Option<usize>,
    pub exact_interface_output_call: Option<UnsafeExactInterfaceOutputCallPlan>,
    /// Unmodeled method-level fallback reasons (zero across all official Windows.Win32.winmd interfaces).
    pub raw_fallback_reasons: Vec<String>,
}

/// Plan for a single method on an unsafe interface companion.
#[derive(Debug, Clone)]
pub struct UnsafeMethodPlan {
    pub metadata_name: String,
    pub projected_name: String,
    pub declaring_namespace: String,
    pub declaring_interface: String,
    pub declaring_iid: String,
    pub absolute_slot: usize,
    pub signature_fingerprint: String,
    pub status: UnsafeMethodStatus,
    pub reasons: Vec<String>,
    pub exact_interface_outputs: Vec<(usize, String, UnsafeExactInterfaceOutputPlan)>,
    pub exact_interface_output_call: Option<UnsafeExactInterfaceOutputCallPlan>,
    pub targets: BTreeMap<String, TargetCapability>,
    pub executable: Option<UnsafeExecutableMethodPlan>,
}

impl UnsafeMethodPlan {
    pub fn raw_fallback_param_count(&self) -> usize {
        self.executable.as_ref().map_or(0, |exec| {
            exec.params
                .iter()
                .filter(|param| matches!(param.kind, UnsafeParamKind::RawFallback { .. }))
                .count()
        })
    }

    pub fn has_raw_fallback(&self) -> bool {
        self.raw_fallback_param_count() > 0
            || self
                .executable
                .as_ref()
                .is_some_and(|exec| !exec.raw_fallback_reasons.is_empty())
    }
}

/// Complete language-neutral plan for a Classic COM `*Unsafe` interface companion.
#[derive(Debug, Clone)]
pub struct UnsafeInterfacePlan {
    pub namespace: String,
    pub name: String,
    pub qualified_name: String,
    pub iid: String,
    pub root: UnsafeInterfaceRoot,
    pub is_iunknown_rooted: bool,
    pub base_iids: Vec<String>,
    pub metadata: UnsafeMetadataSupport,
    pub methods: Vec<UnsafeMethodPlan>,
    pub metadata_complete_methods: usize,
    pub manual_methods: usize,
    pub blocked_methods: usize,
}

impl UnsafeInterfacePlan {
    pub fn has_executable_methods(&self) -> bool {
        self.methods
            .iter()
            .any(|method| method.executable.is_some())
    }

    pub fn raw_fallback_param_count(&self) -> usize {
        self.methods
            .iter()
            .map(UnsafeMethodPlan::raw_fallback_param_count)
            .sum()
    }

    pub fn raw_fallback_method_count(&self) -> usize {
        self.methods
            .iter()
            .filter(|method| method.has_raw_fallback())
            .count()
    }
}

pub fn plan_unsafe_interface(
    meta: &ComInterfaceMeta,
    winmd_paths: &str,
) -> Result<UnsafeInterfacePlan, String> {
    let metadata = metadata_set_identity_for_paths(winmd_paths)?;
    plan_unsafe_interface_with_metadata(meta, &metadata)
}

pub fn plan_unsafe_interface_with_metadata(
    meta: &ComInterfaceMeta,
    metadata: &MetadataSetIdentity,
) -> Result<UnsafeInterfacePlan, String> {
    let raw_methods = meta.raw_methods.as_ref().ok_or_else(|| {
        format!(
            "{}.{} has no complete raw method metadata",
            meta.interface.namespace, meta.interface.name
        )
    })?;
    let capabilities = classify_interface_methods(meta)?;
    let mut methods = Vec::with_capacity(capabilities.len());
    let mut metadata_complete_methods = 0usize;
    let mut manual_methods = 0usize;
    let mut blocked_methods = 0usize;

    for (method, capability) in raw_methods.iter().zip(capabilities) {
        let status = overall_status(&capability);
        match status {
            UnsafeMethodStatus::MetadataComplete => metadata_complete_methods += 1,
            UnsafeMethodStatus::ManualContract => manual_methods += 1,
            UnsafeMethodStatus::RuntimeBlocked => blocked_methods += 1,
        }
        let reasons = collect_method_reasons(&capability);
        let exact_interface_outputs = extract_exact_interface_outputs(method);
        let exact_interface_output_call = extract_exact_interface_output_call(method);
        let executable = match status {
            UnsafeMethodStatus::RuntimeBlocked => None,
            UnsafeMethodStatus::MetadataComplete => Some(build_metadata_complete_method_plan(
                method,
                &exact_interface_outputs,
                exact_interface_output_call.clone(),
            )?),
            UnsafeMethodStatus::ManualContract => {
                Some(build_manual_method_plan(method, &capability)?)
            }
        };
        methods.push(UnsafeMethodPlan {
            metadata_name: capability.name,
            projected_name: capability.projected_name,
            declaring_namespace: method.declaring_namespace.clone(),
            declaring_interface: method.declaring_interface.clone(),
            declaring_iid: capability.declaring_iid,
            absolute_slot: capability.absolute_slot,
            signature_fingerprint: capability.signature_fingerprint,
            status,
            reasons,
            exact_interface_outputs,
            exact_interface_output_call,
            targets: capability.targets,
            executable,
        });
    }

    Ok(UnsafeInterfacePlan {
        namespace: meta.interface.namespace.clone(),
        name: meta.interface.name.clone(),
        qualified_name: format!("{}.{}", meta.interface.namespace, meta.interface.name),
        iid: meta.interface.iid.clone(),
        root: interface_root(meta),
        is_iunknown_rooted: meta.is_iunknown_rooted,
        base_iids: meta.base_iids.clone(),
        metadata: UnsafeMetadataSupport {
            set_sha256: metadata.set_sha256.clone(),
            files: metadata.files.clone(),
            defining_file: metadata.defining_file(&meta.interface.namespace, &meta.interface.name),
        },
        methods,
        metadata_complete_methods,
        manual_methods,
        blocked_methods,
    })
}

fn interface_root(meta: &ComInterfaceMeta) -> UnsafeInterfaceRoot {
    if meta.is_iunknown_rooted && meta.base_offset == 3 {
        UnsafeInterfaceRoot::IUnknown
    } else if !meta.is_iunknown_rooted
        && meta.interface.name.ends_with("Interop")
        && meta.base_offset == 6
    {
        UnsafeInterfaceRoot::IInspectable
    } else {
        UnsafeInterfaceRoot::Unknown
    }
}

fn overall_status(method: &MethodCapability) -> UnsafeMethodStatus {
    if method
        .targets
        .values()
        .any(|target| target.classification == RawClassification::RawRuntimeBlocked)
    {
        UnsafeMethodStatus::RuntimeBlocked
    } else if method
        .targets
        .values()
        .any(|target| target.classification == RawClassification::RawManualContract)
    {
        UnsafeMethodStatus::ManualContract
    } else {
        UnsafeMethodStatus::MetadataComplete
    }
}

fn collect_method_reasons(capability: &MethodCapability) -> Vec<String> {
    capability
        .targets
        .values()
        .flat_map(|target| {
            target
                .blocker_reasons
                .iter()
                .chain(&target.manual_contract_reasons)
        })
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn collect_manual_reasons(capability: &MethodCapability) -> Vec<String> {
    capability
        .targets
        .values()
        .flat_map(|target| target.manual_contract_reasons.iter().cloned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn extract_exact_interface_outputs(
    method: &RawComMethod,
) -> Vec<(usize, String, UnsafeExactInterfaceOutputPlan)> {
    method
        .params
        .iter()
        .enumerate()
        .filter_map(|(parameter_index, parameter)| {
            let contract = parameter.exact_interface_output.as_ref()?;
            let RawEvidence::ExactRegistry {
                entry_id,
                family_id,
                contract_kind,
                reason,
                citation,
            } = &contract.evidence
            else {
                return None;
            };
            Some((
                parameter_index,
                parameter.name.clone(),
                UnsafeExactInterfaceOutputPlan {
                    entry_id: entry_id.clone(),
                    family_id: family_id.id().into(),
                    contract_kind: contract_kind.key().into(),
                    interface_iid: contract.interface_iid.clone(),
                    argument_optional: contract.argument_optional,
                    nullable_on_success: contract.nullable_on_success,
                    reason: reason.clone(),
                    citation: citation.clone(),
                },
            ))
        })
        .collect()
}

fn extract_exact_interface_output_call(
    method: &RawComMethod,
) -> Option<UnsafeExactInterfaceOutputCallPlan> {
    let contract = method.exact_interface_output_call.as_ref()?;
    let RawEvidence::ExactRegistry {
        entry_id,
        family_id,
        contract_kind,
        reason,
        citation,
    } = &contract.evidence
    else {
        return None;
    };
    Some(UnsafeExactInterfaceOutputCallPlan {
        entry_id: entry_id.clone(),
        family_id: family_id.id().into(),
        contract_kind: contract_kind.key().into(),
        source_fingerprint: contract.source_fingerprint.clone(),
        public_input_param_indices: contract.public_input_param_indices.clone(),
        flags_param_index: contract.flags_param_index,
        context_param_index: contract.context_param_index,
        synchronous_output_param_index: contract.synchronous_output_param_index,
        semisynchronous_output_param_index: contract.semisynchronous_output_param_index,
        synchronous_flags: contract.synchronous_flags,
        semisynchronous_flag_value: contract.semisynchronous_flag_value,
        flags_option_name: contract.flags_option_name.clone(),
        synchronous_output_option_name: contract.synchronous_output_option_name.clone(),
        semisynchronous_output_option_name: contract.semisynchronous_output_option_name.clone(),
        reason: reason.clone(),
        citation: citation.clone(),
    })
}

fn build_metadata_complete_method_plan(
    method: &RawComMethod,
    exact_interface_outputs: &[(usize, String, UnsafeExactInterfaceOutputPlan)],
    exact_interface_output_call: Option<UnsafeExactInterfaceOutputCallPlan>,
) -> Result<UnsafeExecutableMethodPlan, String> {
    let by_index = exact_interface_outputs
        .iter()
        .map(|(index, _, plan)| (*index, plan.clone()))
        .collect::<BTreeMap<_, _>>();
    let mut params = Vec::with_capacity(method.params.len());
    for (index, param) in method.params.iter().enumerate() {
        let abi_type = lower_abi_type(&param.typ)?;
        let kind = match by_index.get(&index) {
            Some(contract) => UnsafeParamKind::ExactInterfaceOutput(contract.clone()),
            None => UnsafeParamKind::DirectValue,
        };
        params.push(UnsafeParamPlan {
            index,
            name: param.name.clone(),
            direction: map_direction(param.direction),
            optional: param.optional,
            abi_type,
            kind,
        });
    }
    let return_kind = lower_return_kind(method)?;
    Ok(UnsafeExecutableMethodPlan {
        params,
        return_kind,
        outputs: Vec::new(),
        direct_return_output: None,
        exact_interface_output_call,
        raw_fallback_reasons: Vec::new(),
    })
}

fn build_manual_method_plan(
    method: &RawComMethod,
    capability: &MethodCapability,
) -> Result<UnsafeExecutableMethodPlan, String> {
    let manual_reasons = collect_manual_reasons(capability);
    let mut assigned = BTreeSet::<String>::new();
    let mut outputs = Vec::<UnsafeOutputPlan>::new();
    let mut params = Vec::with_capacity(method.params.len());

    for (index, param) in method.params.iter().enumerate() {
        let abi_type = lower_abi_type(&param.typ)?;
        let direction = map_direction(param.direction);
        let exact_reasons = parameter_manual_reasons(method, index)?;
        let has = |reason: &str| exact_reasons.iter().any(|value| value == reason);
        let pointee_reasons = exact_reasons
            .iter()
            .filter(|reason| is_pointee_reason(reason))
            .cloned()
            .collect::<Vec<_>>();
        let category = census_raw_base_category(&param.typ);
        let output = direction.is_output();
        let effective_depth = effective_pointer_depth(&param.typ);
        let effective_abi_pointer_depth = if category == "ComInterface" {
            effective_depth.saturating_add(1)
        } else {
            effective_depth
        };

        let (kind, consumed_reasons) =
            if output && has("missing_handle_ownership") && category == "Handle" {
                let mut param_reasons = vec!["missing_handle_ownership".to_string()];
                if has("mixed_pointer_constness") {
                    param_reasons.push("mixed_pointer_constness".into());
                }
                param_reasons.sort();
                param_reasons.dedup();
                let (handle_namespace, handle_name) = named_identity(&param.typ);
                let allowed_cleanups = allowed_handle_cleanups(&handle_namespace, &handle_name);
                let output_index = outputs.len();
                outputs.push(UnsafeOutputPlan {
                    source: UnsafeOutputSource::Param {
                        parameter_index: index,
                        parameter_name: param.name.clone(),
                        direction,
                        nullable: param.optional,
                    },
                    kind: UnsafeOutputKind::Handle {
                        handle_namespace,
                        handle_name,
                        allowed_cleanups,
                    },
                    reasons: param_reasons.clone(),
                });
                (UnsafeParamKind::Output { output_index }, param_reasons)
            } else if param.direction == RawParamDirection::InOut
                && category == "ComInterface"
                && effective_abi_pointer_depth == 2
                && has("missing_interface_replacement_contract")
            {
                let mut param_reasons = vec!["missing_interface_replacement_contract".to_string()];
                if has("mixed_pointer_constness") {
                    param_reasons.push("mixed_pointer_constness".into());
                }
                param_reasons.sort();
                param_reasons.dedup();
                let interface_iid = match &param.typ.native_type {
                    RawNativeType::Named { iid, .. } => iid.clone(),
                    _ => None,
                };
                (
                    UnsafeParamKind::Replacement(UnsafeReplacementPlan {
                        interface_iid,
                        nullable: param.optional,
                        reasons: param_reasons.clone(),
                    }),
                    param_reasons,
                )
            } else if output
                && effective_abi_pointer_depth >= 2
                && (has("missing_output_ownership")
                    || has("missing_allocator")
                    || (has("variant_safearray_element_contract")
                        && matches!(category, "Variant" | "SafeArray")))
            {
                let mut param_reasons = Vec::new();
                for reason in [
                    "missing_output_ownership",
                    "missing_allocator",
                    "variant_safearray_element_contract",
                    "mixed_pointer_constness",
                ] {
                    if has(reason) {
                        param_reasons.push(reason.into());
                    }
                }
                param_reasons.extend(pointee_reasons.iter().cloned());
                param_reasons.sort();
                param_reasons.dedup();
                let is_safe_array = category == "SafeArray";
                let allowed_ownerships = allowed_param_pointer_ownerships(category, param);
                let output_index = outputs.len();
                outputs.push(UnsafeOutputPlan {
                    source: UnsafeOutputSource::Param {
                        parameter_index: index,
                        parameter_name: param.name.clone(),
                        direction,
                        nullable: param.optional,
                    },
                    kind: UnsafeOutputKind::Pointer {
                        allowed_ownerships,
                        is_safe_array,
                        pointee_layouts: None,
                    },
                    reasons: param_reasons.clone(),
                });
                (UnsafeParamKind::Output { output_index }, param_reasons)
            } else if has("missing_count_relation")
                && (param.typ.pointer_depth > 0
                    || matches!(
                        &param.typ.native_type,
                        RawNativeType::Array(_) | RawNativeType::FixedArray { .. }
                    )
                    || matches!(
                        category,
                        "Pointer" | "DataPointer" | "StringPointer" | "CountedBuffer"
                    ))
            {
                let mut param_reasons = vec!["missing_count_relation".to_string()];
                for reason in ["mixed_pointer_constness", "unknown_string_encoding"] {
                    if has(reason) {
                        param_reasons.push(reason.into());
                    }
                }
                param_reasons.extend(pointee_reasons.iter().cloned());
                param_reasons.sort();
                param_reasons.dedup();
                let fixed_element_count = match &param.typ.native_type {
                    RawNativeType::FixedArray { count, .. } => Some(*count),
                    _ => param
                        .native_array
                        .as_ref()
                        .and_then(|relation| relation.count_const)
                        .filter(|&count| count > 0),
                };
                let element_layouts = convert_layouts(buffer_element_layouts(&param.typ));
                (
                    UnsafeParamKind::Buffer(UnsafeBufferPlan {
                        direction,
                        nullable: param.optional,
                        fixed_element_count,
                        element_layouts,
                        reasons: param_reasons.clone(),
                    }),
                    param_reasons,
                )
            } else if (!pointee_reasons.is_empty()
                && (param.typ.pointer_depth > 0
                    || matches!(category, "NativeStruct" | "NativeUnion" | "DataPointer")))
                || (!output
                    && has("variant_safearray_element_contract")
                    && matches!(category, "Variant" | "SafeArray"))
            {
                let mut param_reasons = pointee_reasons;
                for reason in [
                    "variant_safearray_element_contract",
                    "mixed_pointer_constness",
                ] {
                    if has(reason) {
                        param_reasons.push(reason.into());
                    }
                }
                param_reasons.sort();
                param_reasons.dedup();
                let layouts = convert_layouts(parameter_pointee_layouts(param));
                (
                    UnsafeParamKind::Pointee(UnsafePointeePlan {
                        direction,
                        nullable: param.optional,
                        layouts,
                        reasons: param_reasons.clone(),
                    }),
                    param_reasons,
                )
            } else if !exact_reasons.is_empty() {
                let mut param_reasons = exact_reasons;
                param_reasons.sort();
                param_reasons.dedup();
                (
                    UnsafeParamKind::RawFallback {
                        reasons: param_reasons.clone(),
                    },
                    param_reasons,
                )
            } else if output && abi_type == UnsafeAbiType::Pointer {
                let pointee_layouts = convert_layouts(parameter_pointee_layouts(param));
                (
                    UnsafeParamKind::WritableStorage { pointee_layouts },
                    Vec::new(),
                )
            } else {
                (UnsafeParamKind::DirectValue, Vec::new())
            };

        for reason in consumed_reasons {
            assigned.insert(reason);
        }
        params.push(UnsafeParamPlan {
            index,
            name: param.name.clone(),
            direction,
            optional: param.optional,
            abi_type,
            kind,
        });
    }

    let return_kind = lower_return_kind(method)?;
    let ret_reasons = return_manual_reasons(method);
    let mut direct_return_output = None;
    let mut raw_fallback_reasons = Vec::new();

    if !ret_reasons.is_empty() {
        let ret_category = census_raw_base_category(&method.return_type);
        let ret_effective_depth = effective_pointer_depth(&method.return_type);
        if ret_category == "Handle" && method.return_type.pointer_depth == 0 {
            let (handle_namespace, handle_name) = named_identity(&method.return_type);
            let allowed_cleanups = allowed_handle_cleanups(&handle_namespace, &handle_name);
            let output_index = outputs.len();
            outputs.push(UnsafeOutputPlan {
                source: UnsafeOutputSource::DirectReturn,
                kind: UnsafeOutputKind::Handle {
                    handle_namespace,
                    handle_name,
                    allowed_cleanups,
                },
                reasons: ret_reasons.clone(),
            });
            direct_return_output = Some(output_index);
            for reason in ret_reasons {
                assigned.insert(reason);
            }
        } else if ret_effective_depth > 0
            || matches!(
                ret_category,
                "Pointer" | "DataPointer" | "StringPointer" | "SafeArray" | "CountedBuffer"
            )
        {
            let is_safe_array = ret_category == "SafeArray";
            let allowed_ownerships = allowed_direct_return_pointer_ownerships(ret_category);
            let pointee_layouts = Some(convert_layouts(type_pointee_layouts(&method.return_type)));
            let output_index = outputs.len();
            outputs.push(UnsafeOutputPlan {
                source: UnsafeOutputSource::DirectReturn,
                kind: UnsafeOutputKind::Pointer {
                    allowed_ownerships,
                    is_safe_array,
                    pointee_layouts,
                },
                reasons: ret_reasons.clone(),
            });
            direct_return_output = Some(output_index);
            for reason in ret_reasons {
                assigned.insert(reason);
            }
        } else {
            raw_fallback_reasons.extend(ret_reasons);
        }
    }

    for reason in manual_reasons {
        if !assigned.contains(&reason) && !raw_fallback_reasons.contains(&reason) {
            raw_fallback_reasons.push(reason);
        }
    }
    raw_fallback_reasons.sort();
    raw_fallback_reasons.dedup();

    Ok(UnsafeExecutableMethodPlan {
        params,
        return_kind,
        outputs,
        direct_return_output,
        exact_interface_output_call: None,
        raw_fallback_reasons,
    })
}

fn allowed_handle_cleanups(namespace: &str, name: &str) -> Vec<UnsafeHandleCleanupKind> {
    use UnsafeHandleCleanupKind::*;
    match (namespace, name) {
        (
            "Windows.Win32.Graphics.Gdi",
            "HBITMAP" | "HBRUSH" | "HFONT" | "HPEN" | "HRGN" | "HPALETTE" | "HGDIOBJ",
        ) => vec![DeleteObject, Borrowed, Raw],
        ("Windows.Win32.UI.WindowsAndMessaging", "HICON") => vec![DestroyIcon, Borrowed, Raw],
        ("Windows.Win32.UI.WindowsAndMessaging", "HMENU") => vec![DestroyMenu, Borrowed, Raw],
        ("Windows.Win32.System.Registry", "HKEY") => vec![RegCloseKey, Borrowed, Raw],
        ("Windows.Win32.Foundation", "HANDLE") => vec![CloseHandle, Borrowed, Raw],
        // Non-closable, paired-release (e.g., HDC requiring ReleaseDC rather
        // than DeleteDC), or unowned handles fail closed.
        _ => vec![Borrowed, Raw],
    }
}

fn is_const_string_pointer(typ: &RawComType) -> bool {
    if typ.constness == RawConstness::Const {
        return true;
    }
    if let RawNativeType::Named {
        namespace, name, ..
    } = &typ.native_type
        && namespace == "Windows.Win32.Foundation"
        && matches!(name.as_str(), "PCWSTR" | "LPCWSTR" | "PCSTR" | "LPCSTR")
    {
        return true;
    }
    typ.underlying
        .as_deref()
        .is_some_and(is_const_string_pointer)
}

fn is_const_string_pointer_param(param: &RawComParam) -> bool {
    param.const_attribute || is_const_string_pointer(&param.typ)
}

fn allowed_param_pointer_ownerships(
    category: &str,
    param: &RawComParam,
) -> Vec<UnsafePointerOwnershipKind> {
    use UnsafePointerOwnershipKind::*;
    match category {
        "SafeArray" => vec![SafeArray, Borrowed, Raw],
        "Bstr" => vec![Bstr, Borrowed, Raw],
        "StringPointer" if is_const_string_pointer_param(param) => vec![Borrowed, Raw],
        "StringPointer" => vec![CoTaskMem, LocalAlloc, GlobalAlloc, Borrowed, Raw],
        _ => UnsafePointerOwnershipKind::ALL.to_vec(),
    }
}

fn allowed_direct_return_pointer_ownerships(category: &str) -> Vec<UnsafePointerOwnershipKind> {
    use UnsafePointerOwnershipKind::*;
    match category {
        "SafeArray" => vec![SafeArray, Borrowed, Raw],
        "Bstr" => vec![Bstr, Borrowed, Raw],
        // Direct-return getters (e.g., ID3DBlob::GetBufferPointer) typically
        // return interior/borrowed pointers and do not prove a standard allocator.
        _ => vec![Borrowed, Raw],
    }
}

fn is_pointee_reason(reason: &str) -> bool {
    matches!(
        reason,
        "external_pointee_storage" | "opaque_pointee_contract" | "nested_pointer_lifetime"
    ) || reason.starts_with("pointee_")
}

fn map_direction(direction: RawParamDirection) -> UnsafeParamDirection {
    match direction {
        RawParamDirection::In => UnsafeParamDirection::In,
        RawParamDirection::Out => UnsafeParamDirection::Out,
        RawParamDirection::InOut => UnsafeParamDirection::InOut,
    }
}

fn named_identity(typ: &RawComType) -> (String, String) {
    match &typ.native_type {
        RawNativeType::Named {
            namespace, name, ..
        } => (namespace.clone(), name.clone()),
        _ => (String::new(), String::new()),
    }
}

fn convert_layouts(
    layouts: BTreeMap<String, Option<RawPointeeLayout>>,
) -> BTreeMap<String, Option<UnsafeNativeLayout>> {
    layouts
        .into_iter()
        .map(|(target, layout)| {
            (
                target,
                layout.map(|layout| UnsafeNativeLayout {
                    size: layout.size,
                    alignment: layout.alignment,
                }),
            )
        })
        .collect()
}

fn lower_return_kind(method: &RawComMethod) -> Result<UnsafeReturnKind, String> {
    let typ = &method.return_type;
    if typ.pointer_depth == 0 && matches!(typ.native_type, RawNativeType::Void) {
        return Ok(UnsafeReturnKind::Void);
    }
    if typ.pointer_depth == 0
        && matches!(
            &typ.native_type,
            RawNativeType::Named {
                namespace,
                name,
                ..
            } if namespace == "Windows.Win32.Foundation" && name == "HRESULT"
        )
    {
        return Ok(UnsafeReturnKind::HResult {
            semantic: method.semantic_hresult.is_some(),
        });
    }
    Ok(UnsafeReturnKind::Value(lower_abi_type(typ)?))
}

fn lower_abi_type(typ: &RawComType) -> Result<UnsafeAbiType, String> {
    if typ.pointer_depth > 0 {
        return Ok(UnsafeAbiType::Pointer);
    }
    let category = census_raw_base_category(typ);
    Ok(match &typ.native_type {
        RawNativeType::Bool => UnsafeAbiType::Bool,
        RawNativeType::I8 => UnsafeAbiType::I8,
        RawNativeType::U8 => UnsafeAbiType::U8,
        RawNativeType::I16 => UnsafeAbiType::I16,
        RawNativeType::U16 | RawNativeType::Char16 => UnsafeAbiType::U16,
        RawNativeType::I32 => UnsafeAbiType::I32,
        RawNativeType::U32 => UnsafeAbiType::U32,
        RawNativeType::I64 => UnsafeAbiType::I64,
        RawNativeType::U64 => UnsafeAbiType::U64,
        RawNativeType::F32 => UnsafeAbiType::F32,
        RawNativeType::F64 => UnsafeAbiType::F64,
        RawNativeType::ISize => UnsafeAbiType::ISize,
        RawNativeType::USize => UnsafeAbiType::USize,
        RawNativeType::Named { .. } if category == "Guid" => UnsafeAbiType::Guid,
        RawNativeType::Named { .. } if category == "Bstr" => UnsafeAbiType::Bstr,
        RawNativeType::Named { .. } | RawNativeType::String if category == "HString" => {
            UnsafeAbiType::HString
        }
        RawNativeType::Named { iid: Some(iid), .. } if category == "ComInterface" => {
            UnsafeAbiType::ComInterface { iid: iid.clone() }
        }
        RawNativeType::Named {
            namespace, name, ..
        } if category == "Handle" => UnsafeAbiType::Handle {
            namespace: namespace.clone(),
            name: name.clone(),
        },
        RawNativeType::Named { .. }
            if matches!(
                category,
                "Pointer"
                    | "DataPointer"
                    | "StringPointer"
                    | "CountedBuffer"
                    | "SafeArray"
                    | "FunctionPointer"
            ) =>
        {
            UnsafeAbiType::Pointer
        }
        RawNativeType::Named { .. } if category == "Scalar" || category == "Enum" => {
            let underlying = typ
                .underlying
                .as_deref()
                .ok_or_else(|| format!("Named {category} has no underlying ABI"))?;
            lower_abi_type(underlying)?
        }
        RawNativeType::Named {
            namespace,
            name,
            layout: Some(layout),
            ..
        } if matches!(category, "NativeStruct" | "NativeUnion") => {
            let (is_union, descriptor) = raw_aggregate_descriptor(namespace, name, layout)?;
            UnsafeAbiType::NativeAggregate {
                namespace: namespace.clone(),
                name: name.clone(),
                is_union,
                descriptor,
            }
        }
        RawNativeType::Named { .. } if category == "Variant" => UnsafeAbiType::Variant,
        RawNativeType::Named { .. } if category == "PropVariant" => UnsafeAbiType::PropVariant,
        RawNativeType::Named { .. } if category == "DispatchParams" => {
            UnsafeAbiType::DispatchParams
        }
        RawNativeType::Named { .. } if category == "ExcepInfo" => UnsafeAbiType::ExcepInfo,
        RawNativeType::Named { .. } if category == "StatStg" => UnsafeAbiType::StatStg,
        RawNativeType::Object | RawNativeType::Array(_) | RawNativeType::FixedArray { .. } => {
            UnsafeAbiType::Pointer
        }
        RawNativeType::Void
        | RawNativeType::String
        | RawNativeType::Unknown(_)
        | RawNativeType::Named { .. } => {
            return Err(format!(
                "Unsupported metadata-complete generated type ({category}): {:?}",
                typ.native_type,
            ));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codegen::com::capability::MetadataFileIdentity;
    use crate::com_metadata::{
        InterfaceMeta, MethodMeta, RawLayoutKind, RawNamedKind, RawNativeField, RawNativeLayout,
        RawNativeLayoutSet, RawPacking, RawSafeArrayEvidence, RawSafeArrayOwnership,
        RawSafeArrayVartype, RawStringEncoding, RawStringPointerArray,
    };

    fn raw(native_type: RawNativeType, pointer_depth: usize) -> RawComType {
        RawComType {
            native_type,
            underlying: None,
            pointer_depth,
            constness: RawConstness::Unspecified,
        }
    }

    fn make_method(
        name: &str,
        slot: usize,
        params: Vec<RawComParam>,
        return_type: RawComType,
    ) -> RawComMethod {
        RawComMethod {
            declaring_namespace: "Tests".into(),
            declaring_interface: "IPlan".into(),
            declaring_iid: "00000000-0000-0000-c000-000000000046".into(),
            metadata_name: name.into(),
            projected_name: name.into(),
            vtable_index: slot,
            params,
            return_type,
            semantic_hresult: None,
            enumerator_next: None,
            exact_contract: None,
            interface_replacement_contracts: Vec::new(),
            output_ownership_contracts: Vec::new(),
            exact_null_input_contracts: Vec::new(),
            exact_parameter_direction_contracts: Vec::new(),
            exact_interface_output_call: None,
            safe_array_contract_error: None,
        }
    }

    fn make_param(name: &str, typ: RawComType, direction: RawParamDirection) -> RawComParam {
        RawComParam {
            name: name.into(),
            typ,
            direction,
            optional: false,
            const_attribute: false,
            native_array: None,
            string_pointer_array: None,
            free_with: None,
            safe_array_evidence: None,
            exact_interface_output: None,
        }
    }

    fn make_interface(raw_methods: Vec<RawComMethod>) -> ComInterfaceMeta {
        let methods = raw_methods
            .iter()
            .map(|method| MethodMeta {
                name: method.metadata_name.clone(),
                vtable_index: method.vtable_index,
                ..MethodMeta::default()
            })
            .collect();
        ComInterfaceMeta {
            interface: InterfaceMeta {
                namespace: "Tests".into(),
                name: "IPlan".into(),
                iid: "00000000-0000-0000-c000-000000000046".into(),
                methods,
                ..InterfaceMeta::default()
            },
            base_offset: 3,
            is_iunknown_rooted: true,
            base_chain: Vec::new(),
            base_iids: Vec::new(),
            coclass_clsid: None,
            coclass_name: None,
            own_methods_start: 3,
            referenced_enums: Vec::new(),
            raw_referenced_enums: Some(Vec::new()),
            raw_methods: Some(raw_methods),
        }
    }

    fn make_identity() -> MetadataSetIdentity {
        MetadataSetIdentity {
            set_sha256: "00".into(),
            files: vec![MetadataFileIdentity {
                file: "test.winmd".into(),
                package: "test-metadata".into(),
                version: "1".into(),
                sha256: "00".into(),
            }],
            definition_files: BTreeMap::new(),
        }
    }

    fn single_pointer_field_layout() -> RawNativeLayoutSet {
        RawNativeLayoutSet {
            recursive: false,
            variants: vec![RawNativeLayout {
                architectures: 0b111,
                kind: RawLayoutKind::Sequential,
                packing: RawPacking::Default,
                declared_size: None,
                fields: vec![RawNativeField {
                    name: "Value".into(),
                    typ: raw(RawNativeType::Void, 1),
                    explicit_offset: None,
                    fixed_count: None,
                    bitfield: false,
                    flexible_array: false,
                }],
                is_union: false,
            }],
        }
    }

    #[test]
    fn confirmed_handle_does_not_leak_nested_pointer_lifetime_while_arbitrary_struct_does() {
        let hdc = RawComType {
            native_type: RawNativeType::Named {
                namespace: "Windows.Win32.Graphics.Gdi".into(),
                name: "HDC".into(),
                kind: RawNamedKind::Struct,
                iid: None,
                layout: Some(Box::new(single_pointer_field_layout())),
            },
            underlying: Some(Box::new(raw(RawNativeType::Void, 1))),
            pointer_depth: 1,
            constness: RawConstness::Mutable,
        };
        let arbitrary = RawComType {
            native_type: RawNativeType::Named {
                namespace: "Tests".into(),
                name: "OpaqueWrapper".into(),
                kind: RawNamedKind::Struct,
                iid: None,
                layout: Some(Box::new(single_pointer_field_layout())),
            },
            underlying: None,
            pointer_depth: 1,
            constness: RawConstness::Mutable,
        };
        let meta = make_interface(vec![
            make_method(
                "GetDC",
                3,
                vec![make_param("hdc", hdc, RawParamDirection::Out)],
                raw(RawNativeType::Void, 0),
            ),
            make_method(
                "UseOpaque",
                4,
                vec![make_param("wrapper", arbitrary, RawParamDirection::In)],
                raw(RawNativeType::Void, 0),
            ),
        ]);
        let plan = plan_unsafe_interface_with_metadata(&meta, &make_identity()).unwrap();
        assert_eq!(plan.raw_fallback_param_count(), 0);
        assert_eq!(plan.raw_fallback_method_count(), 0);

        let get_dc = &plan.methods[0];
        assert!(
            !get_dc
                .reasons
                .iter()
                .any(|reason| reason == "nested_pointer_lifetime")
        );
        let get_dc_exec = get_dc.executable.as_ref().unwrap();
        assert!(matches!(
            &get_dc_exec.outputs[0].kind,
            UnsafeOutputKind::Handle {
                handle_namespace,
                handle_name,
                allowed_cleanups,
            } if handle_namespace == "Windows.Win32.Graphics.Gdi"
                && handle_name == "HDC"
                && allowed_cleanups == &[
                    UnsafeHandleCleanupKind::Borrowed,
                    UnsafeHandleCleanupKind::Raw,
                ]
        ));

        let use_opaque = &plan.methods[1];
        assert!(
            use_opaque
                .reasons
                .iter()
                .any(|reason| reason == "nested_pointer_lifetime")
        );
        let use_opaque_exec = use_opaque.executable.as_ref().unwrap();
        assert!(matches!(
            &use_opaque_exec.params[0].kind,
            UnsafeParamKind::Pointee(pointee) if pointee.direction == UnsafeParamDirection::In
        ));
    }

    #[test]
    fn effective_pointer_depth_handles_typedef_pointers_and_triple_pointers() {
        let lpvoid_out = RawComType {
            native_type: RawNativeType::Named {
                namespace: "Windows.Win32.Foundation".into(),
                name: "LPVOID".into(),
                kind: RawNamedKind::Struct,
                iid: None,
                layout: None,
            },
            underlying: Some(Box::new(raw(RawNativeType::Void, 1))),
            pointer_depth: 1,
            constness: RawConstness::Mutable,
        };
        let triple_void_out = raw(RawNativeType::Void, 3);
        let meta = make_interface(vec![
            make_method(
                "OutLpvoid",
                3,
                vec![make_param("ppv", lpvoid_out, RawParamDirection::Out)],
                raw(RawNativeType::Void, 0),
            ),
            make_method(
                "OutTriple",
                4,
                vec![make_param("pppv", triple_void_out, RawParamDirection::Out)],
                raw(RawNativeType::Void, 0),
            ),
        ]);
        let plan = plan_unsafe_interface_with_metadata(&meta, &make_identity()).unwrap();
        assert_eq!(plan.raw_fallback_param_count(), 0);
        assert_eq!(plan.raw_fallback_method_count(), 0);
        for method in &plan.methods {
            let exec = method.executable.as_ref().unwrap();
            assert!(matches!(
                exec.params[0].kind,
                UnsafeParamKind::Output { output_index: 0 }
            ));
            assert!(matches!(
                exec.outputs[0].kind,
                UnsafeOutputKind::Pointer {
                    is_safe_array: false,
                    ..
                }
            ));
        }
    }

    #[test]
    fn variant_safearray_in_and_out_classify_without_raw_fallback() {
        let sa_type = |depth: usize| {
            raw(
                RawNativeType::Named {
                    namespace: "Windows.Win32.System.Com".into(),
                    name: "SAFEARRAY".into(),
                    kind: RawNamedKind::Struct,
                    iid: None,
                    layout: None,
                },
                depth,
            )
        };
        let mut sa_out = make_param("outSa", sa_type(2), RawParamDirection::Out);
        sa_out.safe_array_evidence = Some(RawSafeArrayEvidence {
            declaring_namespace: "Tests",
            declaring_interface: "IPlan",
            declaring_iid: "00000000-0000-0000-c000-000000000046",
            method_name: "GetSa",
            vtable_index: 3,
            parameter_index: 0,
            parameter_name: "outSa",
            element_vartype: RawSafeArrayVartype::Variant,
            element_iid: None,
            ownership: RawSafeArrayOwnership::OwnedOutput,
            raw_method_shape: "",
            reason: "test",
            citation: "test",
        });
        let mut sa_in = make_param("inSa", sa_type(1), RawParamDirection::In);
        sa_in.safe_array_evidence = Some(RawSafeArrayEvidence {
            declaring_namespace: "Tests",
            declaring_interface: "IPlan",
            declaring_iid: "00000000-0000-0000-c000-000000000046",
            method_name: "PutSa",
            vtable_index: 4,
            parameter_index: 0,
            parameter_name: "inSa",
            element_vartype: RawSafeArrayVartype::Variant,
            element_iid: None,
            ownership: RawSafeArrayOwnership::BorrowedInput,
            raw_method_shape: "",
            reason: "test",
            citation: "test",
        });
        let meta = make_interface(vec![
            make_method("GetSa", 3, vec![sa_out], raw(RawNativeType::Void, 0)),
            make_method("PutSa", 4, vec![sa_in], raw(RawNativeType::Void, 0)),
        ]);
        let plan = plan_unsafe_interface_with_metadata(&meta, &make_identity()).unwrap();
        assert_eq!(plan.raw_fallback_param_count(), 0);
        assert_eq!(plan.raw_fallback_method_count(), 0);

        let out_exec = plan.methods[0].executable.as_ref().unwrap();
        assert!(matches!(
            &out_exec.outputs[0].kind,
            UnsafeOutputKind::Pointer {
                is_safe_array: true,
                allowed_ownerships,
                ..
            } if allowed_ownerships == &[
                UnsafePointerOwnershipKind::SafeArray,
                UnsafePointerOwnershipKind::Borrowed,
                UnsafePointerOwnershipKind::Raw,
            ]
        ));

        let in_exec = plan.methods[1].executable.as_ref().unwrap();
        assert!(matches!(
            &in_exec.params[0].kind,
            UnsafeParamKind::Pointee(pointee) if pointee.direction == UnsafeParamDirection::In
        ));
    }

    #[test]
    fn unmodeled_custom_manual_reason_still_fails_closed_to_raw_fallback() {
        let mut unknown_str = make_param("text", raw(RawNativeType::U32, 0), RawParamDirection::In);
        unknown_str.string_pointer_array = Some(RawStringPointerArray {
            encoding: RawStringEncoding::Unknown,
            pointer_depth: 1,
            constness: RawConstness::Const,
            ownership: crate::com_metadata::RawElementOwnership::Unknown,
        });
        let meta = make_interface(vec![make_method(
            "Custom",
            3,
            vec![unknown_str],
            raw(RawNativeType::Void, 0),
        )]);
        let plan = plan_unsafe_interface_with_metadata(&meta, &make_identity()).unwrap();
        assert_eq!(plan.raw_fallback_param_count(), 1);
        assert_eq!(plan.raw_fallback_method_count(), 1);
        let exec = plan.methods[0].executable.as_ref().unwrap();
        assert!(matches!(
            &exec.params[0].kind,
            UnsafeParamKind::RawFallback { reasons } if reasons == &vec!["unknown_string_encoding".to_string()]
        ));
    }

    #[test]
    fn allowed_cleanups_and_ownerships_fail_closed_by_exact_resource_identity() {
        use UnsafeHandleCleanupKind as H;
        use UnsafePointerOwnershipKind as P;

        // Handle cleanup matrix across every Win32 handle family.
        let handle_cases: &[(&str, &str, &[H])] = &[
            (
                "Windows.Win32.Graphics.Gdi",
                "HBITMAP",
                &[H::DeleteObject, H::Borrowed, H::Raw],
            ),
            (
                "Windows.Win32.Graphics.Gdi",
                "HGDIOBJ",
                &[H::DeleteObject, H::Borrowed, H::Raw],
            ),
            ("Windows.Win32.Graphics.Gdi", "HDC", &[H::Borrowed, H::Raw]),
            (
                "Windows.Win32.UI.WindowsAndMessaging",
                "HICON",
                &[H::DestroyIcon, H::Borrowed, H::Raw],
            ),
            (
                "Windows.Win32.UI.WindowsAndMessaging",
                "HMENU",
                &[H::DestroyMenu, H::Borrowed, H::Raw],
            ),
            (
                "Windows.Win32.System.Registry",
                "HKEY",
                &[H::RegCloseKey, H::Borrowed, H::Raw],
            ),
            (
                "Windows.Win32.Foundation",
                "HANDLE",
                &[H::CloseHandle, H::Borrowed, H::Raw],
            ),
            ("Windows.Win32.Foundation", "HWND", &[H::Borrowed, H::Raw]),
            (
                "Windows.Win32.UI.WindowsAndMessaging",
                "HMONITOR",
                &[H::Borrowed, H::Raw],
            ),
            (
                "Windows.Win32.Foundation",
                "HMODULE",
                &[H::Borrowed, H::Raw],
            ),
            (
                "Windows.Win32.Foundation",
                "HINSTANCE",
                &[H::Borrowed, H::Raw],
            ),
        ];
        for (ns, name, expected) in handle_cases {
            let handle_ty = RawComType {
                native_type: RawNativeType::Named {
                    namespace: (*ns).into(),
                    name: (*name).into(),
                    kind: RawNamedKind::Struct,
                    iid: None,
                    layout: None,
                },
                underlying: Some(Box::new(raw(RawNativeType::Void, 1))),
                pointer_depth: 1,
                constness: RawConstness::Mutable,
            };
            let direct_ty = RawComType {
                pointer_depth: 0,
                ..handle_ty.clone()
            };
            let meta = make_interface(vec![
                make_method(
                    "OutHandle",
                    3,
                    vec![make_param("h", handle_ty, RawParamDirection::Out)],
                    raw(RawNativeType::Void, 0),
                ),
                make_method("RetHandle", 4, Vec::new(), direct_ty),
            ]);
            let plan = plan_unsafe_interface_with_metadata(&meta, &make_identity()).unwrap();
            for method_idx in [0, 1] {
                let exec = plan.methods[method_idx].executable.as_ref().unwrap();
                match &exec.outputs[0].kind {
                    UnsafeOutputKind::Handle {
                        allowed_cleanups, ..
                    } => assert_eq!(allowed_cleanups.as_slice(), *expected, "{ns}.{name}"),
                    other => panic!("expected Handle output for {ns}.{name}, got {other:?}"),
                }
            }
        }

        // Direct-return void* fails closed to [Borrowed, Raw].
        let meta = make_interface(vec![make_method(
            "GetData",
            3,
            Vec::new(),
            raw(RawNativeType::Void, 1),
        )]);
        let plan = plan_unsafe_interface_with_metadata(&meta, &make_identity()).unwrap();
        let exec = plan.methods[0].executable.as_ref().unwrap();
        match &exec.outputs[0].kind {
            UnsafeOutputKind::Pointer {
                allowed_ownerships,
                is_safe_array,
                ..
            } => {
                assert!(!is_safe_array);
                assert_eq!(allowed_ownerships.as_slice(), &[P::Borrowed, P::Raw]);
            }
            other => panic!("expected Pointer direct return, got {other:?}"),
        }

        // Const string pointers (PCWSTR*, PCSTR*, const PWSTR*) fail closed to
        // [Borrowed, Raw], while mutable PWSTR* keeps allocator-backed options.
        let make_str_out = |name: &str, constness: RawConstness| RawComType {
            native_type: RawNativeType::Named {
                namespace: "Windows.Win32.Foundation".into(),
                name: name.into(),
                kind: RawNamedKind::Struct,
                iid: None,
                layout: None,
            },
            underlying: Some(Box::new(raw(RawNativeType::Char16, 1))),
            pointer_depth: 1,
            constness,
        };
        let mut const_attr_pwstr = make_param(
            "s",
            make_str_out("PWSTR", RawConstness::Mutable),
            RawParamDirection::Out,
        );
        const_attr_pwstr.const_attribute = true;
        let str_meta = make_interface(vec![
            make_method(
                "OutPcwstr",
                3,
                vec![make_param(
                    "s",
                    make_str_out("PCWSTR", RawConstness::Mutable),
                    RawParamDirection::Out,
                )],
                raw(RawNativeType::Void, 0),
            ),
            make_method(
                "OutPcstr",
                4,
                vec![make_param(
                    "s",
                    make_str_out("PCSTR", RawConstness::Mutable),
                    RawParamDirection::Out,
                )],
                raw(RawNativeType::Void, 0),
            ),
            make_method(
                "OutConstPwstr",
                5,
                vec![make_param(
                    "s",
                    make_str_out("PWSTR", RawConstness::Const),
                    RawParamDirection::Out,
                )],
                raw(RawNativeType::Void, 0),
            ),
            make_method(
                "OutConstAttrPwstr",
                6,
                vec![const_attr_pwstr],
                raw(RawNativeType::Void, 0),
            ),
            make_method(
                "OutMutablePwstr",
                7,
                vec![make_param(
                    "s",
                    make_str_out("PWSTR", RawConstness::Mutable),
                    RawParamDirection::Out,
                )],
                raw(RawNativeType::Void, 0),
            ),
        ]);
        let str_plan = plan_unsafe_interface_with_metadata(&str_meta, &make_identity()).unwrap();
        for idx in [0, 1, 2, 3] {
            let exec = str_plan.methods[idx].executable.as_ref().unwrap();
            match &exec.outputs[0].kind {
                UnsafeOutputKind::Pointer {
                    allowed_ownerships, ..
                } => assert_eq!(allowed_ownerships.as_slice(), &[P::Borrowed, P::Raw]),
                other => panic!("expected Pointer output, got {other:?}"),
            }
        }
        let mutable_exec = str_plan.methods[4].executable.as_ref().unwrap();
        match &mutable_exec.outputs[0].kind {
            UnsafeOutputKind::Pointer {
                allowed_ownerships, ..
            } => assert_eq!(
                allowed_ownerships.as_slice(),
                &[
                    P::CoTaskMem,
                    P::LocalAlloc,
                    P::GlobalAlloc,
                    P::Borrowed,
                    P::Raw,
                ]
            ),
            other => panic!("expected Pointer output, got {other:?}"),
        }
    }
}
