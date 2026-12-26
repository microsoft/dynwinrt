// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Mutex, OnceLock, RwLock};

use sha2::{Digest, Sha256};
use windows_metadata::{AsRow, HasAttributes, reader};

pub use crate::contract_registry::ComStandardRule as RawComStandardRule;
pub use crate::contract_registry::ContractKind as RawContractKind;
pub use crate::contract_registry::ExactFamilyId as RawExactFamilyId;
use crate::contract_registry::adapters;
use crate::types::TypeMeta;

#[path = "com_automation_contracts.rs"]
pub(crate) mod automation;
#[path = "com_borrowed_metadata.rs"]
pub mod borrowed;
#[path = "com_completion_metadata.rs"]
pub mod completion;
#[cfg(test)]
#[path = "com_contract_registry_tests.rs"]
mod contract_registry_tests;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawConstness {
    Const,
    Mutable,
    Mixed,
    Unspecified,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawNamedKind {
    Interface,
    Enum,
    Struct,
    Delegate,
    RuntimeClass,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawLayoutKind {
    Sequential,
    Explicit,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawPacking {
    Default,
    Explicit(u16),
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawNativeField {
    pub name: String,
    pub typ: RawComType,
    pub explicit_offset: Option<usize>,
    pub fixed_count: Option<usize>,
    pub bitfield: bool,
    pub flexible_array: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawNativeLayout {
    /// SupportedArchitectureAttribute mask: x86=1, x64=2, ARM64=4.
    pub architectures: u8,
    pub kind: RawLayoutKind,
    pub packing: RawPacking,
    pub declared_size: Option<usize>,
    pub fields: Vec<RawNativeField>,
    /// Win32 metadata uses explicit layout for C unions. Synthetic metadata
    /// tests may set this to false to exercise non-overlapping explicit PODs.
    pub is_union: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawNativeLayoutSet {
    pub recursive: bool,
    pub variants: Vec<RawNativeLayout>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawNativeType {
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
    Char16,
    ISize,
    USize,
    String,
    Object,
    Named {
        namespace: String,
        name: String,
        kind: RawNamedKind,
        iid: Option<String>,
        layout: Option<Box<RawNativeLayoutSet>>,
    },
    Array(Box<RawComType>),
    FixedArray {
        element: Box<RawComType>,
        count: usize,
    },
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawComType {
    pub native_type: RawNativeType,
    pub underlying: Option<Box<RawComType>>,
    pub pointer_depth: usize,
    /// Constness shared by every pointer level. Mixed per-level qualifiers
    /// become `Unspecified` and fail semantic validation until modeled
    /// explicitly.
    pub constness: RawConstness,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawParamDirection {
    In,
    Out,
    InOut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawStringEncoding {
    Utf16,
    Ansi,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawElementOwnership {
    Borrowed,
    CoTaskMemOwned,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawStringPointerArray {
    pub encoding: RawStringEncoding,
    pub pointer_depth: usize,
    pub constness: RawConstness,
    pub ownership: RawElementOwnership,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawArrayRelation {
    pub count_param_index: Option<usize>,
    pub count_const: Option<usize>,
    pub actual_length_param_index: Option<usize>,
    pub unit: RawCountUnit,
    pub two_call: bool,
    pub projected_capacity: bool,
    pub constness: Option<RawConstness>,
    pub evidence: Vec<RawEvidence>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawEnumeratorNext {
    pub capacity_param_index: usize,
    pub values_param_index: usize,
    pub fetched_param_index: usize,
    pub fetched_optional_for_single: bool,
    pub evidence: RawEvidence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawCountUnit {
    Elements,
    Bytes,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawEvidence {
    MetadataAttribute(&'static str),
    ComStandard(crate::contract_registry::ComStandardRule),
    ExactRegistry {
        entry_id: String,
        family_id: crate::contract_registry::ExactFamilyId,
        contract_kind: crate::contract_registry::ContractKind,
        reason: String,
        citation: String,
    },
}

impl RawEvidence {
    pub fn exact_registry(
        entry_id: impl Into<String>,
        family_id: crate::contract_registry::ExactFamilyId,
        contract_kind: crate::contract_registry::ContractKind,
        reason: impl Into<String>,
        citation: impl Into<String>,
    ) -> Self {
        Self::ExactRegistry {
            entry_id: entry_id.into(),
            family_id,
            contract_kind,
            reason: reason.into(),
            citation: citation.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawFreeWith {
    pub function: String,
    pub evidence: RawEvidence,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawComParam {
    pub name: String,
    pub typ: RawComType,
    pub direction: RawParamDirection,
    pub optional: bool,
    pub const_attribute: bool,
    pub native_array: Option<RawArrayRelation>,
    pub string_pointer_array: Option<RawStringPointerArray>,
    pub free_with: Option<RawFreeWith>,
    pub safe_array_evidence: Option<RawSafeArrayEvidence>,
    pub exact_interface_output: Option<RawExactInterfaceOutputContract>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawExactInterfaceOutputContract {
    pub interface_iid: String,
    pub argument_optional: bool,
    pub nullable_on_success: bool,
    pub evidence: RawEvidence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawSafeArrayVartype {
    I4,
    Ui1,
    Ui4,
    R8,
    Bstr,
    Unknown,
    Variant,
}

impl RawSafeArrayVartype {
    pub const fn value(self) -> u16 {
        match self {
            Self::I4 => 3,
            Self::R8 => 5,
            Self::Bstr => 8,
            Self::Variant => 12,
            Self::Unknown => 13,
            Self::Ui1 => 17,
            Self::Ui4 => 19,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawSafeArrayOwnership {
    BorrowedInput,
    OwnedOutput,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawSafeArrayEvidence {
    pub declaring_namespace: &'static str,
    pub declaring_interface: &'static str,
    pub declaring_iid: &'static str,
    pub method_name: &'static str,
    pub vtable_index: usize,
    pub parameter_index: usize,
    pub parameter_name: &'static str,
    pub element_vartype: RawSafeArrayVartype,
    pub element_iid: Option<&'static str>,
    pub ownership: RawSafeArrayOwnership,
    pub raw_method_shape: &'static str,
    pub reason: &'static str,
    pub citation: &'static str,
}

impl RawSafeArrayEvidence {
    pub(crate) fn entry_id(&self) -> String {
        crate::contract_registry::exact_parameter_entry_id(
            self.family_id(),
            self.declaring_namespace,
            self.declaring_interface,
            self.declaring_iid,
            self.method_name,
            self.vtable_index,
            self.parameter_index,
            self.parameter_name,
        )
    }

    pub(crate) const fn family_id(&self) -> crate::contract_registry::ExactFamilyId {
        crate::contract_registry::ExactFamilyId::SafeArray
    }

    pub(crate) const fn contract_kind(&self) -> crate::contract_registry::ContractKind {
        crate::contract_registry::ContractKind::Safearray
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawComMethod {
    pub declaring_namespace: String,
    pub declaring_interface: String,
    pub declaring_iid: String,
    pub metadata_name: String,
    pub projected_name: String,
    pub vtable_index: usize,
    pub params: Vec<RawComParam>,
    pub return_type: RawComType,
    pub semantic_hresult: Option<RawEvidence>,
    pub enumerator_next: Option<RawEnumeratorNext>,
    pub exact_contract: Option<RawExactMethodContract>,
    pub interface_replacement_contracts: Vec<RawInterfaceReplacementContract>,
    pub output_ownership_contracts: Vec<RawOutputOwnershipContract>,
    pub exact_null_input_contracts: Vec<RawExactNullInputContract>,
    pub exact_parameter_direction_contracts: Vec<RawExactParameterDirectionContract>,
    pub exact_interface_output_call: Option<RawExactInterfaceOutputCallContract>,
    pub safe_array_contract_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawExactInterfaceOutputCallContract {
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
    pub evidence: RawEvidence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawInterfaceReplacementSemantics {
    ConsumesOldReturnsOwnedNew,
    PreservesOldReturnsOwnedNew,
    Unchanged,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawInterfaceReplacementContract {
    pub parameter_index: usize,
    pub semantics: RawInterfaceReplacementSemantics,
    pub evidence: RawEvidence,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawOutputOwnershipContract {
    pub parameter_index: usize,
    pub source_fingerprint: String,
    pub evidence: RawEvidence,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawExactNullInputContract {
    pub parameter_index: usize,
    pub source_fingerprint: String,
    pub evidence: RawEvidence,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawExactParameterDirectionContract {
    pub parameter_index: usize,
    pub source_fingerprint: String,
    pub evidence: RawEvidence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawExactMethodContractKind {
    FixedCapacityBytes,
    UnsafePrivateData,
    StatStg,
    Malloc,
    FlagSelectedString,
    BorrowedStgMediumInput,
    PreservedStgMediumInOut,
    CanonicalFormatEtc,
    AudioFormatOwnedOutput,
    AudioFormatSupport,
    NullableAudioFormatInput,
    RestrictedEndpointActivation,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawExactMethodContract {
    pub kind: RawExactMethodContractKind,
    pub declaring_namespace: &'static str,
    pub declaring_interface: &'static str,
    pub declaring_iid: &'static str,
    pub method_name: &'static str,
    pub vtable_index: usize,
    pub buffer_param_index: usize,
    pub capacity_param_index: usize,
    pub actual_length_param_index: Option<usize>,
    pub discriminator_param_index: Option<usize>,
    pub reserved_null_param_index: Option<usize>,
    pub ownership_transfer_param_index: Option<usize>,
    pub source_fingerprint: Option<&'static str>,
    pub citation: &'static str,
    pub reason: &'static str,
}

impl RawExactMethodContract {
    pub(crate) fn family_id(&self) -> crate::contract_registry::ExactFamilyId {
        match self.kind {
            RawExactMethodContractKind::FixedCapacityBytes => {
                crate::contract_registry::ExactFamilyId::BoundedTwoCall
            }
            RawExactMethodContractKind::UnsafePrivateData => {
                crate::contract_registry::ExactFamilyId::PrivateDataHazard
            }
            RawExactMethodContractKind::StatStg
            | RawExactMethodContractKind::Malloc
            | RawExactMethodContractKind::BorrowedStgMediumInput
            | RawExactMethodContractKind::AudioFormatOwnedOutput
            | RawExactMethodContractKind::PreservedStgMediumInOut => {
                crate::contract_registry::ExactFamilyId::Ownership
            }
            RawExactMethodContractKind::AudioFormatSupport => {
                crate::contract_registry::ExactFamilyId::AudioConditionalOutput
            }
            RawExactMethodContractKind::NullableAudioFormatInput => {
                crate::contract_registry::ExactFamilyId::NullableInput
            }
            RawExactMethodContractKind::RestrictedEndpointActivation => {
                crate::contract_registry::ExactFamilyId::Ownership
            }
            RawExactMethodContractKind::CanonicalFormatEtc => {
                crate::contract_registry::ExactFamilyId::SemanticHresult
            }
            RawExactMethodContractKind::FlagSelectedString => {
                crate::contract_registry::ExactFamilyId::ShellCommandString
            }
        }
    }

    pub(crate) fn entry_id(&self) -> String {
        crate::contract_registry::exact_method_entry_id(
            self.family_id(),
            self.declaring_namespace,
            self.declaring_interface,
            self.declaring_iid,
            self.method_name,
            self.vtable_index,
        )
    }

    pub(crate) const fn contract_kind(&self) -> crate::contract_registry::ContractKind {
        match self.kind {
            RawExactMethodContractKind::FixedCapacityBytes => {
                crate::contract_registry::ContractKind::BoundedTwoCall
            }
            RawExactMethodContractKind::UnsafePrivateData => {
                crate::contract_registry::ContractKind::Hazard
            }
            RawExactMethodContractKind::StatStg
            | RawExactMethodContractKind::Malloc
            | RawExactMethodContractKind::BorrowedStgMediumInput
            | RawExactMethodContractKind::AudioFormatOwnedOutput
            | RawExactMethodContractKind::PreservedStgMediumInOut => {
                crate::contract_registry::ContractKind::Ownership
            }
            RawExactMethodContractKind::AudioFormatSupport => {
                crate::contract_registry::ContractKind::ConditionalOutput
            }
            RawExactMethodContractKind::NullableAudioFormatInput => {
                crate::contract_registry::ContractKind::NullInput
            }
            RawExactMethodContractKind::RestrictedEndpointActivation => {
                crate::contract_registry::ContractKind::Ownership
            }
            RawExactMethodContractKind::CanonicalFormatEtc => {
                crate::contract_registry::ContractKind::SemanticHresult
            }
            RawExactMethodContractKind::FlagSelectedString => {
                crate::contract_registry::ContractKind::FlagSelectedBuffer
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ParamDirection {
    In,
    Out,
    InOut,
    OutFill,
    OutStringBuffer { count_param_index: usize },
    UnsupportedNativeArray { count_param_index: Option<usize> },
}

impl ParamDirection {
    pub fn is_input(&self) -> bool {
        matches!(
            self,
            Self::In | Self::InOut | Self::UnsupportedNativeArray { .. }
        )
    }

    pub fn is_output(&self) -> bool {
        matches!(
            self,
            Self::Out
                | Self::InOut
                | Self::OutFill
                | Self::OutStringBuffer { .. }
                | Self::UnsupportedNativeArray { .. }
        )
    }
}

#[derive(Debug, Clone)]
pub struct ParamMeta {
    pub name: String,
    pub typ: TypeMeta,
    pub direction: ParamDirection,
}

#[derive(Debug, Clone, Default)]
pub struct MethodMeta {
    pub name: String,
    pub vtable_index: usize,
    pub params: Vec<ParamMeta>,
    pub return_type: Option<TypeMeta>,
    pub preserve_hresult: bool,
    pub doc: Option<String>,
    pub owned_outputs: Vec<OwnedOutput>,
}

#[derive(Debug, Clone)]
pub struct OwnedOutput {
    pub param_index: usize,
    pub free_with: String,
}

#[derive(Debug, Clone, Default)]
pub struct InterfaceMeta {
    pub name: String,
    pub namespace: String,
    pub iid: String,
    pub methods: Vec<MethodMeta>,
    pub generic_piid: Option<String>,
    pub generic_args: Vec<TypeMeta>,
    pub doc: Option<String>,
    pub deprecated: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ComInterfaceMeta {
    pub interface: InterfaceMeta,
    pub base_offset: usize,
    pub is_iunknown_rooted: bool,
    pub base_chain: Vec<String>,
    pub base_iids: Vec<String>,
    pub coclass_clsid: Option<String>,
    pub coclass_name: Option<String>,
    pub own_methods_start: usize,
    pub referenced_enums: Vec<ComEnumMeta>,
    pub raw_referenced_enums: Option<Vec<ComEnumMeta>>,
    pub raw_methods: Option<Vec<RawComMethod>>,
}

#[derive(Debug, Clone)]
pub struct ComCoclassMeta {
    pub name: String,
    pub namespace: String,
    pub clsid: String,
    pub primary_interface: ComInterfaceMeta,
    pub associated_interfaces: Vec<ComInterfaceMeta>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComEnumValue {
    Signed(i64),
    Unsigned(u64),
}

#[derive(Debug, Clone)]
pub struct ComEnumMember {
    pub name: String,
    pub value: ComEnumValue,
}

#[derive(Debug, Clone)]
pub struct ComEnumMeta {
    pub namespace: String,
    pub name: String,
    pub underlying: TypeMeta,
    pub members: Vec<ComEnumMember>,
    pub is_flags: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct ComSessionFile {
    pub file_name: String,
    pub sha256: String,
}

type BaseChain = (bool, usize, Vec<(String, String, usize)>);
type RowKey = (usize, usize);

#[derive(Default)]
struct ComParseCaches {
    interfaces: RwLock<HashMap<RowKey, Option<ComInterfaceMeta>>>,
    interface_methods: RwLock<HashMap<(usize, usize, usize), (Vec<MethodMeta>, Vec<RawComMethod>)>>,
    base_chains: RwLock<HashMap<RowKey, Option<BaseChain>>>,
    raw_named_types: RwLock<HashMap<RowKey, RawComType>>,
    com_named_types: RwLock<HashMap<RowKey, TypeMeta>>,
    com_enums: RwLock<HashMap<RowKey, Option<ComEnumMeta>>>,
    iids: RwLock<HashMap<RowKey, Result<Option<String>, String>>>,
}

#[derive(Clone, Copy)]
struct ComParseContext<'a> {
    index: &'a reader::Index,
    by_namespace: Option<&'a OnceLock<HashMap<String, Vec<RowKey>>>>,
    caches: Option<&'a ComParseCaches>,
    cache_parsed_interfaces: bool,
}

impl<'a> ComParseContext<'a> {
    fn uncached(index: &'a reader::Index) -> Self {
        Self {
            index,
            by_namespace: None,
            caches: None,
            cache_parsed_interfaces: false,
        }
    }

    fn with_caches(index: &'a reader::Index, caches: &'a ComParseCaches) -> Self {
        Self {
            index,
            by_namespace: None,
            caches: Some(caches),
            cache_parsed_interfaces: true,
        }
    }
}

fn build_interface_namespace_buckets(index: &reader::Index) -> HashMap<String, Vec<RowKey>> {
    let mut buckets: HashMap<&str, Vec<RowKey>> = HashMap::new();
    for def in index.all() {
        if !def
            .flags()
            .contains(windows_metadata::TypeAttributes::Interface)
            || def.generic_params().next().is_some()
        {
            continue;
        }
        let ns = def.str(2);
        if ns.is_empty() {
            continue;
        }
        let row = def.to_row();
        buckets.entry(ns).or_default().push((row.file, row.pos));
    }
    buckets
        .into_iter()
        .map(|(ns, rows)| (ns.to_string(), rows))
        .collect()
}

/// Immutable command/session-scoped snapshot of loaded COM `.winmd` files.
/// Reads each `.winmd` file once into memory and computes BOTH its SHA-256
/// digest (lazily on demand) and `reader::Index` from those exact same bytes
/// (no process-global mutable path/mtime cache and no disk re-reads).
pub struct ComMetadataSession {
    index: reader::Index,
    raw_files: Mutex<Option<Vec<(String, Vec<u8>)>>>,
    files: OnceLock<Vec<ComSessionFile>>,
    by_namespace: OnceLock<HashMap<String, Vec<RowKey>>>,
    caches: ComParseCaches,
    runtime_class_default_iids:
        OnceLock<Result<HashMap<String, Option<(String, String, String)>>, String>>,
    sdk_winmd_index: OnceLock<Option<reader::Index>>,
    sdk_runtime_class_default_iids:
        OnceLock<Result<HashMap<String, Option<(String, String, String)>>, String>>,
}

const _: fn() = || {
    fn assert_sync<T: Sync>() {}
    assert_sync::<ComMetadataSession>();
};

impl ComMetadataSession {
    pub fn open(winmd_paths: &str) -> Option<Self> {
        Self::try_open(winmd_paths).ok().flatten()
    }

    pub fn try_open(winmd_paths: &str) -> Result<Option<Self>, String> {
        let paths: Vec<&str> = winmd_paths
            .split(';')
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .collect();
        if paths.is_empty() {
            return Ok(None);
        }
        let mut seen_keys = std::collections::BTreeSet::new();
        let mut reader_files = Vec::with_capacity(paths.len());
        let mut raw_files = Vec::with_capacity(paths.len());
        for path in &paths {
            let canonical =
                std::fs::canonicalize(path).unwrap_or_else(|_| std::path::PathBuf::from(path));
            let key = if cfg!(windows) {
                canonical.to_string_lossy().to_ascii_lowercase()
            } else {
                canonical.to_string_lossy().into_owned()
            };
            if !seen_keys.insert(key) {
                continue;
            }
            let bytes = match std::fs::read(&canonical) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(error) => {
                    return Err(format!("Failed to read WinMD file `{path}`: {error}"));
                }
            };
            crate::win32_metadata::validate_winmd_bytes(&bytes)
                .map_err(|error| format!("Failed to validate WinMD `{path}`: {error}"))?;
            let file_name = canonical
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(path)
                .to_string();
            // Retain the exact immutable snapshot bytes for lazy SHA-256
            // provenance without ever re-reading from disk.
            let snapshot_bytes = bytes.clone();
            let file = reader::File::new(bytes)
                .ok_or_else(|| format!("Failed to parse WinMD file `{path}`"))?;
            reader_files.push(file);
            raw_files.push((file_name, snapshot_bytes));
        }
        if reader_files.is_empty() {
            return Ok(None);
        }
        Ok(Some(Self {
            index: reader::Index::new(reader_files),
            raw_files: Mutex::new(Some(raw_files)),
            files: OnceLock::new(),
            by_namespace: OnceLock::new(),
            caches: ComParseCaches::default(),
            runtime_class_default_iids: OnceLock::new(),
            sdk_winmd_index: OnceLock::new(),
            sdk_runtime_class_default_iids: OnceLock::new(),
        }))
    }

    pub fn from_single_bytes(bytes: Vec<u8>) -> Option<(Self, String)> {
        Self::from_named_bytes("Windows.Win32.winmd", bytes)
    }

    pub fn try_from_single_bytes(bytes: Vec<u8>) -> Result<(Self, String), String> {
        Self::try_from_named_bytes("Windows.Win32.winmd", bytes)
    }

    pub fn from_named_bytes(
        file_name: impl Into<String>,
        bytes: Vec<u8>,
    ) -> Option<(Self, String)> {
        Self::try_from_named_bytes(file_name, bytes).ok()
    }

    pub fn try_from_named_bytes(
        file_name: impl Into<String>,
        bytes: Vec<u8>,
    ) -> Result<(Self, String), String> {
        let file_name = file_name.into();
        crate::win32_metadata::validate_winmd_bytes(&bytes)
            .map_err(|error| format!("Failed to validate WinMD `{file_name}`: {error}"))?;
        let sha256 = format!("{:X}", Sha256::digest(&bytes));
        let file = reader::File::new(bytes)
            .ok_or_else(|| format!("Failed to parse WinMD `{file_name}`"))?;
        let files = OnceLock::new();
        let _ = files.set(vec![ComSessionFile {
            file_name,
            sha256: sha256.clone(),
        }]);
        Ok((
            Self {
                index: reader::Index::new(vec![file]),
                raw_files: Mutex::new(None),
                files,
                by_namespace: OnceLock::new(),
                caches: ComParseCaches::default(),
                runtime_class_default_iids: OnceLock::new(),
                sdk_winmd_index: OnceLock::new(),
                sdk_runtime_class_default_iids: OnceLock::new(),
            },
            sha256,
        ))
    }

    pub(crate) fn index(&self) -> &reader::Index {
        &self.index
    }

    fn ctx(&self) -> ComParseContext<'_> {
        ComParseContext {
            index: &self.index,
            by_namespace: Some(&self.by_namespace),
            caches: Some(&self.caches),
            cache_parsed_interfaces: true,
        }
    }

    pub(crate) fn files(&self) -> &[ComSessionFile] {
        self.files.get_or_init(|| {
            let raw_files = self
                .raw_files
                .lock()
                .expect("ComMetadataSession raw_files lock poisoned")
                .take()
                .unwrap_or_default();
            raw_files
                .into_iter()
                .map(|(file_name, bytes)| ComSessionFile {
                    file_name,
                    sha256: format!("{:X}", Sha256::digest(&bytes)),
                })
                .collect()
        })
    }

    pub fn has_sha256(&self, expected: &str) -> bool {
        self.files().iter().any(|file| file.sha256 == expected)
    }

    pub fn has_flat_functions(&self, namespace: &str, class_name: &str) -> bool {
        self.index.get(namespace, class_name).any(|definition| {
            definition
                .methods()
                .any(|method| method.impl_map().is_some())
        })
    }

    pub(crate) fn sdk_winmd_index(&self, winmd_paths: &str) -> Option<&reader::Index> {
        self.sdk_winmd_index
            .get_or_init(|| {
                let sdk_winmd = discover_newest_windows_winmd()?;
                if winmd_paths
                    .split(';')
                    .any(|path| path.eq_ignore_ascii_case(&sdk_winmd))
                {
                    return None;
                }
                let bytes = std::fs::read(&sdk_winmd).ok()?;
                crate::win32_metadata::validate_winmd_bytes(&bytes).ok()?;
                let file = reader::File::new(bytes)?;
                Some(reader::Index::new(vec![file]))
            })
            .as_ref()
    }
}

pub fn parse_com_interface(
    winmd_paths: &str,
    namespace: &str,
    name: &str,
) -> Result<Option<ComInterfaceMeta>, String> {
    let Some(index) = crate::meta::try_load_index(winmd_paths)? else {
        return Ok(None);
    };
    let caches = ComParseCaches::default();
    parse_com_interface_from_ctx(
        ComParseContext::with_caches(&index, &caches),
        namespace,
        name,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComRequestKind {
    ClassicComInterface,
    NonClassicComInterface,
    ComCoclass,
    None,
}

/// Lightweight classifier used during CLI request partitioning to decide whether
/// a non-`Windows.Win32.*` request targets Classic COM without constructing any
/// `ComInterfaceMeta` / `ComCoclassMeta` from `MetadataSession`.
pub fn classify_com_request_with_metadata_session(
    session: &crate::meta::MetadataSession,
    namespace: &str,
    name: &str,
) -> Result<ComRequestKind, String> {
    let index = session.index();
    let Some(def) = index.get(namespace, name).next() else {
        return Ok(ComRequestKind::None);
    };
    if def
        .flags()
        .contains(windows_metadata::TypeAttributes::Interface)
    {
        if interface_is_classic_com_candidate(index, namespace, name) {
            return Ok(ComRequestKind::ClassicComInterface);
        }
        let has_com_base_chain =
            resolve_com_base_chain(namespace, name, |current_namespace, current_name| {
                let current_def = index.get(current_namespace, current_name).next()?;
                current_def
                    .interface_impls()
                    .map(|implementation| match implementation.interface(&[]) {
                        windows_metadata::Type::Name(name) => {
                            let method_count =
                                if matches!(name.name.as_str(), "IUnknown" | "IInspectable") {
                                    0
                                } else {
                                    index
                                        .get(&name.namespace, &name.name)
                                        .next()?
                                        .methods()
                                        .count()
                                };
                            Some((name.namespace, name.name, method_count))
                        }
                        _ => None,
                    })
                    .collect::<Option<Vec<_>>>()
            })
            .is_some();
        return Ok(if has_com_base_chain {
            ComRequestKind::NonClassicComInterface
        } else {
            ComRequestKind::None
        });
    }
    if is_com_coclass(&def)? {
        return Ok(ComRequestKind::ComCoclass);
    }
    Ok(ComRequestKind::None)
}

pub fn parse_com_interface_with_com_session(
    session: &ComMetadataSession,
    namespace: &str,
    name: &str,
) -> Result<Option<ComInterfaceMeta>, String> {
    parse_com_interface_from_ctx(session.ctx(), namespace, name)
}

pub fn parse_all_com_interfaces(
    winmd_paths: &str,
) -> Result<Option<Vec<ComInterfaceMeta>>, String> {
    let Some(index) = crate::meta::try_load_index(winmd_paths)? else {
        return Ok(None);
    };
    let caches = ComParseCaches::default();
    parse_all_com_interfaces_from_ctx(ComParseContext::with_caches(&index, &caches)).map(Some)
}

pub fn parse_all_com_interfaces_with_com_session(
    session: &ComMetadataSession,
) -> Result<Vec<ComInterfaceMeta>, String> {
    parse_all_com_interfaces_from_ctx(session.ctx())
}

fn parse_all_com_interfaces_from_ctx(
    ctx: ComParseContext<'_>,
) -> Result<Vec<ComInterfaceMeta>, String> {
    parse_all_com_interfaces_from_ctx_with_workers(ctx, crate::parallel::worker_count(usize::MAX))
}

fn parse_all_com_interfaces_from_ctx_with_workers(
    ctx: ComParseContext<'_>,
    max_workers: usize,
) -> Result<Vec<ComInterfaceMeta>, String> {
    // Base interface methods are still memoized lazily on first derived-interface
    // visit (`store_on_miss = true`), while leaf interfaces skip caching/deep-cloning.
    let bulk_ctx = ComParseContext {
        cache_parsed_interfaces: false,
        ..ctx
    };
    let mut candidates: Vec<(String, String)> = bulk_ctx
        .index
        .all()
        .filter(|definition| {
            definition
                .flags()
                .contains(windows_metadata::TypeAttributes::Interface)
                && definition.generic_params().next().is_none()
        })
        .map(|definition| {
            (
                definition.namespace().to_string(),
                definition.name().to_string(),
            )
        })
        .collect();
    candidates.sort();
    let results = crate::parallel::map_indexed_with_init_and_workers(
        &candidates,
        max_workers,
        || {},
        |(namespace, name)| parse_com_interface_from_ctx(bulk_ctx, namespace, name),
    );
    let mut parsed = Vec::new();
    for result in results {
        if let Some(interface) = result? {
            parsed.push(interface);
        }
    }
    Ok(parsed)
}

pub fn parse_com_coclass(
    winmd_paths: &str,
    namespace: &str,
    name: &str,
) -> Result<Option<ComCoclassMeta>, String> {
    let Some(index) = crate::meta::try_load_index(winmd_paths)? else {
        return Ok(None);
    };
    let caches = ComParseCaches::default();
    parse_com_coclass_from_ctx(
        ComParseContext::with_caches(&index, &caches),
        namespace,
        name,
    )
}

pub fn parse_com_coclass_with_com_session(
    session: &ComMetadataSession,
    namespace: &str,
    name: &str,
) -> Result<Option<ComCoclassMeta>, String> {
    parse_com_coclass_from_ctx(session.ctx(), namespace, name)
}

pub fn parse_com_enum(winmd_paths: &str, namespace: &str, name: &str) -> Option<ComEnumMeta> {
    let index = crate::meta::load_index(winmd_paths)?;
    let def = index.get(namespace, name).next()?;
    parse_com_enum_def(&def)
}

pub fn first_classic_com_interface_in_namespace(
    winmd_paths: &str,
    namespace: &str,
) -> Result<Option<String>, String> {
    let Some(session) = crate::meta::MetadataSession::try_open(winmd_paths)? else {
        return Ok(None);
    };
    first_classic_com_interface_in_namespace_with_session(&session, namespace)
}

pub fn first_classic_com_interface_in_namespace_with_session(
    session: &crate::meta::MetadataSession,
    namespace: &str,
) -> Result<Option<String>, String> {
    let index = session.index();
    let names = session
        .defs_in_namespace(namespace)
        .filter(|def| {
            def.flags()
                .contains(windows_metadata::TypeAttributes::Interface)
        })
        .map(|def| def.name().to_string())
        .collect::<Vec<_>>();
    for name in names {
        if !interface_is_classic_com_candidate(index, namespace, &name) {
            continue;
        }
        if parse_com_interface_from_ctx(ComParseContext::uncached(index), namespace, &name)?
            .is_some_and(|interface| {
                interface.is_iunknown_rooted || interface.interface.name.ends_with("Interop")
            })
        {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

fn interface_is_classic_com_candidate(index: &reader::Index, namespace: &str, name: &str) -> bool {
    let Some(def) = index.get(namespace, name).next() else {
        return false;
    };
    if !def
        .flags()
        .contains(windows_metadata::TypeAttributes::Interface)
    {
        return false;
    }
    let Some((is_iunknown_rooted, _, _)) =
        resolve_com_base_chain(namespace, name, |current_namespace, current_name| {
            let current_def = index.get(current_namespace, current_name).next()?;
            current_def
                .interface_impls()
                .map(|implementation| match implementation.interface(&[]) {
                    windows_metadata::Type::Name(name) => {
                        let method_count =
                            if matches!(name.name.as_str(), "IUnknown" | "IInspectable") {
                                0
                            } else {
                                index
                                    .get(&name.namespace, &name.name)
                                    .next()?
                                    .methods()
                                    .count()
                            };
                        Some((name.namespace, name.name, method_count))
                    }
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()
        })
    else {
        return false;
    };
    is_iunknown_rooted || name.ends_with("Interop")
}

fn parse_com_interface_from_index(
    index: &reader::Index,
    namespace: &str,
    name: &str,
) -> Result<Option<ComInterfaceMeta>, String> {
    parse_com_interface_from_ctx(ComParseContext::uncached(index), namespace, name)
}

fn extract_iid_cached(
    ctx: ComParseContext<'_>,
    def: &reader::TypeDef,
) -> Result<Option<String>, String> {
    let key = (def.to_row().file, def.to_row().pos);
    if let Some(caches) = ctx.caches
        && let Some(cached) = caches
            .iids
            .read()
            .expect("ComParseCaches.iids read lock poisoned")
            .get(&key)
            .cloned()
    {
        return cached;
    }
    let iid = crate::meta::extract_iid(def);
    if let Some(caches) = ctx.caches {
        caches
            .iids
            .write()
            .expect("ComParseCaches.iids write lock poisoned")
            .insert(key, iid.clone());
    }
    iid
}

fn parse_com_enum_def_cached(
    ctx: ComParseContext<'_>,
    def: &reader::TypeDef,
) -> Option<ComEnumMeta> {
    let key = (def.to_row().file, def.to_row().pos);
    if let Some(caches) = ctx.caches
        && let Some(cached) = caches
            .com_enums
            .read()
            .expect("ComParseCaches.com_enums read lock poisoned")
            .get(&key)
            .cloned()
    {
        return cached;
    }
    let parsed = parse_com_enum_def(def);
    if let Some(caches) = ctx.caches {
        caches
            .com_enums
            .write()
            .expect("ComParseCaches.com_enums write lock poisoned")
            .insert(key, parsed.clone());
    }
    parsed
}

fn resolve_com_base_chain_cached(
    ctx: ComParseContext<'_>,
    def: &reader::TypeDef,
    namespace: &str,
    name: &str,
) -> Option<BaseChain> {
    let key = (def.to_row().file, def.to_row().pos);
    if let Some(caches) = ctx.caches
        && let Some(cached) = caches
            .base_chains
            .read()
            .expect("ComParseCaches.base_chains read lock poisoned")
            .get(&key)
            .cloned()
    {
        return cached;
    }
    let index = ctx.index;
    let resolved = resolve_com_base_chain(namespace, name, |current_namespace, current_name| {
        let current_def = index.get(current_namespace, current_name).next()?;
        if current_def.generic_params().next().is_some() {
            return None;
        }
        current_def
            .interface_impls()
            .map(|implementation| match implementation.interface(&[]) {
                windows_metadata::Type::Name(name) => {
                    let method_count = if matches!(name.name.as_str(), "IUnknown" | "IInspectable")
                    {
                        0
                    } else {
                        index
                            .get(&name.namespace, &name.name)
                            .next()?
                            .methods()
                            .count()
                    };
                    Some((name.namespace, name.name, method_count))
                }
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
    });
    if let Some(caches) = ctx.caches {
        caches
            .base_chains
            .write()
            .expect("ComParseCaches.base_chains write lock poisoned")
            .insert(key, resolved.clone());
    }
    resolved
}

fn parse_methods_cached(
    ctx: ComParseContext<'_>,
    def: &reader::TypeDef,
    base_offset: usize,
    store_on_miss: bool,
) -> Result<(Vec<MethodMeta>, Vec<RawComMethod>), String> {
    let key = (def.to_row().file, def.to_row().pos, base_offset);
    if let Some(caches) = ctx.caches
        && let Some(cached) = caches
            .interface_methods
            .read()
            .expect("ComParseCaches.interface_methods read lock poisoned")
            .get(&key)
            .cloned()
    {
        return Ok(cached);
    }
    let parsed = parse_methods(ctx, def, base_offset)?;
    if store_on_miss && let Some(caches) = ctx.caches {
        caches
            .interface_methods
            .write()
            .expect("ComParseCaches.interface_methods write lock poisoned")
            .insert(key, parsed.clone());
    }
    Ok(parsed)
}

fn parse_com_interface_from_ctx(
    ctx: ComParseContext<'_>,
    namespace: &str,
    name: &str,
) -> Result<Option<ComInterfaceMeta>, String> {
    let index = ctx.index;
    let Some(def) = index.get(namespace, name).next() else {
        return Ok(None);
    };
    if !def
        .flags()
        .contains(windows_metadata::TypeAttributes::Interface)
        || def.generic_params().next().is_some()
    {
        return Ok(None);
    }

    let row_key = (def.to_row().file, def.to_row().pos);
    if let Some(caches) = ctx.caches
        && let Some(cached) = caches
            .interfaces
            .read()
            .expect("ComParseCaches.interfaces read lock poisoned")
            .get(&row_key)
            .cloned()
    {
        return Ok(cached);
    }

    let parsed = parse_com_interface_from_def(ctx, &def, namespace, name)?;
    if ctx.cache_parsed_interfaces
        && let Some(caches) = ctx.caches
    {
        caches
            .interfaces
            .write()
            .expect("ComParseCaches.interfaces write lock poisoned")
            .insert(row_key, parsed.clone());
    }
    Ok(parsed)
}

fn parse_com_interface_from_def(
    ctx: ComParseContext<'_>,
    def: &reader::TypeDef,
    namespace: &str,
    name: &str,
) -> Result<Option<ComInterfaceMeta>, String> {
    let index = ctx.index;
    let Some((is_iunknown_rooted, root_offset, base_chain)) =
        resolve_com_base_chain_cached(ctx, def, namespace, name)
    else {
        return Ok(None);
    };
    let own_methods_start = root_offset
        + base_chain
            .iter()
            .filter(|(_, name, _)| name != "IUnknown" && name != "IInspectable")
            .map(|(_, _, count)| count)
            .sum::<usize>();
    let mut base_iids = Vec::new();
    for (base_namespace, base_name, _) in base_chain
        .iter()
        .filter(|(_, name, _)| name != "IUnknown" && name != "IInspectable")
    {
        let Some(definition) = index.get(base_namespace, base_name).next() else {
            continue;
        };
        if let Some(iid) = extract_iid_cached(ctx, &definition)? {
            base_iids.push(iid);
        }
    }

    let mut methods = Vec::new();
    let mut raw_methods = Vec::new();
    let mut slot = root_offset;
    for (base_namespace, base_name, _) in base_chain
        .iter()
        .rev()
        .filter(|(_, name, _)| name != "IUnknown" && name != "IInspectable")
    {
        let Some(base_def) = index.get(base_namespace, base_name).next() else {
            return Ok(None);
        };
        let (mut base_methods, mut base_raw_methods) =
            parse_methods_cached(ctx, &base_def, slot, true)?;
        slot += base_methods.len();
        methods.append(&mut base_methods);
        raw_methods.append(&mut base_raw_methods);
    }

    if slot != own_methods_start {
        return Ok(None);
    }
    let (own_methods, own_raw_methods) =
        parse_methods_cached(ctx, def, slot, ctx.cache_parsed_interfaces)?;
    methods.extend(own_methods);
    raw_methods.extend(own_raw_methods);

    let iid = extract_iid_cached(ctx, def)?.unwrap_or_default();
    let interface = InterfaceMeta {
        name: name.to_string(),
        namespace: namespace.to_string(),
        iid,
        methods,
        generic_piid: None,
        generic_args: Vec::new(),
        doc: None,
        deprecated: None,
    };
    let (coclass_name, coclass_clsid) = find_coclass(ctx, namespace, name)?;
    let referenced_enums = collect_referenced_enums(ctx, &interface);
    let raw_referenced_enums = Some(referenced_enums.clone());

    Ok(Some(ComInterfaceMeta {
        interface,
        base_offset: root_offset,
        is_iunknown_rooted,
        base_chain: base_chain.into_iter().map(|(_, name, _)| name).collect(),
        base_iids,
        coclass_clsid,
        coclass_name,
        own_methods_start,
        referenced_enums,
        raw_referenced_enums,
        raw_methods: Some(raw_methods),
    }))
}

fn resolve_com_base_chain(
    namespace: &str,
    name: &str,
    mut direct_bases: impl FnMut(&str, &str) -> Option<Vec<(String, String, usize)>>,
) -> Option<(bool, usize, Vec<(String, String, usize)>)> {
    let mut base_chain = Vec::new();
    let mut current = (namespace.to_string(), name.to_string());
    let mut visited = std::collections::BTreeSet::new();
    for _ in 0..32 {
        if !visited.insert(current.clone()) {
            return None;
        }
        let bases = direct_bases(&current.0, &current.1)?;
        let [base] = bases.as_slice() else {
            return None;
        };
        match base.1.as_str() {
            "IUnknown" => {
                base_chain.push((
                    "Windows.Win32.System.Com".to_string(),
                    "IUnknown".to_string(),
                    0,
                ));
                return Some((true, 3, base_chain));
            }
            "IInspectable" => {
                base_chain.push((
                    "Windows.Foundation".to_string(),
                    "IInspectable".to_string(),
                    0,
                ));
                return Some((false, 6, base_chain));
            }
            _ => {
                base_chain.push(base.clone());
                current = (base.0.clone(), base.1.clone());
            }
        }
    }
    None
}

fn parse_com_coclass_from_ctx(
    ctx: ComParseContext<'_>,
    namespace: &str,
    name: &str,
) -> Result<Option<ComCoclassMeta>, String> {
    let index = ctx.index;
    let Some(def) = index.get(namespace, name).next() else {
        return Ok(None);
    };
    if !is_com_coclass_shape(&def) {
        return Ok(None);
    }
    let Some(clsid) = extract_iid_cached(ctx, &def)? else {
        return Ok(None);
    };
    let namespace_interfaces =
        |predicate: &dyn Fn(&str) -> bool| -> Result<Vec<ComInterfaceMeta>, String> {
            let mut results = Vec::new();
            let mut visit = |candidate: reader::TypeDef<'_>| -> Result<(), String> {
                if candidate
                    .flags()
                    .contains(windows_metadata::TypeAttributes::Interface)
                    && predicate(candidate.name())
                    && let Some(interface) =
                        parse_com_interface_from_ctx(ctx, namespace, candidate.name())?
                            .filter(|interface| interface.is_iunknown_rooted)
                {
                    results.push(interface);
                }
                Ok(())
            };
            if let Some(by_namespace) = ctx.by_namespace {
                let buckets = by_namespace.get_or_init(|| build_interface_namespace_buckets(index));
                if let Some(rows) = buckets.get(namespace) {
                    for &(file, pos) in rows {
                        let candidate = reader::TypeDef::from_row(reader::Row { index, file, pos });
                        visit(candidate)?;
                    }
                }
            } else {
                for candidate in index.all() {
                    if candidate.namespace() == namespace {
                        visit(candidate)?;
                    }
                }
            }
            Ok(results)
        };
    // Windows.Win32.winmd represents coclasses as GUID-bearing ValueType
    // definitions without InterfaceImpl rows. Associate interfaces using the
    // metadata naming convention already used for interface activation, then
    // choose a primary from the real interface inheritance graph. Numeric
    // suffixes never determine which interface is most derived.
    let mut associated_interfaces = namespace_interfaces(&|candidate_name| {
        coclass_interface_matches_name(candidate_name, name)
    })?;
    if associated_interfaces.is_empty() {
        // Win32Metadata omits InterfaceImpl rows on coclasses and uses ANSI/Unicode
        // sibling interfaces (for example `IShellLinkA` / `IShellLinkW` for `ShellLink`).
        // Fall back to the Unicode `W` family only when metadata proves BOTH exact
        // `I<Name>A` and exact `I<Name>W` IUnknown-rooted interfaces exist in the same namespace.
        let ansi_sibling = format!("I{name}A");
        let wide_base = format!("I{name}W");
        let has_exact_iunknown = |iface_name: &str| -> Result<bool, String> {
            for candidate in index.get(namespace, iface_name) {
                if candidate
                    .flags()
                    .contains(windows_metadata::TypeAttributes::Interface)
                    && parse_com_interface_from_ctx(ctx, namespace, candidate.name())?
                        .is_some_and(|interface| interface.is_iunknown_rooted)
                {
                    return Ok(true);
                }
            }
            Ok(false)
        };
        if has_exact_iunknown(&ansi_sibling)? && has_exact_iunknown(&wide_base)? {
            associated_interfaces = namespace_interfaces(&|candidate_name| {
                unicode_pair_coclass_match(candidate_name, &wide_base)
            })?;
        }
    }
    associated_interfaces.sort_by(|left, right| {
        left.own_methods_start
            .cmp(&right.own_methods_start)
            .then_with(|| left.interface.name.cmp(&right.interface.name))
    });
    associated_interfaces.dedup_by(|left, right| left.interface.iid == right.interface.iid);

    let primary_interface =
        select_primary_coclass_interface(namespace, name, &associated_interfaces)?;

    Ok(Some(ComCoclassMeta {
        name: name.to_string(),
        namespace: namespace.to_string(),
        clsid,
        primary_interface,
        associated_interfaces,
    }))
}

fn unicode_pair_coclass_match(interface_name: &str, wide_base: &str) -> bool {
    interface_name
        .strip_prefix(wide_base)
        .is_some_and(|suffix| suffix.is_empty() || suffix.bytes().all(|b| b.is_ascii_digit()))
}

fn select_primary_coclass_interface(
    namespace: &str,
    coclass_name: &str,
    associated_interfaces: &[ComInterfaceMeta],
) -> Result<ComInterfaceMeta, String> {
    let leaves = associated_interfaces
        .iter()
        .filter(|candidate| {
            !associated_interfaces.iter().any(|other| {
                other.interface.iid != candidate.interface.iid
                    && other.base_chain.contains(&candidate.interface.name)
            })
        })
        .collect::<Vec<_>>();
    match leaves.as_slice() {
        [primary] => Ok((*primary).clone()),
        [] => Err(format!(
            "{namespace}.{coclass_name} has no safely associated IUnknown-rooted interface"
        )),
        multiple => Err(format!(
            "{namespace}.{coclass_name} has multiple unrelated most-derived interfaces ({}); \
                 Windows.Win32 metadata does not identify a default interface",
            multiple
                .iter()
                .map(|interface| interface.interface.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

fn parse_methods(
    ctx: ComParseContext<'_>,
    def: &reader::TypeDef,
    base_offset: usize,
) -> Result<(Vec<MethodMeta>, Vec<RawComMethod>), String> {
    let declaring_iid = extract_iid_cached(ctx, def)?.unwrap_or_default();
    let declaring_namespace = def.namespace();
    let declaring_name = def.name();
    let mut methods = Vec::new();
    let mut raw_methods = Vec::new();
    for (index_in_interface, method) in def.methods().enumerate() {
        let signature = method.signature(&[]);
        let absolute_slot = base_offset + index_in_interface;
        let raw_name = method.name().to_string();
        let name = method
            .find_attribute("OverloadAttribute")
            .and_then(|attribute| {
                attribute
                    .value()
                    .into_iter()
                    .next()
                    .and_then(|(_, value)| match value {
                        windows_metadata::Value::Utf8(value) => Some(value),
                        _ => None,
                    })
            })
            .unwrap_or(raw_name);
        let mut params = Vec::new();
        let mut raw_params = Vec::new();
        let mut owned_outputs = Vec::new();
        for (param_index, (param, typ)) in method
            .params()
            .filter(|param| param.sequence() > 0)
            .zip(signature.types.iter())
            .enumerate()
        {
            let mut direction = classify_direction(
                param.flags(),
                matches!(typ, windows_metadata::Type::Array(_)),
            );
            let raw_direction = raw_param_direction(param.flags());
            let metadata_array =
                native_array_info(&param).map(|(count_param_index, count_const)| {
                    RawArrayRelation {
                        count_param_index,
                        count_const,
                        actual_length_param_index: None,
                        unit: RawCountUnit::Elements,
                        two_call: false,
                        projected_capacity: false,
                        constness: None,
                        evidence: vec![RawEvidence::MetadataAttribute("NativeArrayInfoAttribute")],
                    }
                });
            let native_array = known_array_contract_override(
                declaring_namespace,
                declaring_name,
                &declaring_iid,
                method.name(),
                absolute_slot,
                param_index,
                param.name(),
                metadata_array,
            );
            let mapped_type = map_parameter_type(typ, &direction, ctx)?;
            let raw_type = map_raw_com_type_ctx(typ, ctx)?;
            // Use NativeArrayInfo or an exact documented registry contract as the
            // authoritative source for buffer/count relationships. A `[out]`
            // `PWSTR`/`PSTR` buffer with an authoritative count becomes a caller-owned
            // string buffer; any other `[out]`/`[out, in]` array-shaped output with a
            // count relationship is an unsupported native buffer.
            if let Some(count_param_index) = native_array
                .as_ref()
                .map(|relation| relation.count_param_index)
            {
                if direction == ParamDirection::Out && is_string_buffer(&mapped_type) {
                    if let Some(count_param_index) = count_param_index {
                        direction = ParamDirection::OutStringBuffer { count_param_index };
                    }
                } else if direction.is_output() {
                    direction = ParamDirection::UnsupportedNativeArray { count_param_index };
                }
            }
            let free_with = param
                .find_attribute("FreeWithAttribute")
                .and_then(|attribute| {
                    attribute
                        .value()
                        .into_iter()
                        .next()
                        .and_then(|(_, value)| match value {
                            windows_metadata::Value::Utf8(value) => Some(value),
                            _ => None,
                        })
                })
                .map(|function| RawFreeWith {
                    function,
                    evidence: RawEvidence::MetadataAttribute("FreeWithAttribute"),
                })
                .or_else(|| {
                    known_free_with_override(
                        declaring_namespace,
                        declaring_name,
                        &declaring_iid,
                        method.name(),
                        absolute_slot,
                        param_index,
                        param.name(),
                        typ,
                        &direction,
                    )
                });
            let mut string_pointer_array = native_array.as_ref().and_then(|_| {
                classify_raw_string_pointer_array(&raw_type, raw_direction, free_with.as_ref())
            });
            if declaring_namespace == "Windows.Win32.System.Com"
                && declaring_name == "IEnumString"
                && declaring_iid.eq_ignore_ascii_case("00000101-0000-0000-c000-000000000046")
                && method.name() == "Next"
                && absolute_slot == 3
                && param_index == 1
                && let Some(string) = &mut string_pointer_array
            {
                string.ownership = RawElementOwnership::CoTaskMemOwned;
            }
            if let Some(free_with) = &free_with {
                owned_outputs.push(OwnedOutput {
                    param_index,
                    free_with: free_with.function.clone(),
                });
            }
            raw_params.push(RawComParam {
                name: param.name().to_string(),
                typ: raw_type,
                direction: raw_direction,
                optional: param
                    .flags()
                    .contains(windows_metadata::ParamAttributes::Optional),
                const_attribute: param.has_attribute("ConstAttribute"),
                native_array,
                string_pointer_array,
                free_with,
                safe_array_evidence: None,
                exact_interface_output: None,
            });
            params.push(ParamMeta {
                name: param.name().to_string(),
                typ: mapped_type,
                direction,
            });
        }
        let return_type = if signature.return_type == windows_metadata::Type::Void {
            None
        } else {
            Some(map_return_type(&signature.return_type, ctx)?)
        };
        let raw_return_type = map_raw_com_type_ctx(&signature.return_type, ctx)?;
        let mut semantic_hresult =
            if method.has_attribute("CanReturnMultipleSuccessValuesAttribute") {
                Some(RawEvidence::MetadataAttribute(
                    "CanReturnMultipleSuccessValuesAttribute",
                ))
            } else {
                known_semantic_hresult_override(
                    declaring_namespace,
                    declaring_name,
                    &declaring_iid,
                    method.name(),
                    absolute_slot,
                )
            };
        let enumerator_next = known_enumerator_next_override(
            declaring_namespace,
            declaring_name,
            &declaring_iid,
            method.name(),
            absolute_slot,
            &raw_params,
            &raw_return_type,
        );
        if semantic_hresult.is_none()
            && let Some(enumerator) = &enumerator_next
        {
            semantic_hresult = Some(enumerator.evidence.clone());
        }
        let preserve_hresult = semantic_hresult.is_some();
        // win32metadata does not embed textual doc comments (no sibling
        // `.xml` file like WinRT's `xml_doc.rs`), but it does attach a
        // `DocumentationAttribute` with a `learn.microsoft.com` reference
        // URL to most methods. Surface that as the method's `doc`, so
        // generated code can at least link back to the canonical docs.
        let doc = method
            .find_attribute("DocumentationAttribute")
            .and_then(|attribute| {
                attribute
                    .value()
                    .into_iter()
                    .next()
                    .and_then(|(_, value)| match value {
                        windows_metadata::Value::Utf8(value) => Some(value),
                        _ => None,
                    })
            });
        let mut compatibility = MethodMeta {
            name: name.clone(),
            vtable_index: absolute_slot,
            params,
            return_type,
            preserve_hresult,
            doc,
            owned_outputs,
        };
        let mut raw = RawComMethod {
            declaring_namespace: declaring_namespace.to_string(),
            declaring_interface: declaring_name.to_string(),
            declaring_iid: declaring_iid.clone(),
            metadata_name: method.name().to_string(),
            projected_name: name,
            vtable_index: absolute_slot,
            params: raw_params,
            return_type: raw_return_type,
            semantic_hresult,
            enumerator_next,
            exact_contract: None,
            interface_replacement_contracts: Vec::new(),
            output_ownership_contracts: Vec::new(),
            exact_null_input_contracts: Vec::new(),
            exact_parameter_direction_contracts: Vec::new(),
            exact_interface_output_call: None,
            safe_array_contract_error: None,
        };
        apply_exact_method_contract(
            declaring_namespace,
            declaring_name,
            &declaring_iid,
            &mut compatibility,
            &mut raw,
        );
        apply_safe_array_evidence(&mut raw);
        apply_exact_parameter_direction_overrides(&mut compatibility, &mut raw);
        apply_exact_direction_contracts(&mut compatibility, &mut raw);
        apply_exact_output_ownership_contracts(&mut compatibility, &mut raw);
        apply_exact_null_input_contracts(&mut raw);
        if let Some(evidence) = address_skip_evidence(&raw) {
            raw.semantic_hresult = Some(evidence);
            compatibility.preserve_hresult = true;
        }
        if let Some(contract) = seeking_status_contract(&raw)
            && raw_method_fingerprint(&raw) == contract.fingerprint
        {
            raw.semantic_hresult = Some(contract.evidence(&raw));
            compatibility.preserve_hresult = true;
        }
        methods.push(compatibility);
        raw_methods.push(raw);
    }
    Ok((methods, raw_methods))
}

struct CanonicalArrayRelation<'a>(&'a RawArrayRelation);

impl std::fmt::Debug for CanonicalArrayRelation<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut s = f.debug_struct("RawArrayRelation");
        s.field("count_param_index", &self.0.count_param_index);
        if let Some(count_const) = self.0.count_const {
            s.field("count_const", &count_const);
        }
        s.field(
            "actual_length_param_index",
            &self.0.actual_length_param_index,
        )
        .field("unit", &self.0.unit)
        .field("two_call", &self.0.two_call)
        .field("projected_capacity", &self.0.projected_capacity)
        .field("constness", &self.0.constness)
        .field("evidence", &self.0.evidence)
        .finish()
    }
}

pub(crate) fn canonical_raw_method(method: &RawComMethod) -> String {
    let params = method
        .params
        .iter()
        .enumerate()
        .map(|(index, param)| {
            let native_array = param.native_array.as_ref().map(CanonicalArrayRelation);
            format!(
                "{index}:name={}:type={:?}:direction={:?}:optional={}:const_attribute={}:array={:?}:string_array={:?}:free={:?}:safe_array={:?}:exact_interface_output={:?}",
                param.name,
                param.typ,
                param.direction,
                param.optional,
                param.const_attribute,
                native_array,
                param.string_pointer_array,
                param.free_with,
                param.safe_array_evidence,
                param.exact_interface_output,
            )
        })
        .collect::<Vec<_>>()
        .join("|");
    format!(
        "namespace={};interface={};iid={};method={};projected={};slot={};params=[{}];return={:?};semantic_hresult={:?};enumerator={:?};exact_contract={:?};interface_replacements={:?};exact_interface_output_call={:?};safe_array_error={:?}",
        method.declaring_namespace,
        method.declaring_interface,
        method.declaring_iid,
        method.metadata_name,
        method.projected_name,
        method.vtable_index,
        params,
        method.return_type,
        method.semantic_hresult,
        method.enumerator_next,
        method.exact_contract,
        method.interface_replacement_contracts,
        method.exact_interface_output_call,
        method.safe_array_contract_error,
    )
}

pub(crate) fn raw_method_fingerprint(method: &RawComMethod) -> String {
    format!(
        "{:X}",
        Sha256::digest(canonical_raw_method(method).as_bytes())
    )
}

const ADDRESS_SKIP_SOURCE: &str =
    "9694E26D2E8495A80140053BC399C897621039A9061459364CE31F665298EA99";

fn address_skip_evidence(raw: &RawComMethod) -> Option<RawEvidence> {
    use crate::contract_registry::{ContractKind, ExactFamilyId, exact_method_entry_id};
    (raw.declaring_interface == "IEnumAddress" && raw.metadata_name == "Skip"
        && raw_method_fingerprint(raw) == ADDRESS_SKIP_SOURCE).then(|| RawEvidence::exact_registry(
        exact_method_entry_id(ExactFamilyId::SemanticHresult, &raw.declaring_namespace,
            &raw.declaring_interface, &raw.declaring_iid, "Skip", 5),
        ExactFamilyId::SemanticHresult, ContractKind::SemanticHresult,
        "S_FALSE means fewer addresses than requested were skipped.",
        "https://learn.microsoft.com/windows/win32/api/tapi3if/nf-tapi3if-ienumaddress-skip",
    ))
}

pub(crate) struct CallerArrayContract {
    pub buffer: usize,
    pub actual: Option<usize>,
    citation: &'static str,
}

// NativeArrayInfo proves capacity, not which slots are initialized. The pre-contract
// fingerprint includes the declaring IID, absolute slot, directions and count link.
pub(crate) fn caller_array_contract(raw: &RawComMethod) -> Option<CallerArrayContract> {
    if !matches!(
        raw.declaring_namespace.as_str(),
        "Windows.Win32.Graphics.Direct2D" | "Windows.Win32.Graphics.Imaging"
    ) || !raw
        .params
        .iter()
        .any(|p| p.direction == RawParamDirection::Out && p.native_array.is_some())
    {
        return None;
    }
    let (buffer, actual, citation) = match raw_method_fingerprint(raw).as_str() {
        "3BA51B1F63EEC8C1295BBEB35C92F76AC5BF4294F70D5677FEB365C2E4E01833" => (
            0,
            None,
            "https://learn.microsoft.com/windows/win32/api/d2d1/nf-d2d1-id2d1gradientstopcollection-getgradientstops",
        ),
        "817AA7E241D003A5DA515AC71D05939145B181061D8C0D4749167C949F742C72" => (
            0,
            None,
            "https://learn.microsoft.com/windows/win32/api/d2d1_1/nf-d2d1_1-id2d1gradientstopcollection1-getgradientstops1",
        ),
        "A6A59FB75EF534E123B85CD37B6550CF05470C31856B10420EE1C93C6EAB06EB" => (
            0,
            None,
            "https://learn.microsoft.com/windows/win32/api/d2d1svg/nf-d2d1svg-id2d1svgpointcollection-getpoints",
        ),
        "32FD33A5EC037FBDB03E69F27A5A6C566314492DBA57A8292AD1579013798754"
        | "183059890CADE65775099FAADBF64E23CF0E25BD9B420358FF4C5A4D2576F3C7" => (
            0,
            None,
            "https://learn.microsoft.com/windows/win32/api/d2d1svg/nn-d2d1svg-id2d1svgstrokedasharray",
        ),
        "24E395FDDAF687469DDA8C99CD69B46401B3871D3F41E93645AE39E5FFC47AFB" => (
            1,
            Some(2),
            "https://learn.microsoft.com/windows/win32/api/wincodec/nf-wincodec-iwicpalette-getcolors",
        ),
        _ => return None,
    };
    Some(CallerArrayContract {
        buffer,
        actual,
        citation,
    })
}

impl CallerArrayContract {
    fn evidence(&self, raw: &RawComMethod) -> RawEvidence {
        use crate::contract_registry::{ContractKind, ExactFamilyId, exact_parameter_entry_id};
        RawEvidence::exact_registry(
            exact_parameter_entry_id(
                ExactFamilyId::CountedBuffer,
                &raw.declaring_namespace,
                &raw.declaring_interface,
                &raw.declaring_iid,
                &raw.metadata_name,
                raw.vtable_index,
                self.buffer,
                &raw.params[self.buffer].name,
            ),
            ExactFamilyId::CountedBuffer,
            ContractKind::CountedBuffer,
            if self.actual.is_some() {
                "pcActualColors bounds the initialized WICColor prefix."
            } else {
                "The caller supplies the exact element count for non-owning output storage."
            },
            self.citation,
        )
    }
}

pub(crate) fn collect_evidence_dependencies(
    interface: &ComInterfaceMeta,
) -> crate::contract_registry::EvidenceDependencies {
    use crate::contract_registry::{ComStandardRule, EvidenceDependencies};

    let mut dependencies = EvidenceDependencies::default();
    for entry in borrowed::catalog_entries(interface) {
        dependencies.add_exact(entry.entry_id, entry.family_id, entry.contract_kind);
    }
    dependencies.add_standard(ComStandardRule::IUnknownIdentityRefcount);
    dependencies.add_standard(ComStandardRule::QueryInterfaceOutputPlusOne);
    if interface.coclass_clsid.is_some() {
        dependencies.add_standard(ComStandardRule::ActivationOutputPlusOne);
    }
    for method in interface.raw_methods.as_deref().unwrap_or_default() {
        if raw_hresult(&method.return_type) {
            dependencies.add_standard(ComStandardRule::HresultFailure);
        }
        if let Some(evidence) = &method.semantic_hresult {
            dependencies.consume_raw_evidence(evidence);
        }
        if let Some(enumerator) = &method.enumerator_next {
            dependencies.consume_raw_evidence(&enumerator.evidence);
        }
        if let Some(contract) = caller_array_contract(method) {
            dependencies.consume_raw_evidence(&contract.evidence(method));
        }
        let automation = automation::lookup(method).ok().flatten();
        if let Some(contract) = automation {
            dependencies.consume_raw_evidence(&contract.evidence(method));
        }
        if let Some(contract) = &method.exact_contract {
            dependencies.add_exact(
                contract.entry_id(),
                contract.family_id(),
                contract.contract_kind(),
            );
        }
        if let Some(call) = &method.exact_interface_output_call {
            dependencies.consume_raw_evidence(&call.evidence);
        }
        for replacement in &method.interface_replacement_contracts {
            dependencies.consume_raw_evidence(&replacement.evidence);
        }
        for contract in &method.output_ownership_contracts {
            dependencies.consume_raw_evidence(&contract.evidence);
        }
        for contract in &method.exact_null_input_contracts {
            dependencies.consume_raw_evidence(&contract.evidence);
        }
        for contract in &method.exact_parameter_direction_contracts {
            dependencies.consume_raw_evidence(&contract.evidence);
        }
        if let Some(borrowed) = adapters::borrowed_handle::borrowed_hwnd_evidence_for_declaration(
            &method.declaring_namespace,
            &method.declaring_interface,
            &method.metadata_name,
            method.vtable_index,
        ) {
            dependencies.add_exact(
                borrowed.entry_id(),
                borrowed.family_id(),
                borrowed.contract_kind(),
            );
        }
        for (parameter_index, parameter) in method.params.iter().enumerate() {
            if parameter.const_attribute {
                dependencies
                    .metadata_attributes
                    .insert("ConstAttribute".into());
            }
            for evidence in parameter
                .native_array
                .iter()
                .flat_map(|array| &array.evidence)
            {
                dependencies.consume_raw_evidence(evidence);
            }
            if let Some(free_with) = &parameter.free_with {
                if automation.is_some_and(|plan| plan.outputs.contains(&parameter_index))
                    && matches!(
                        free_with.evidence,
                        RawEvidence::ComStandard(ComStandardRule::BstrReplacement)
                    )
                {
                    dependencies.add_standard(ComStandardRule::BstrOutputOwnershipCleanup);
                } else {
                    dependencies.consume_raw_evidence(&free_with.evidence);
                }
                dependencies.add_standard(ComStandardRule::MatchingStandardCleanup);
            }
            if let Some(safe_array) = &parameter.safe_array_evidence {
                dependencies.add_exact(
                    safe_array.entry_id(),
                    safe_array.family_id(),
                    safe_array.contract_kind(),
                );
            }
            if let Some(output) = &parameter.exact_interface_output {
                dependencies.consume_raw_evidence(&output.evidence);
            }
            if matches!(
                &parameter.typ.native_type,
                RawNativeType::Named {
                    kind: RawNamedKind::Interface | RawNamedKind::RuntimeClass,
                    ..
                }
            ) {
                match parameter.direction {
                    RawParamDirection::In => {
                        dependencies.add_standard(ComStandardRule::InterfaceInputBorrow);
                    }
                    RawParamDirection::Out => {
                        dependencies.add_standard(ComStandardRule::TypedInterfaceOutputPlusOne);
                    }
                    RawParamDirection::InOut => {}
                }
            }
            if is_registered_borrowed_hwnd_output(method, parameter_index) {
                dependencies.add_standard(ComStandardRule::BorrowedHandleNoCleanup);
            }
        }
    }
    dependencies
}

pub(crate) fn collect_exact_registry_entries(
    interface: &ComInterfaceMeta,
) -> Result<Vec<crate::contract_registry::ExactRegistryEntry>, String> {
    use crate::contract_registry::{ExactEntrySelector, ExactRegistryEntry};

    let mut entries = borrowed::catalog_entries(interface);
    for method in interface.raw_methods.as_deref().unwrap_or_default() {
        validate_migrated_source_shape(method)?;
        let method_fingerprint = std::cell::OnceCell::new();
        let get_method_fingerprint = || -> &str {
            method_fingerprint
                .get_or_init(|| {
                    method
                        .exact_interface_output_call
                        .as_ref()
                        .map(|contract| contract.source_fingerprint.clone())
                        .unwrap_or_else(|| raw_method_fingerprint(method))
                })
                .as_str()
        };
        let method_selector = || ExactEntrySelector {
            namespace: method.declaring_namespace.clone(),
            interface: method.declaring_interface.clone(),
            iid: method.declaring_iid.clone(),
            method: method.metadata_name.clone(),
            slot: method.vtable_index,
            parameter: None,
        };
        let record = |evidence: &RawEvidence, parameter: Option<(usize, &RawComParam)>| {
            let RawEvidence::ExactRegistry {
                entry_id,
                family_id,
                contract_kind,
                reason,
                citation,
            } = evidence
            else {
                return None;
            };
            let mut selector = method_selector();
            if entry_id.contains(".param-")
                && let Some((index, parameter)) = parameter
            {
                selector.parameter = Some((index, parameter.name.clone()));
            }
            Some(ExactRegistryEntry {
                entry_id: entry_id.clone(),
                family_id: *family_id,
                contract_kind: *contract_kind,
                selector,
                source_fingerprint: get_method_fingerprint().to_string(),
                reason: reason.clone(),
                citation: citation.clone(),
            })
        };

        if let Some(contract) = automation::lookup(method)?
            && let Some(mut entry) = record(&contract.evidence(method), None)
        {
            entry.source_fingerprint = contract.fingerprint.into();
            entries.push(entry);
        }
        if let Some(contract) = caller_array_contract(method) {
            entries.extend(record(
                &contract.evidence(method),
                Some((contract.buffer, &method.params[contract.buffer])),
            ));
        }
        if let Some(evidence) = &method.semantic_hresult {
            if let Some(mut entry) = record(evidence, None) {
                if let Some(contract) = seeking_status_contract(method) {
                    entry.source_fingerprint = contract.fingerprint.into();
                } else if method.declaring_interface == "IEnumAddress"
                    && method.metadata_name == "Skip"
                {
                    entry.source_fingerprint = ADDRESS_SKIP_SOURCE.into();
                }
                entries.push(entry);
            }
        }
        if let Some(enumerator) = &method.enumerator_next {
            entries.extend(record(&enumerator.evidence, None));
        }
        if let Some(contract) = &method.exact_contract {
            entries.push(ExactRegistryEntry {
                entry_id: contract.entry_id(),
                family_id: contract.family_id(),
                contract_kind: contract.contract_kind(),
                selector: method_selector(),
                source_fingerprint: contract
                    .source_fingerprint
                    .unwrap_or_else(get_method_fingerprint)
                    .into(),
                reason: contract.reason.into(),
                citation: contract.citation.into(),
            });
        }
        if let Some(call) = &method.exact_interface_output_call {
            entries.extend(record(&call.evidence, None));
        }
        for replacement in &method.interface_replacement_contracts {
            entries.extend(record(
                &replacement.evidence,
                method
                    .params
                    .get(replacement.parameter_index)
                    .map(|parameter| (replacement.parameter_index, parameter)),
            ));
        }
        let output_ownership_entry_ids = method
            .output_ownership_contracts
            .iter()
            .filter_map(|contract| match &contract.evidence {
                RawEvidence::ExactRegistry { entry_id, .. } => Some(entry_id.as_str()),
                _ => None,
            })
            .collect::<BTreeSet<_>>();
        for contract in &method.output_ownership_contracts {
            let Some(parameter) = method.params.get(contract.parameter_index) else {
                continue;
            };
            let RawEvidence::ExactRegistry {
                entry_id,
                family_id,
                contract_kind,
                reason,
                citation,
            } = &contract.evidence
            else {
                continue;
            };
            entries.push(ExactRegistryEntry {
                entry_id: entry_id.clone(),
                family_id: *family_id,
                contract_kind: *contract_kind,
                selector: ExactEntrySelector {
                    parameter: Some((contract.parameter_index, parameter.name.clone())),
                    ..method_selector()
                },
                source_fingerprint: contract.source_fingerprint.clone(),
                reason: reason.clone(),
                citation: citation.clone(),
            });
        }
        for contract in &method.exact_null_input_contracts {
            let Some(parameter) = method.params.get(contract.parameter_index) else {
                continue;
            };
            let RawEvidence::ExactRegistry {
                entry_id,
                family_id,
                contract_kind,
                reason,
                citation,
            } = &contract.evidence
            else {
                continue;
            };
            entries.push(ExactRegistryEntry {
                entry_id: entry_id.clone(),
                family_id: *family_id,
                contract_kind: *contract_kind,
                selector: ExactEntrySelector {
                    parameter: Some((contract.parameter_index, parameter.name.clone())),
                    ..method_selector()
                },
                source_fingerprint: contract.source_fingerprint.clone(),
                reason: reason.clone(),
                citation: citation.clone(),
            });
        }
        for contract in &method.exact_parameter_direction_contracts {
            let Some(parameter) = method.params.get(contract.parameter_index) else {
                continue;
            };
            let RawEvidence::ExactRegistry {
                entry_id,
                family_id,
                contract_kind,
                reason,
                citation,
            } = &contract.evidence
            else {
                continue;
            };
            entries.push(ExactRegistryEntry {
                entry_id: entry_id.clone(),
                family_id: *family_id,
                contract_kind: *contract_kind,
                selector: ExactEntrySelector {
                    parameter: Some((contract.parameter_index, parameter.name.clone())),
                    ..method_selector()
                },
                source_fingerprint: contract.source_fingerprint.clone(),
                reason: reason.clone(),
                citation: citation.clone(),
            });
        }
        if let Some(borrowed) = adapters::borrowed_handle::borrowed_hwnd_evidence_for_declaration(
            &method.declaring_namespace,
            &method.declaring_interface,
            &method.metadata_name,
            method.vtable_index,
        ) {
            entries.push(ExactRegistryEntry {
                entry_id: borrowed.entry_id(),
                family_id: borrowed.family_id(),
                contract_kind: borrowed.contract_kind(),
                selector: ExactEntrySelector {
                    parameter: Some((borrowed.parameter_index, borrowed.parameter_name.into())),
                    ..method_selector()
                },
                source_fingerprint: get_method_fingerprint().to_string(),
                reason: borrowed.reason.into(),
                citation: borrowed.citation.into(),
            });
        }
        for (parameter_index, parameter) in method.params.iter().enumerate() {
            for evidence in parameter
                .native_array
                .iter()
                .flat_map(|array| &array.evidence)
            {
                entries.extend(record(evidence, Some((parameter_index, parameter))));
            }
            if let Some(free_with) = &parameter.free_with {
                let duplicate_output_contract = matches!(&free_with.evidence, RawEvidence::ExactRegistry { entry_id, .. }
                        if output_ownership_entry_ids.contains(entry_id.as_str()));
                if !duplicate_output_contract {
                    entries.extend(record(
                        &free_with.evidence,
                        Some((parameter_index, parameter)),
                    ));
                }
            }
            if let Some(safe_array) = &parameter.safe_array_evidence {
                entries.push(ExactRegistryEntry {
                    entry_id: safe_array.entry_id(),
                    family_id: safe_array.family_id(),
                    contract_kind: safe_array.contract_kind(),
                    selector: ExactEntrySelector {
                        parameter: Some((
                            safe_array.parameter_index,
                            safe_array.parameter_name.into(),
                        )),
                        ..method_selector()
                    },
                    source_fingerprint: get_method_fingerprint().to_string(),
                    reason: safe_array.reason.into(),
                    citation: safe_array.citation.into(),
                });
            }
            if let Some(output) = &parameter.exact_interface_output {
                entries.extend(record(&output.evidence, Some((parameter_index, parameter))));
            }
        }
    }
    Ok(entries)
}

fn apply_exact_parameter_direction_overrides(
    compatibility: &mut MethodMeta,
    raw: &mut RawComMethod,
) -> bool {
    let entries = crate::contract_registry::conditional_output_contracts()
        .expect("embedded conditional-output registry must validate");
    for entry in entries {
        let selector = &entry.selector;
        if raw.declaring_namespace != selector.interface.namespace
            || raw.declaring_interface != selector.interface.name
            || !raw
                .declaring_iid
                .eq_ignore_ascii_case(&selector.interface.iid)
            || !raw
                .declaring_iid
                .eq_ignore_ascii_case(&selector.declaring_iid)
            || raw.metadata_name != selector.method
            || raw.vtable_index != selector.absolute_slot
            || raw.params.len() != selector.parameter_count
            || compatibility.params.len() != selector.parameter_count
            || raw_method_fingerprint(raw) != selector.source_fingerprint
            || !selector
                .parameters
                .iter()
                .zip(&raw.params)
                .all(|(expected, actual)| {
                    expected.name == actual.name
                        && expected.native_type == raw_type_registry_name(&actual.typ)
                        && expected.pointer_depth == actual.typ.pointer_depth
                        && expected.direction == raw_direction_key(actual.direction)
                        && expected.optional == actual.optional
                        && expected.constness == raw_constness_key(actual.typ.constness)
                        && expected.const_attribute == actual.const_attribute
                })
        {
            continue;
        }
        let citation = entry
            .evidence
            .iter()
            .filter_map(|source| {
                source
                    .url
                    .as_deref()
                    .or(source.file.as_deref())
                    .map(|value| format!("{}:{value}", source.kind.key()))
            })
            .collect::<Vec<_>>()
            .join("; ");
        for output in &entry.contract.outputs {
            let index = output.parameter_index;
            raw.params[index].direction = RawParamDirection::Out;
            raw.params[index].exact_interface_output = Some(RawExactInterfaceOutputContract {
                interface_iid: output.interface_iid.clone(),
                argument_optional: output.argument_optional,
                nullable_on_success: output.nullable_on_success,
                evidence: RawEvidence::exact_registry(
                    entry.entry_id.clone(),
                    entry.family_id,
                    entry.kind,
                    entry.reason.clone(),
                    citation.clone(),
                ),
            });
            compatibility.params[index].direction = ParamDirection::Out;
        }
        raw.exact_interface_output_call = Some(RawExactInterfaceOutputCallContract {
            source_fingerprint: selector.source_fingerprint.clone(),
            public_input_param_indices: entry.contract.public_input_parameter_indices.clone(),
            flags_param_index: entry.contract.flags_parameter_index,
            context_param_index: entry.contract.context_parameter_index,
            synchronous_output_param_index: entry.contract.synchronous.output_parameter_index,
            semisynchronous_output_param_index: entry
                .contract
                .semisynchronous
                .output_parameter_index,
            synchronous_flags: entry.contract.synchronous.flags,
            semisynchronous_flag_value: entry.contract.semisynchronous.flags,
            flags_option_name: entry.contract.flags_option_name.clone(),
            synchronous_output_option_name: entry.contract.synchronous.option_name.clone(),
            semisynchronous_output_option_name: entry.contract.semisynchronous.option_name.clone(),
            evidence: RawEvidence::exact_registry(
                entry.entry_id.clone(),
                entry.family_id,
                entry.kind,
                entry.reason.clone(),
                citation,
            ),
        });
        return true;
    }
    false
}

fn apply_exact_output_ownership_contracts(
    compatibility: &mut MethodMeta,
    raw: &mut RawComMethod,
) -> bool {
    let entries = crate::contract_registry::ownership_output_contracts()
        .expect("embedded ownership contract registry must validate");
    let mut source_fingerprint: Option<String> = None;
    let mut attached = false;
    for entry in entries {
        let selector = &entry.selector;
        if raw.declaring_namespace != selector.interface.namespace
            || raw.declaring_interface != selector.interface.name
            || !raw
                .declaring_iid
                .eq_ignore_ascii_case(&selector.interface.iid)
            || !raw
                .declaring_iid
                .eq_ignore_ascii_case(&selector.declaring_iid)
            || raw.metadata_name != selector.method
            || raw.vtable_index != selector.absolute_slot
            || raw.params.len() != selector.parameter_count
            || compatibility.params.len() != selector.parameter_count
        {
            continue;
        }
        let fingerprint = source_fingerprint.get_or_insert_with(|| raw_method_fingerprint(raw));
        if fingerprint.as_str() != selector.source_fingerprint
            || !selector
                .parameters
                .iter()
                .zip(&raw.params)
                .all(|(expected, actual)| {
                    expected.name == actual.name
                        && expected.native_type == raw_type_registry_name(&actual.typ)
                        && expected.pointer_depth == actual.typ.pointer_depth
                        && expected.direction == raw_direction_key(actual.direction)
                        && expected.optional == actual.optional
                        && expected.constness == raw_constness_key(actual.typ.constness)
                        && expected.const_attribute == actual.const_attribute
                })
        {
            continue;
        }

        let index = entry.contract.parameter_index;
        let parameter = &mut raw.params[index];
        if parameter.free_with.is_some() {
            continue;
        }
        let citation = entry
            .evidence
            .iter()
            .filter_map(|source| {
                source
                    .url
                    .as_deref()
                    .or(source.file.as_deref())
                    .map(|value| format!("{}:{value}", source.kind.key()))
            })
            .collect::<Vec<_>>()
            .join("; ");
        let evidence = RawEvidence::exact_registry(
            entry.entry_id.clone(),
            entry.family_id,
            entry.kind,
            entry.reason.clone(),
            citation,
        );
        parameter.free_with = Some(RawFreeWith {
            function: match entry.contract.cleanup {
                crate::contract_registry::OutputAllocationCleanup::CoTaskMemFree => "CoTaskMemFree",
                crate::contract_registry::OutputAllocationCleanup::DeleteObject => "DeleteObject",
            }
            .into(),
            evidence: evidence.clone(),
        });
        compatibility.owned_outputs.push(OwnedOutput {
            param_index: index,
            free_with: "CoTaskMemFree".into(),
        });
        raw.output_ownership_contracts
            .push(RawOutputOwnershipContract {
                parameter_index: index,
                source_fingerprint: fingerprint.clone(),
                evidence,
            });
        attached = true;
    }
    attached
}

fn apply_exact_direction_contracts(compatibility: &mut MethodMeta, raw: &mut RawComMethod) -> bool {
    let mut source_fingerprint: Option<String> = None;
    let mut attached = false;
    for entry in adapters::parameter_direction::entries() {
        if raw.declaring_namespace != entry.declaring_namespace
            || raw.declaring_interface != entry.declaring_interface
            || !raw.declaring_iid.eq_ignore_ascii_case(entry.declaring_iid)
            || raw.metadata_name != entry.method_name
            || raw.vtable_index != entry.vtable_index
            || raw.params.len() != entry.parameter_count
            || compatibility.params.len() != entry.parameter_count
        {
            continue;
        }
        let fingerprint = source_fingerprint.get_or_insert_with(|| raw_method_fingerprint(raw));
        if fingerprint.as_str() != entry.source_fingerprint
            || !raw_parameters_match_selector(raw, entry.selector)
        {
            continue;
        }
        let Some(parameter) = raw.params.get(entry.parameter_index) else {
            continue;
        };
        if parameter.name != entry.parameter_name
            || parameter.direction != RawParamDirection::InOut
            || parameter.typ.pointer_depth == 0
        {
            continue;
        }
        if entry.direction == crate::contract_registry::OutputDirection::Out {
            raw.params[entry.parameter_index].direction = RawParamDirection::Out;
            compatibility.params[entry.parameter_index].direction = ParamDirection::Out;
        }
        raw.exact_parameter_direction_contracts
            .push(RawExactParameterDirectionContract {
                parameter_index: entry.parameter_index,
                source_fingerprint: fingerprint.clone(),
                evidence: RawEvidence::exact_registry(
                    entry.entry_id(),
                    entry.family_id(),
                    entry.contract_kind(),
                    entry.reason,
                    entry.citation,
                ),
            });
        attached = true;
    }
    attached
}

fn apply_exact_null_input_contracts(raw: &mut RawComMethod) -> bool {
    let mut source_fingerprint: Option<String> = None;
    let mut attached = false;
    for entry in adapters::null_input::entries() {
        if raw.declaring_namespace != entry.declaring_namespace
            || raw.declaring_interface != entry.declaring_interface
            || !raw.declaring_iid.eq_ignore_ascii_case(entry.declaring_iid)
            || raw.metadata_name != entry.method_name
            || raw.vtable_index != entry.vtable_index
            || raw.params.len() != entry.parameter_count
        {
            continue;
        }
        let fingerprint = source_fingerprint.get_or_insert_with(|| raw_method_fingerprint(raw));
        if fingerprint.as_str() != entry.source_fingerprint
            || !raw_parameters_match_selector(raw, entry.selector)
        {
            continue;
        }
        let Some(parameter) = raw.params.get(entry.parameter_index) else {
            continue;
        };
        if parameter.name != entry.parameter_name
            || parameter.direction != RawParamDirection::In
            || parameter.typ.pointer_depth == 0
            || !matches!(parameter.typ.native_type, RawNativeType::Void)
        {
            continue;
        }
        raw.exact_null_input_contracts
            .push(RawExactNullInputContract {
                parameter_index: entry.parameter_index,
                source_fingerprint: fingerprint.clone(),
                evidence: RawEvidence::exact_registry(
                    entry.entry_id(),
                    entry.family_id(),
                    entry.contract_kind(),
                    entry.reason,
                    entry.citation,
                ),
            });
        attached = true;
    }
    attached
}

fn raw_type_registry_name(typ: &RawComType) -> String {
    match &typ.native_type {
        RawNativeType::Named {
            namespace, name, ..
        } => format!("{namespace}.{name}"),
        other => format!("{other:?}").to_ascii_lowercase(),
    }
}

fn raw_parameters_match_selector(
    raw: &RawComMethod,
    selector: &crate::contract_registry::ContractSelector,
) -> bool {
    raw.params.len() == selector.parameter_count
        && selector.parameters.len() == raw.params.len()
        && selector.parameters.iter().zip(&raw.params).enumerate().all(
            |(index, (expected, actual))| {
                expected.index == index
                    && expected.name == actual.name
                    && expected.native_type == raw_type_registry_name(&actual.typ)
                    && expected.pointer_depth == actual.typ.pointer_depth
                    && expected.direction == raw_direction_key(actual.direction)
                    && expected.optional == actual.optional
                    && expected.constness == raw_constness_key(actual.typ.constness)
                    && expected.const_attribute == actual.const_attribute
            },
        )
}

const fn raw_direction_key(direction: RawParamDirection) -> &'static str {
    match direction {
        RawParamDirection::In => "in",
        RawParamDirection::Out => "out",
        RawParamDirection::InOut => "inout",
    }
}

const fn raw_constness_key(constness: RawConstness) -> &'static str {
    match constness {
        RawConstness::Const => "const",
        RawConstness::Mutable => "mutable",
        RawConstness::Mixed => "mixed",
        RawConstness::Unspecified => "unspecified",
    }
}

fn apply_safe_array_evidence(raw: &mut RawComMethod) {
    for parameter_index in 0..raw.params.len() {
        let declaration_evidence = adapters::safearray::safe_array_evidence_for_declaration(
            &raw.declaring_namespace,
            &raw.declaring_interface,
            &raw.metadata_name,
            parameter_index,
        );
        let is_safe_array = matches!(
            &raw.params[parameter_index].typ.native_type,
            RawNativeType::Named {
                namespace,
                name,
                ..
            } if namespace == "Windows.Win32.System.Com" && name == "SAFEARRAY"
        );
        if !is_safe_array {
            if declaration_evidence.is_some() {
                raw.safe_array_contract_error = Some(format!(
                    "{}.{} SAFEARRAY evidence signature no longer matches metadata",
                    raw.declaring_interface, raw.metadata_name
                ));
            }
            continue;
        }
        let Some(evidence) = adapters::safearray::registered_safe_array_evidence(
            &raw.declaring_namespace,
            &raw.declaring_interface,
            &raw.declaring_iid,
            &raw.metadata_name,
            raw.vtable_index,
            parameter_index,
        ) else {
            if declaration_evidence.is_some() {
                raw.safe_array_contract_error = Some(format!(
                    "{}.{} SAFEARRAY evidence identity no longer matches metadata",
                    raw.declaring_interface, raw.metadata_name
                ));
            }
            continue;
        };
        if let Err(error) = validate_safe_array_evidence(raw, &evidence) {
            raw.safe_array_contract_error = Some(error);
            continue;
        }
        raw.params[parameter_index].safe_array_evidence = Some(evidence);
    }
}

fn validate_safe_array_evidence(
    raw: &RawComMethod,
    evidence: &RawSafeArrayEvidence,
) -> Result<(), String> {
    if raw.declaring_namespace != evidence.declaring_namespace
        || raw.declaring_interface != evidence.declaring_interface
        || !raw
            .declaring_iid
            .eq_ignore_ascii_case(evidence.declaring_iid)
        || raw.metadata_name != evidence.method_name
        || raw.projected_name != evidence.method_name
        || raw.vtable_index != evidence.vtable_index
        || evidence.parameter_index >= raw.params.len()
    {
        return Err(format!(
            "{}.{} SAFEARRAY evidence identity no longer matches metadata",
            evidence.declaring_interface, evidence.method_name
        ));
    }
    let parameter = &raw.params[evidence.parameter_index];
    if parameter.name != evidence.parameter_name
        || !matches!(
            &parameter.typ.native_type,
            RawNativeType::Named {
                namespace,
                name,
                ..
            } if namespace == "Windows.Win32.System.Com" && name == "SAFEARRAY"
        )
        || parameter.optional
        || parameter.native_array.is_some()
        || parameter.string_pointer_array.is_some()
        || parameter.free_with.is_some()
        || match evidence.ownership {
            RawSafeArrayOwnership::BorrowedInput => {
                parameter.direction != RawParamDirection::In || parameter.typ.pointer_depth != 1
            }
            RawSafeArrayOwnership::OwnedOutput => {
                parameter.direction != RawParamDirection::Out || parameter.typ.pointer_depth != 2
            }
        }
        || parameter.typ.constness != RawConstness::Mutable
        || evidence.element_iid.is_some()
            != (evidence.element_vartype == RawSafeArrayVartype::Unknown)
        || raw_method_shape(raw) != evidence.raw_method_shape
        || adapters::safearray::contract_for_evidence(evidence)
            .is_none_or(|entry| !raw_parameters_match_selector(raw, &entry.selector))
    {
        return Err(format!(
            "{}.{} SAFEARRAY signature no longer matches exact documented evidence",
            evidence.declaring_interface, evidence.method_name
        ));
    }
    Ok(())
}

pub(crate) fn validate_attached_safe_array_evidence(raw: &RawComMethod) -> Result<(), String> {
    if let Some(error) = &raw.safe_array_contract_error {
        return Err(error.clone());
    }
    for evidence in raw
        .params
        .iter()
        .filter_map(|parameter| parameter.safe_array_evidence.as_ref())
    {
        let registered = adapters::safearray::registered_safe_array_evidence(
            &raw.declaring_namespace,
            &raw.declaring_interface,
            &raw.declaring_iid,
            &raw.metadata_name,
            raw.vtable_index,
            evidence.parameter_index,
        )
        .ok_or_else(|| {
            format!(
                "{}.{} SAFEARRAY evidence is no longer registered",
                evidence.declaring_interface, evidence.method_name
            )
        })?;
        if registered != *evidence {
            return Err(format!(
                "{}.{} SAFEARRAY evidence no longer matches the registry",
                evidence.declaring_interface, evidence.method_name
            ));
        }
        validate_safe_array_evidence(raw, evidence)?;
    }
    Ok(())
}

pub(crate) fn validate_borrowed_hwnd_output_evidence(raw: &RawComMethod) -> Result<(), String> {
    let Some(evidence) = adapters::borrowed_handle::borrowed_hwnd_evidence_for_declaration(
        &raw.declaring_namespace,
        &raw.declaring_interface,
        &raw.metadata_name,
        raw.vtable_index,
    ) else {
        return Ok(());
    };
    let registered = adapters::borrowed_handle::registered_borrowed_hwnd_output(
        &raw.declaring_namespace,
        &raw.declaring_interface,
        &raw.declaring_iid,
        &raw.metadata_name,
        raw.vtable_index,
        evidence.parameter_index,
    )
    .ok_or_else(|| {
        format!(
            "{}.{} borrowed HWND evidence identity no longer matches metadata",
            evidence.declaring_interface, evidence.method_name
        )
    })?;
    if registered != evidence
        || raw.params.len() != evidence.parameter_count
        || evidence.parameter_index >= raw.params.len()
    {
        return Err(format!(
            "{}.{} borrowed HWND evidence no longer matches the registry",
            evidence.declaring_interface, evidence.method_name
        ));
    }
    let parameter = &raw.params[evidence.parameter_index];
    if parameter.name != evidence.parameter_name
        || parameter.direction != RawParamDirection::Out
        || parameter.optional != evidence.optional
        || parameter.const_attribute
        || parameter.typ.pointer_depth != 1
        || parameter.typ.constness != RawConstness::Mutable
        || !matches!(
            &parameter.typ.native_type,
            RawNativeType::Named {
                namespace,
                name,
                ..
            } if namespace == "Windows.Win32.Foundation" && name == "HWND"
        )
        || parameter.native_array.is_some()
        || parameter.string_pointer_array.is_some()
        || parameter.free_with.is_some()
        || parameter.safe_array_evidence.is_some()
        || !raw_hresult(&raw.return_type)
        || raw.semantic_hresult.is_some()
        || raw.enumerator_next.is_some()
        || raw.exact_contract.is_some()
        || raw.safe_array_contract_error.is_some()
    {
        return Err(format!(
            "{}.{} signature no longer matches exact documented borrowed HWND evidence",
            evidence.declaring_interface, evidence.method_name
        ));
    }
    Ok(())
}

pub(crate) fn is_registered_borrowed_hwnd_output(
    raw: &RawComMethod,
    parameter_index: usize,
) -> bool {
    adapters::borrowed_handle::registered_borrowed_hwnd_output(
        &raw.declaring_namespace,
        &raw.declaring_interface,
        &raw.declaring_iid,
        &raw.metadata_name,
        raw.vtable_index,
        parameter_index,
    )
    .is_some()
}

pub(crate) fn raw_method_shape(raw: &RawComMethod) -> String {
    let mut shape = format!("{}@{}(", raw.metadata_name, raw.vtable_index);
    for (index, parameter) in raw.params.iter().enumerate() {
        if index != 0 {
            shape.push(',');
        }

        shape.push_str(&parameter.name);
        shape.push(':');
        shape.push_str(match parameter.direction {
            RawParamDirection::In => "in",
            RawParamDirection::Out => "out",
            RawParamDirection::InOut => "inout",
        });
        shape.push(':');
        shape.push_str(if parameter.optional {
            "optional"
        } else {
            "required"
        });
        shape.push(':');
        shape.push_str(if parameter.const_attribute {
            "constattr"
        } else {
            "noconstattr"
        });
        shape.push(':');
        push_raw_type_shape(&mut shape, &parameter.typ);
        if let Some(relation) = &parameter.native_array {
            shape.push_str(&format!(
                ":array={:?}/{:?}/{:?}/{}/{}/{:?}",
                relation.count_param_index,
                relation.actual_length_param_index,
                relation.unit,
                relation.two_call,
                relation.projected_capacity,
                relation.constness
            ));
        }
        if let Some(array) = &parameter.string_pointer_array {
            shape.push_str(&format!(
                ":strings={:?}/{}/{:?}/{:?}",
                array.encoding, array.pointer_depth, array.constness, array.ownership
            ));
        }
        if let Some(free_with) = &parameter.free_with {
            shape.push_str(":free=");
            shape.push_str(&free_with.function);
        }
    }
    shape.push_str(")->");
    push_raw_type_shape(&mut shape, &raw.return_type);
    shape.push_str(if raw.semantic_hresult.is_some() {
        ":semantic_hresult"
    } else {
        ":plain_hresult"
    });
    shape.push_str(if raw.enumerator_next.is_some() {
        ":enumerator_next"
    } else {
        ":not_enumerator_next"
    });
    shape
}

fn push_raw_type_shape(shape: &mut String, typ: &RawComType) {
    match &typ.native_type {
        RawNativeType::Void => shape.push_str("void"),
        RawNativeType::Bool => shape.push_str("bool"),
        RawNativeType::I8 => shape.push_str("i8"),
        RawNativeType::U8 => shape.push_str("u8"),
        RawNativeType::I16 => shape.push_str("i16"),
        RawNativeType::U16 => shape.push_str("u16"),
        RawNativeType::I32 => shape.push_str("i32"),
        RawNativeType::U32 => shape.push_str("u32"),
        RawNativeType::I64 => shape.push_str("i64"),
        RawNativeType::U64 => shape.push_str("u64"),
        RawNativeType::F32 => shape.push_str("f32"),
        RawNativeType::F64 => shape.push_str("f64"),
        RawNativeType::Char16 => shape.push_str("char16"),
        RawNativeType::ISize => shape.push_str("isize"),
        RawNativeType::USize => shape.push_str("usize"),
        RawNativeType::String => shape.push_str("string"),
        RawNativeType::Object => shape.push_str("object"),
        RawNativeType::Named {
            namespace,
            name,
            kind,
            iid,
            ..
        } => {
            shape.push_str(namespace);
            shape.push('.');
            shape.push_str(name);
            shape.push_str(&format!("[{kind:?}]"));
            if let Some(iid) = iid {
                shape.push('{');
                shape.push_str(iid);
                shape.push('}');
            }
        }
        RawNativeType::Array(element) => {
            shape.push_str("array<");
            push_raw_type_shape(shape, element);
            shape.push('>');
        }
        RawNativeType::FixedArray { element, count } => {
            shape.push_str(&format!("fixed[{count}]<"));
            push_raw_type_shape(shape, element);
            shape.push('>');
        }
        RawNativeType::Unknown(name) => {
            shape.push_str("unknown<");
            shape.push_str(name);
            shape.push('>');
        }
    }
    shape.push_str(&format!("/ptr{}/{:?}", typ.pointer_depth, typ.constness));
    if let Some(underlying) = &typ.underlying {
        shape.push_str("/underlying=");
        push_raw_type_shape(shape, underlying);
    }
}

fn apply_exact_method_contract(
    interface_namespace: &str,
    interface_name: &str,
    interface_iid: &str,
    compatibility: &mut MethodMeta,
    raw: &mut RawComMethod,
) {
    let Some(contract) =
        registered_exact_method_contract(interface_namespace, interface_name, &raw.metadata_name)
    else {
        return;
    };
    raw.exact_contract = Some(contract.clone());
    if !interface_iid.eq_ignore_ascii_case(contract.declaring_iid)
        || raw.vtable_index != contract.vtable_index
    {
        return;
    }
    match contract.kind {
        RawExactMethodContractKind::FixedCapacityBytes => {
            if !raw_imf_get_blob_metadata_shape(raw) {
                return;
            }
            let relation = raw.params[contract.buffer_param_index]
                .native_array
                .as_mut()
                .expect("validated GetBlob NativeArrayInfo");
            relation.actual_length_param_index = contract.actual_length_param_index;
            relation.unit = RawCountUnit::Bytes;
            relation.projected_capacity = true;
            relation.constness = Some(RawConstness::Mutable);
            relation.evidence.push(RawEvidence::exact_registry(
                contract.entry_id(),
                contract.family_id(),
                crate::contract_registry::ContractKind::BoundedTwoCall,
                contract.reason,
                contract.citation,
            ));
            let actual = contract
                .actual_length_param_index
                .expect("fixed-capacity GetBlob has an actual byte count");
            raw.params[actual].direction = RawParamDirection::Out;
            compatibility.params[actual].direction = ParamDirection::Out;
        }
        RawExactMethodContractKind::UnsafePrivateData => {
            let Some(buffer) = raw.params.get(contract.buffer_param_index) else {
                return;
            };
            if !raw_private_data_shape(raw, buffer.optional) {
                return;
            }
        }
        RawExactMethodContractKind::StatStg => {}
        RawExactMethodContractKind::Malloc => {}
        RawExactMethodContractKind::AudioFormatOwnedOutput => {}
        RawExactMethodContractKind::AudioFormatSupport => {}
        RawExactMethodContractKind::NullableAudioFormatInput => {}
        RawExactMethodContractKind::RestrictedEndpointActivation => {}
        RawExactMethodContractKind::BorrowedStgMediumInput
        | RawExactMethodContractKind::PreservedStgMediumInOut
        | RawExactMethodContractKind::CanonicalFormatEtc => {}
        RawExactMethodContractKind::FlagSelectedString => {
            let buffer = contract.buffer_param_index;
            let capacity = contract.capacity_param_index;
            let discriminator = contract
                .discriminator_param_index
                .expect("flag-selected string discriminator");
            let reserved = contract
                .reserved_null_param_index
                .expect("flag-selected string reserved pointer");
            let Some(relation) = raw.params[buffer].native_array.as_mut() else {
                raw.params[buffer].native_array = Some(RawArrayRelation {
                    count_param_index: Some(capacity),
                    count_const: None,
                    actual_length_param_index: None,
                    unit: RawCountUnit::Elements,
                    two_call: false,
                    projected_capacity: false,
                    constness: Some(RawConstness::Mutable),
                    evidence: vec![RawEvidence::exact_registry(
                        contract.entry_id(),
                        contract.family_id(),
                        contract.contract_kind(),
                        contract.reason,
                        contract.citation,
                    )],
                });
                if let RawNativeType::Named {
                    namespace, name, ..
                } = &mut raw.params[buffer].typ.native_type
                {
                    *namespace = "Windows.Win32.Foundation".into();
                    *name = "PWSTR".into();
                }
                compatibility.params[buffer].direction = ParamDirection::OutStringBuffer {
                    count_param_index: capacity,
                };
                compatibility.preserve_hresult = true;
                debug_assert_ne!(discriminator, reserved);
                return;
            };
            relation.count_param_index = Some(capacity);
            relation.unit = RawCountUnit::Elements;
            relation.projected_capacity = false;
            relation.constness = Some(RawConstness::Mutable);
        }
    }
}

fn known_exact_method_contract(
    namespace: &str,
    interface: &str,
    iid: &str,
    method: &str,
    slot: usize,
) -> Option<RawExactMethodContract> {
    registered_exact_method_contract(namespace, interface, method).filter(|contract| {
        iid.eq_ignore_ascii_case(contract.declaring_iid) && slot == contract.vtable_index
    })
}

fn registered_exact_method_contract(
    namespace: &str,
    interface: &str,
    method: &str,
) -> Option<RawExactMethodContract> {
    let (kind, buffer, capacity, actual, reason, citation) = match (namespace, interface, method) {
        ("Windows.Win32.Media.MediaFoundation", "IMFAttributes", "GetBlob") => (
            RawExactMethodContractKind::FixedCapacityBytes,
            1,
            2,
            Some(3),
            "IMFAttributes::GetBlob documents a caller-allocated byte buffer with an input byte capacity and output actual byte count",
            "https://learn.microsoft.com/windows/win32/api/mfobjects/nf-mfobjects-imfattributes-getblob",
        ),
        ("Windows.Win32.System.Com", "IStream", "Stat") => (
            RawExactMethodContractKind::StatStg,
            0,
            1,
            None,
            "IStream::Stat returns an owned STATSTG whose nested name is allocated with CoTaskMem",
            "https://learn.microsoft.com/windows/win32/api/objidl/nf-objidl-istream-stat",
        ),
        ("Windows.Win32.System.Com.StructuredStorage", "IStorage", "Stat") => (
            RawExactMethodContractKind::StatStg,
            0,
            1,
            None,
            "IStorage::Stat returns an owned STATSTG whose nested name is allocated with CoTaskMem",
            "https://learn.microsoft.com/windows/win32/api/objidl/nf-objidl-istorage-stat",
        ),
        ("Windows.Win32.UI.Shell", "IContextMenu", "GetCommandString") => (
            RawExactMethodContractKind::FlagSelectedString,
            3,
            4,
            None,
            "IContextMenu::GetCommandString selects UTF-16 caller-buffer or validation semantics by GCS flag and requires pReserved to be native null",
            "https://learn.microsoft.com/windows/win32/api/shobjidl_core/nf-shobjidl_core-icontextmenu-getcommandstring",
        ),
        ("Windows.Win32.System.Com", "IMalloc", "Alloc") => (
            RawExactMethodContractKind::Malloc,
            0,
            0,
            None,
            "IMalloc::Alloc returns allocator-owned memory that must be released with the same IMalloc::Free",
            "https://learn.microsoft.com/windows/win32/api/objidl/nf-objidl-imalloc-alloc",
        ),
        ("Windows.Win32.System.Com", "IMalloc", "Realloc") => (
            RawExactMethodContractKind::Malloc,
            0,
            1,
            None,
            "IMalloc::Realloc consumes a nullable allocation address and returns memory owned by the same allocator",
            "https://learn.microsoft.com/windows/win32/api/objidl/nf-objidl-imalloc-realloc",
        ),
        ("Windows.Win32.System.Com", "IMalloc", "Free") => (
            RawExactMethodContractKind::Malloc,
            0,
            0,
            None,
            "IMalloc::Free accepts only memory allocated by a compatible IMalloc instance",
            "https://learn.microsoft.com/windows/win32/api/objidl/nf-objidl-imalloc-free",
        ),
        ("Windows.Win32.System.Com", "IMalloc", "GetSize") => (
            RawExactMethodContractKind::Malloc,
            0,
            0,
            None,
            "IMalloc::GetSize accepts a nullable allocation address owned by a compatible allocator",
            "https://learn.microsoft.com/windows/win32/api/objidl/nf-objidl-imalloc-getsize",
        ),
        ("Windows.Win32.System.Com", "IMalloc", "DidAlloc") => (
            RawExactMethodContractKind::Malloc,
            0,
            0,
            None,
            "IMalloc::DidAlloc inspects a nullable allocation address without taking ownership",
            "https://learn.microsoft.com/windows/win32/api/objidl/nf-objidl-imalloc-didalloc",
        ),
        ("Windows.Win32.System.Com", "IMalloc", "HeapMinimize") => (
            RawExactMethodContractKind::Malloc,
            0,
            0,
            None,
            "IMalloc::HeapMinimize has no parameters and no return value",
            "https://learn.microsoft.com/windows/win32/api/objidl/nf-objidl-imalloc-heapminimize",
        ),
        ("Windows.Win32.System.Com", "IDataObject", "GetDataHere") => (
            RawExactMethodContractKind::PreservedStgMediumInOut,
            1,
            0,
            None,
            "IDataObject::GetDataHere fills caller-allocated storage without resizing or replacing the HGLOBAL and must leave pUnkForRelease null; the caller retains cleanup responsibility",
            "https://learn.microsoft.com/windows/win32/api/objidl/nf-objidl-idataobject-getdatahere",
        ),
        ("Windows.Win32.System.Com", "IDataObject", "SetData") => (
            RawExactMethodContractKind::BorrowedStgMediumInput,
            1,
            0,
            None,
            "IDataObject::SetData transfers STGMEDIUM ownership only when fRelease is TRUE; the safe projection pins fRelease to FALSE so call-local HGLOBAL storage remains caller-owned",
            "https://learn.microsoft.com/windows/win32/api/objidl/nf-objidl-idataobject-setdata",
        ),
        (
            "Windows.Win32.Media.DeviceManager",
            "IMDSPDeviceControl" | "IWMDMDeviceControl",
            "Record",
        ) => (
            RawExactMethodContractKind::NullableAudioFormatInput,
            0,
            0,
            None,
            "Record accepts a null WAVEFORMATEX pointer to select the device default format; explicit formats are borrowed for the call",
            if interface == "IMDSPDeviceControl" {
                "https://learn.microsoft.com/windows/win32/api/mswmdm/nf-mswmdm-imdspdevicecontrol-record"
            } else {
                "https://learn.microsoft.com/windows/win32/api/mswmdm/nf-mswmdm-iwmdmdevicecontrol-record"
            },
        ),
        ("Windows.Win32.Media.Audio", "IMMDevice", "Activate") => (
            RawExactMethodContractKind::RestrictedEndpointActivation,
            3,
            0,
            None,
            "IMMDevice::Activate returns a counted interface reference for the requested IID; the safe subset uses CLSCTX_INPROC_SERVER and null activation parameters for documented endpoint interfaces",
            "https://learn.microsoft.com/windows/win32/api/mmdeviceapi/nf-mmdeviceapi-immdevice-activate",
        ),
        ("Windows.Win32.Media.Audio", "IAudioClient", "IsFormatSupported") => (
            RawExactMethodContractKind::AudioFormatSupport,
            2,
            0,
            None,
            "IAudioClient::IsFormatSupported requests a closest-match output only for shared mode and returns that format with CoTaskMem ownership",
            "https://learn.microsoft.com/windows/win32/api/audioclient/nf-audioclient-iaudioclient-isformatsupported",
        ),
        ("Windows.Win32.Media.Audio", "IAudioClient", "GetMixFormat") => (
            RawExactMethodContractKind::AudioFormatOwnedOutput,
            0,
            0,
            None,
            "IAudioClient::GetMixFormat returns variable-length WAVEFORMATEX storage allocated with CoTaskMem",
            "https://learn.microsoft.com/windows/win32/api/audioclient/nf-audioclient-iaudioclient-getmixformat",
        ),
        ("Windows.Win32.Media.Audio", "IAudioClient3", "GetCurrentSharedModeEnginePeriod") => (
            RawExactMethodContractKind::AudioFormatOwnedOutput,
            0,
            0,
            None,
            "IAudioClient3::GetCurrentSharedModeEnginePeriod returns variable-length WAVEFORMATEX storage allocated with CoTaskMem",
            "https://learn.microsoft.com/windows/win32/api/audioclient/nf-audioclient-iaudioclient3-getcurrentsharedmodeengineperiod",
        ),
        ("Windows.Win32.System.Ole", "IOleCache", "SetData") => (
            RawExactMethodContractKind::BorrowedStgMediumInput,
            1,
            0,
            None,
            "IOleCache::SetData transfers STGMEDIUM ownership when fRelease is TRUE; the safe projection fixes FALSE so the cache borrows call-local storage",
            "https://learn.microsoft.com/windows/win32/api/oleidl/nf-oleidl-iolecache-setdata",
        ),
        ("Windows.Win32.System.Com", "IDataObject", "GetCanonicalFormatEtc") => (
            RawExactMethodContractKind::CanonicalFormatEtc,
            1,
            0,
            None,
            "IDataObject::GetCanonicalFormatEtc ignores tymed on S_OK and returns the input format on DATA_S_SAMEFORMATETC without decoding the unused output",
            "https://learn.microsoft.com/windows/win32/api/objidl/nf-objidl-idataobject-getcanonicalformatetc",
        ),
        ("Windows.Win32.Graphics.Dxgi", "IDXGIObject", "GetPrivateData") => (
            RawExactMethodContractKind::UnsafePrivateData,
            2,
            1,
            Some(1),
            "IDXGIObject::GetPrivateData may return an AddRef'd interface pointer set by SetPrivateDataInterface, so a generic Buffer result would lose ownership",
            "https://learn.microsoft.com/windows/win32/api/dxgi/nf-dxgi-idxgiobject-getprivatedata",
        ),
        ("Windows.Win32.Graphics.Direct3D10", "ID3D10DeviceChild", "GetPrivateData") => (
            RawExactMethodContractKind::UnsafePrivateData,
            2,
            1,
            Some(1),
            "ID3D10DeviceChild::GetPrivateData may return an AddRef'd interface pointer, and its documentation gives destructive rather than sizing semantics for NULL data",
            "https://learn.microsoft.com/windows/win32/api/d3d10/nf-d3d10-id3d10devicechild-getprivatedata",
        ),
        ("Windows.Win32.Graphics.Direct3D10", "ID3D10Device", "GetPrivateData") => (
            RawExactMethodContractKind::UnsafePrivateData,
            2,
            1,
            Some(1),
            "ID3D10Device::GetPrivateData may return an AddRef'd interface pointer, and its documentation gives destructive rather than sizing semantics for NULL data",
            "https://learn.microsoft.com/windows/win32/api/d3d10/nf-d3d10-id3d10device-getprivatedata",
        ),
        ("Windows.Win32.Graphics.Direct3D11", "ID3D11DeviceChild", "GetPrivateData") => (
            RawExactMethodContractKind::UnsafePrivateData,
            2,
            1,
            Some(1),
            "ID3D11DeviceChild::GetPrivateData may return an AddRef'd interface pointer set by SetPrivateDataInterface, so a generic Buffer result would lose ownership",
            "https://learn.microsoft.com/windows/win32/api/d3d11/nf-d3d11-id3d11devicechild-getprivatedata",
        ),
        ("Windows.Win32.Graphics.Direct3D11", "ID3D11Device", "GetPrivateData") => (
            RawExactMethodContractKind::UnsafePrivateData,
            2,
            1,
            Some(1),
            "ID3D11Device::GetPrivateData may return an AddRef'd interface pointer set by SetPrivateDataInterface, so a generic Buffer result would lose ownership",
            "https://learn.microsoft.com/windows/win32/api/d3d11/nf-d3d11-id3d11device-getprivatedata",
        ),
        ("Windows.Win32.Graphics.Direct3D12", "ID3D12Object", "GetPrivateData") => (
            RawExactMethodContractKind::UnsafePrivateData,
            2,
            1,
            Some(1),
            "ID3D12Object::GetPrivateData may return an AddRef'd interface pointer set by SetPrivateDataInterface, so a generic Buffer result would lose ownership",
            "https://learn.microsoft.com/windows/win32/api/d3d12/nf-d3d12-id3d12object-getprivatedata",
        ),
        ("Windows.Win32.AI.MachineLearning.DirectML", "IDMLObject", "GetPrivateData") => (
            RawExactMethodContractKind::UnsafePrivateData,
            2,
            1,
            Some(1),
            "IDMLObject::GetPrivateData may return an AddRef'd interface pointer set by SetPrivateDataInterface, so a generic Buffer result would lose ownership",
            "https://learn.microsoft.com/windows/win32/api/directml/nf-directml-idmlobject-getprivatedata",
        ),
        _ => return None,
    };
    Some(RawExactMethodContract {
        kind,
        declaring_namespace: match interface {
            "IMFAttributes" => "Windows.Win32.Media.MediaFoundation",
            "IDXGIObject" => "Windows.Win32.Graphics.Dxgi",
            "ID3D10DeviceChild" | "ID3D10Device" => "Windows.Win32.Graphics.Direct3D10",
            "ID3D11DeviceChild" | "ID3D11Device" => "Windows.Win32.Graphics.Direct3D11",
            "ID3D12Object" => "Windows.Win32.Graphics.Direct3D12",
            "IDMLObject" => "Windows.Win32.AI.MachineLearning.DirectML",
            "IStream" | "IDataObject" => "Windows.Win32.System.Com",
            "IAudioClient" | "IAudioClient3" | "IMMDevice" => "Windows.Win32.Media.Audio",
            "IMDSPDeviceControl" | "IWMDMDeviceControl" => "Windows.Win32.Media.DeviceManager",
            "IOleCache" => "Windows.Win32.System.Ole",
            "IStorage" => "Windows.Win32.System.Com.StructuredStorage",
            "IContextMenu" => "Windows.Win32.UI.Shell",
            "IMalloc" => "Windows.Win32.System.Com",
            _ => unreachable!("matched exact method interface"),
        },
        declaring_interface: match interface {
            "IMFAttributes" => "IMFAttributes",
            "IDXGIObject" => "IDXGIObject",
            "ID3D10DeviceChild" => "ID3D10DeviceChild",
            "ID3D10Device" => "ID3D10Device",
            "ID3D11DeviceChild" => "ID3D11DeviceChild",
            "ID3D11Device" => "ID3D11Device",
            "ID3D12Object" => "ID3D12Object",
            "IDMLObject" => "IDMLObject",
            "IStream" => "IStream",
            "IStorage" => "IStorage",
            "IContextMenu" => "IContextMenu",
            "IMalloc" => "IMalloc",
            "IDataObject" => "IDataObject",
            "IAudioClient" => "IAudioClient",
            "IAudioClient3" => "IAudioClient3",
            "IMMDevice" => "IMMDevice",
            "IMDSPDeviceControl" => "IMDSPDeviceControl",
            "IWMDMDeviceControl" => "IWMDMDeviceControl",
            "IOleCache" => "IOleCache",
            _ => unreachable!("matched exact method interface"),
        },
        declaring_iid: match kind {
            RawExactMethodContractKind::RestrictedEndpointActivation => {
                "d666063f-1587-4e43-81f1-b948e807363f"
            }
            RawExactMethodContractKind::FixedCapacityBytes => {
                "2cd2d921-c447-44a7-a13c-4adabfc247e3"
            }
            RawExactMethodContractKind::UnsafePrivateData => match interface {
                "IDXGIObject" => "aec22fb8-76f3-4639-9be0-28eb43a67a2e",
                "ID3D10DeviceChild" => "9b7e4c00-342c-4106-a19f-4f2704f689f0",
                "ID3D10Device" => "9b7e4c0f-342c-4106-a19f-4f2704f689f0",
                "ID3D11DeviceChild" => "1841e5c8-16b0-489b-bcc8-44cfb0d5deae",
                "ID3D11Device" => "db6f6ddb-ac77-4e88-8253-819df9bbf140",
                "ID3D12Object" => "c4fec28f-7966-4e95-9f94-f431cb56c3b8",
                "IDMLObject" => "c8263aac-9e0c-4a2d-9b8e-007521a3317c",
                _ => unreachable!("matched exact private-data interface"),
            },
            RawExactMethodContractKind::StatStg => match interface {
                "IStream" => "0000000c-0000-0000-c000-000000000046",
                "IStorage" => "0000000b-0000-0000-c000-000000000046",
                _ => unreachable!("matched exact STATSTG interface"),
            },
            RawExactMethodContractKind::Malloc => "00000002-0000-0000-c000-000000000046",
            RawExactMethodContractKind::FlagSelectedString => {
                "000214e4-0000-0000-c000-000000000046"
            }
            RawExactMethodContractKind::AudioFormatOwnedOutput
            | RawExactMethodContractKind::AudioFormatSupport
                if interface == "IAudioClient" =>
            {
                "1cb9ad4c-dbfa-4c32-b178-c2f568a703b2"
            }
            RawExactMethodContractKind::AudioFormatOwnedOutput => {
                "7ed4ee07-8e67-4cd4-8c1a-2b7a5987ad42"
            }
            RawExactMethodContractKind::AudioFormatSupport => {
                unreachable!("audio format support belongs to IAudioClient")
            }
            RawExactMethodContractKind::NullableAudioFormatInput => match interface {
                "IMDSPDeviceControl" => "1dcb3a14-33ed-11d3-8470-00c04f79dbc0",
                "IWMDMDeviceControl" => "1dcb3a04-33ed-11d3-8470-00c04f79dbc0",
                _ => unreachable!("matched exact nullable audio input"),
            },
            RawExactMethodContractKind::BorrowedStgMediumInput => match interface {
                "IDataObject" => "0000010e-0000-0000-c000-000000000046",
                "IOleCache" => "0000011e-0000-0000-c000-000000000046",
                _ => unreachable!("matched exact borrowed STGMEDIUM input"),
            },
            RawExactMethodContractKind::PreservedStgMediumInOut
            | RawExactMethodContractKind::CanonicalFormatEtc => {
                "0000010e-0000-0000-c000-000000000046"
            }
        },
        method_name: match kind {
            RawExactMethodContractKind::RestrictedEndpointActivation => "Activate",
            RawExactMethodContractKind::FixedCapacityBytes => "GetBlob",
            RawExactMethodContractKind::UnsafePrivateData => "GetPrivateData",
            RawExactMethodContractKind::StatStg => "Stat",
            RawExactMethodContractKind::Malloc => match method {
                "Alloc" => "Alloc",
                "Realloc" => "Realloc",
                "Free" => "Free",
                "GetSize" => "GetSize",
                "DidAlloc" => "DidAlloc",
                "HeapMinimize" => "HeapMinimize",
                _ => unreachable!("matched exact IMalloc method"),
            },
            RawExactMethodContractKind::FlagSelectedString => "GetCommandString",
            RawExactMethodContractKind::AudioFormatOwnedOutput => match method {
                "GetMixFormat" => "GetMixFormat",
                "GetCurrentSharedModeEnginePeriod" => "GetCurrentSharedModeEnginePeriod",
                _ => unreachable!("matched exact audio format output"),
            },
            RawExactMethodContractKind::AudioFormatSupport => "IsFormatSupported",
            RawExactMethodContractKind::NullableAudioFormatInput => "Record",
            RawExactMethodContractKind::BorrowedStgMediumInput => "SetData",
            RawExactMethodContractKind::PreservedStgMediumInOut => "GetDataHere",
            RawExactMethodContractKind::CanonicalFormatEtc => "GetCanonicalFormatEtc",
        },
        vtable_index: match (interface, method) {
            ("IMMDevice", "Activate") => 3,
            ("IMFAttributes", "GetBlob") => 15,
            ("IDXGIObject", "GetPrivateData") => 5,
            ("ID3D10DeviceChild", "GetPrivateData") => 4,
            ("ID3D10Device", "GetPrivateData") => 66,
            ("ID3D11DeviceChild", "GetPrivateData") => 4,
            ("ID3D11Device", "GetPrivateData") => 34,
            ("ID3D12Object", "GetPrivateData") | ("IDMLObject", "GetPrivateData") => 3,
            ("IStream", "Stat") => 12,
            ("IStorage", "Stat") => 17,
            ("IContextMenu", "GetCommandString") => 5,
            ("IMalloc", "Alloc") => 3,
            ("IMalloc", "Realloc") => 4,
            ("IMalloc", "Free") => 5,
            ("IMalloc", "GetSize") => 6,
            ("IMalloc", "DidAlloc") => 7,
            ("IMalloc", "HeapMinimize") => 8,
            ("IAudioClient", "IsFormatSupported") => 7,
            ("IAudioClient", "GetMixFormat") => 8,
            ("IAudioClient3", "GetCurrentSharedModeEnginePeriod") => 19,
            ("IMDSPDeviceControl" | "IWMDMDeviceControl", "Record") => 6,
            ("IDataObject" | "IOleCache", "SetData") => 7,
            ("IDataObject", "GetDataHere") => 4,
            ("IDataObject", "GetCanonicalFormatEtc") => 6,
            _ => unreachable!("matched exact method identity"),
        },
        buffer_param_index: buffer,
        capacity_param_index: capacity,
        actual_length_param_index: actual,
        discriminator_param_index: match kind {
            RawExactMethodContractKind::FlagSelectedString => Some(1),
            RawExactMethodContractKind::AudioFormatSupport => Some(0),
            _ => None,
        },
        reserved_null_param_index: (kind == RawExactMethodContractKind::FlagSelectedString)
            .then_some(2),
        ownership_transfer_param_index: (kind
            == RawExactMethodContractKind::BorrowedStgMediumInput)
            .then_some(2),
        source_fingerprint: match (interface, method) {
            ("IMMDevice", "Activate") => {
                Some("5025E3C25B95D89F92271233B0761D56DF1041F985D6C1D0BAFE0FC4DEDD26E3")
            }
            ("IMDSPDeviceControl", "Record") => {
                Some("346C3A5C69100EF034C6B1773533C7B9AB74C66F05581FF8D1D02370C9506F52")
            }
            ("IWMDMDeviceControl", "Record") => {
                Some("68EB1BDA9994CE96C21642D9D336EBBF7BC38DD14C04E799A9091025D0D55871")
            }
            ("IDataObject", "GetDataHere") => {
                Some("65165D814B216835E273E9342B4CBEC2A4F6F1A68477F3F07036C2479BDADBFF")
            }
            ("IDataObject", "SetData") => {
                Some("7AF093CB4139DC99AFD713365806F4914690BBCE84928887BAECD35E97B823B1")
            }
            ("IAudioClient", "IsFormatSupported") => {
                Some("8C96A1A91E80657C730E2729DEBC3B708E7B94CC8CF9BAF2F3FD0348237CB186")
            }
            ("IAudioClient", "GetMixFormat") => {
                Some("2B32209119D444096A58A1E60C27D3056FACCDC9CD36A3411FBA3CA993537EC4")
            }
            ("IAudioClient3", "GetCurrentSharedModeEnginePeriod") => {
                Some("5566DB7A948DDA6FD355EFC15B60BB90F5A932891255E32143C6554DFF920CAF")
            }
            ("IOleCache", "SetData") => {
                Some("AACEA7AC7F8360EE26C559E2EC69F254DF944977174AB767769B40AF899D5573")
            }
            ("IDataObject", "GetCanonicalFormatEtc") => {
                Some("CD6292C4AFD80B76A7C3BA8122D4D98DA02105748829B7F63543A045AE92DDEA")
            }
            _ => None,
        },
        citation,
        reason,
    })
}

fn raw_imf_get_blob_metadata_shape(raw: &RawComMethod) -> bool {
    raw.params.len() == 4
        && raw.metadata_name == "GetBlob"
        && raw.params[0].name == "guidKey"
        && raw_refguid(&raw.params[0])
        && raw.params[1].name == "pBuf"
        && raw_mutable_pointer(
            &raw.params[1],
            RawNativeType::U8,
            RawParamDirection::Out,
            false,
        )
        && raw.params[1].native_array.as_ref().is_some_and(|relation| {
            relation.count_param_index == Some(2)
                && relation.actual_length_param_index.is_none()
                && relation.unit == RawCountUnit::Elements
                && !relation.two_call
                && !relation.projected_capacity
        })
        && raw.params[2].name == "cbBufSize"
        && raw_u32_scalar(&raw.params[2], RawParamDirection::In, false)
        && raw.params[3].name == "pcbBlobSize"
        && raw_mutable_pointer(
            &raw.params[3],
            RawNativeType::U32,
            RawParamDirection::InOut,
            true,
        )
        && raw_hresult(&raw.return_type)
        && raw.semantic_hresult.is_none()
        && raw.enumerator_next.is_none()
}

fn raw_private_data_shape(raw: &RawComMethod, buffer_optional: bool) -> bool {
    raw.params.len() == 3
        && raw.metadata_name == "GetPrivateData"
        && raw_refguid(&raw.params[0])
        && raw_mutable_pointer(
            &raw.params[1],
            RawNativeType::U32,
            RawParamDirection::InOut,
            false,
        )
        && raw_mutable_pointer(
            &raw.params[2],
            RawNativeType::Void,
            RawParamDirection::Out,
            buffer_optional,
        )
        && raw.params.iter().all(|param| param.native_array.is_none())
        && raw_hresult(&raw.return_type)
        && raw.semantic_hresult.is_none()
        && raw.enumerator_next.is_none()
}

fn raw_refguid(param: &RawComParam) -> bool {
    param.direction == RawParamDirection::In
        && !param.optional
        && param.const_attribute
        && param.typ.pointer_depth == 1
        && param.typ.constness == RawConstness::Mutable
        && matches!(
            &param.typ.native_type,
            RawNativeType::Named {
                namespace,
                name,
                ..
            } if namespace == "System" && name == "Guid"
        )
        && param.free_with.is_none()
}

fn raw_mutable_pointer(
    param: &RawComParam,
    native_type: RawNativeType,
    direction: RawParamDirection,
    optional: bool,
) -> bool {
    param.direction == direction
        && param.optional == optional
        && !param.const_attribute
        && param.typ.pointer_depth == 1
        && param.typ.constness == RawConstness::Mutable
        && std::mem::discriminant(&param.typ.native_type) == std::mem::discriminant(&native_type)
        && param.free_with.is_none()
}

fn raw_u32_scalar(param: &RawComParam, direction: RawParamDirection, optional: bool) -> bool {
    param.direction == direction
        && param.optional == optional
        && !param.const_attribute
        && param.typ.pointer_depth == 0
        && matches!(param.typ.native_type, RawNativeType::U32)
        && param.free_with.is_none()
}

fn raw_hresult(typ: &RawComType) -> bool {
    typ.pointer_depth == 0
        && matches!(
            &typ.native_type,
            RawNativeType::Named {
                namespace,
                name,
                ..
            } if namespace == "Windows.Win32.Foundation" && name == "HRESULT"
        )
        && typ
            .underlying
            .as_deref()
            .is_some_and(|underlying| matches!(underlying.native_type, RawNativeType::I32))
}

pub(crate) fn validate_required_exact_contract_presence(raw: &RawComMethod) -> Result<(), String> {
    for entry in adapters::parameter_direction::entries() {
        if entry.direction == crate::contract_registry::OutputDirection::InOut
            && ((raw.declaring_namespace == entry.declaring_namespace
                && raw.declaring_interface == entry.declaring_interface)
                || raw.declaring_iid.eq_ignore_ascii_case(entry.declaring_iid))
            && (raw.metadata_name == entry.method_name || raw.vtable_index == entry.vtable_index)
            && (raw_method_fingerprint(raw) != entry.source_fingerprint
                || !raw.exact_parameter_direction_contracts.iter().any(|contract| {
                    contract.parameter_index == entry.parameter_index
                        && contract.source_fingerprint == entry.source_fingerprint
                        && matches!(&contract.evidence, RawEvidence::ExactRegistry { entry_id, .. } if entry_id == &entry.entry_id())
                }))
        {
            return Err(format!("{}.{} requires exact contract evidence for its mutable GUID", raw.declaring_interface, raw.metadata_name));
        }
    }
    let required = registered_exact_method_contract(
        &raw.declaring_namespace,
        &raw.declaring_interface,
        &raw.metadata_name,
    )
    .is_some_and(|contract| {
        matches!(
            contract.kind,
            RawExactMethodContractKind::BorrowedStgMediumInput
                | RawExactMethodContractKind::PreservedStgMediumInOut
                | RawExactMethodContractKind::CanonicalFormatEtc
                | RawExactMethodContractKind::NullableAudioFormatInput
                | RawExactMethodContractKind::RestrictedEndpointActivation
        )
    });
    if required && raw.exact_contract.is_none() {
        return Err(format!(
            "{}.{} requires exact contract evidence for its input/output semantics",
            raw.declaring_interface, raw.metadata_name
        ));
    }
    Ok(())
}

pub(crate) fn validate_exact_method_contract(
    current_namespace: &str,
    current_interface: &str,
    current_iid: &str,
    raw: &RawComMethod,
    contract: &RawExactMethodContract,
) -> Result<(), String> {
    let expected = known_exact_method_contract(
        contract.declaring_namespace,
        contract.declaring_interface,
        contract.declaring_iid,
        contract.method_name,
        contract.vtable_index,
    )
    .ok_or_else(|| "exact method contract is not registered".to_string())?;
    if &expected != contract {
        return Err("exact method contract evidence does not match the registry".into());
    }
    if let Some(expected_fingerprint) = contract.source_fingerprint {
        let mut source = raw.clone();
        source.exact_contract = None;
        let actual_fingerprint = raw_method_fingerprint(&source);
        if actual_fingerprint != expected_fingerprint {
            return Err(format!(
                "{}.{} source fingerprint changed: expected {}, found {}",
                contract.declaring_interface,
                contract.method_name,
                expected_fingerprint,
                actual_fingerprint
            ));
        }
    }
    if raw.declaring_namespace != contract.declaring_namespace
        || raw.declaring_interface != contract.declaring_interface
        || !raw
            .declaring_iid
            .eq_ignore_ascii_case(contract.declaring_iid)
    {
        return Err(format!(
            "{}.{} declaring interface identity no longer matches exact contract evidence",
            contract.declaring_interface, contract.method_name
        ));
    }
    if current_namespace == contract.declaring_namespace
        && current_interface == contract.declaring_interface
        && !current_iid.eq_ignore_ascii_case(contract.declaring_iid)
    {
        return Err(format!(
            "{}.{} IID no longer matches exact contract evidence",
            contract.declaring_namespace, contract.declaring_interface
        ));
    }
    if raw.metadata_name != contract.method_name
        || raw.projected_name != contract.method_name
        || raw.vtable_index != contract.vtable_index
    {
        return Err(format!(
            "{}.{} method identity or slot no longer matches exact contract evidence",
            contract.declaring_interface, contract.method_name
        ));
    }
    let valid_shape = match contract.kind {
        RawExactMethodContractKind::RestrictedEndpointActivation => {
            raw_method_shape(raw)
                == "Activate@3(iid:in:required:constattr:System.Guid[Unknown]/ptr1/Mutable,dwClsCtx:in:required:noconstattr:Windows.Win32.System.Com.CLSCTX[Enum]/ptr0/Unspecified/underlying=u32/ptr0/Unspecified,pActivationParams:in:optional:noconstattr:Windows.Win32.System.Com.StructuredStorage.PROPVARIANT[Struct]/ptr1/Mutable,ppInterface:out:required:noconstattr:void/ptr2/Mutable)->Windows.Win32.Foundation.HRESULT[Struct]/ptr0/Unspecified/underlying=i32/ptr0/Unspecified:plain_hresult:not_enumerator_next"
        }
        RawExactMethodContractKind::FixedCapacityBytes => {
            raw.params.len() == 4
                && raw.params[0].name == "guidKey"
                && raw_refguid(&raw.params[0])
                && raw.params[1].name == "pBuf"
                && raw_mutable_pointer(
                    &raw.params[1],
                    RawNativeType::U8,
                    RawParamDirection::Out,
                    false,
                )
                && raw.params[1].native_array.as_ref().is_some_and(|relation| {
                    relation.count_param_index == Some(contract.capacity_param_index)
                        && relation.actual_length_param_index == contract.actual_length_param_index
                        && relation.unit == RawCountUnit::Bytes
                        && !relation.two_call
                        && relation.projected_capacity
                        && relation.constness == Some(RawConstness::Mutable)
                        && relation.evidence.iter().any(|evidence| {
                            matches!(
                                evidence,
                                RawEvidence::ExactRegistry {
                                    reason,
                                    citation,
                                    ..
                                } if reason == contract.reason && citation == contract.citation
                            )
                        })
                })
                && raw.params[2].name == "cbBufSize"
                && raw_u32_scalar(&raw.params[2], RawParamDirection::In, false)
                && raw.params[3].name == "pcbBlobSize"
                && raw_mutable_pointer(
                    &raw.params[3],
                    RawNativeType::U32,
                    RawParamDirection::Out,
                    true,
                )
                && raw_hresult(&raw.return_type)
        }
        RawExactMethodContractKind::UnsafePrivateData => {
            let optional = contract.declaring_interface != "IDXGIObject";
            raw_private_data_shape(raw, optional)
        }
        RawExactMethodContractKind::StatStg => {
            raw_method_shape(raw)
                == format!(
                    "Stat@{}(pstatstg:out:required:noconstattr:Windows.Win32.System.Com.STATSTG[Struct]/ptr1/Mutable,grfStatFlag:in:required:noconstattr:u32/ptr0/Unspecified)->Windows.Win32.Foundation.HRESULT[Struct]/ptr0/Unspecified/underlying=i32/ptr0/Unspecified:plain_hresult:not_enumerator_next",
                    contract.vtable_index
                )
        }
        RawExactMethodContractKind::Malloc => {
            let expected = match contract.method_name {
                "Alloc" => {
                    "Alloc@3(cb:in:required:noconstattr:usize/ptr0/Unspecified)->void/ptr1/Mutable:plain_hresult:not_enumerator_next"
                }
                "Realloc" => {
                    "Realloc@4(pv:in:optional:noconstattr:void/ptr1/Mutable,cb:in:required:noconstattr:usize/ptr0/Unspecified)->void/ptr1/Mutable:plain_hresult:not_enumerator_next"
                }
                "Free" => {
                    "Free@5(pv:in:optional:noconstattr:void/ptr1/Mutable)->void/ptr0/Unspecified:plain_hresult:not_enumerator_next"
                }
                "GetSize" => {
                    "GetSize@6(pv:in:optional:noconstattr:void/ptr1/Mutable)->usize/ptr0/Unspecified:plain_hresult:not_enumerator_next"
                }
                "DidAlloc" => {
                    "DidAlloc@7(pv:in:optional:noconstattr:void/ptr1/Mutable)->i32/ptr0/Unspecified:plain_hresult:not_enumerator_next"
                }
                "HeapMinimize" => {
                    "HeapMinimize@8()->void/ptr0/Unspecified:plain_hresult:not_enumerator_next"
                }
                _ => return Err("unknown exact IMalloc method contract".into()),
            };
            raw_method_shape(raw) == expected
        }
        RawExactMethodContractKind::FlagSelectedString => {
            let buffer = contract.buffer_param_index;
            let capacity = contract.capacity_param_index;
            let discriminator = contract.discriminator_param_index;
            let reserved = contract.reserved_null_param_index;
            raw.params.len() == 5
                && discriminator == Some(1)
                && reserved == Some(2)
                && raw.params[0].name == "idCmd"
                && raw.params[0].direction == RawParamDirection::In
                && raw.params[1].name == "uType"
                && raw_u32_scalar(&raw.params[1], RawParamDirection::In, false)
                && raw.params[2].name == "pReserved"
                && raw.params[2].direction == RawParamDirection::In
                && raw.params[2].optional
                && raw.params[2].typ.pointer_depth == 1
                && raw.params[buffer].name == "pszName"
                && raw.params[buffer].direction == RawParamDirection::Out
                && raw.params[buffer]
                    .native_array
                    .as_ref()
                    .is_some_and(|relation| {
                        relation.count_param_index == Some(capacity)
                            && relation.unit == RawCountUnit::Elements
                            && !relation.projected_capacity
                            && relation.constness == Some(RawConstness::Mutable)
                    })
                && raw.params[capacity].name == "cchMax"
                && raw_u32_scalar(&raw.params[capacity], RawParamDirection::In, false)
                && raw_hresult(&raw.return_type)
        }
        RawExactMethodContractKind::BorrowedStgMediumInput => {
            raw.params.len() == 3
                && raw.params[0].name == "pformatetc"
                && raw.params[0].direction == RawParamDirection::In
                && !raw.params[0].optional
                && raw.params[0].typ.pointer_depth == 1
                && matches!(
                    &raw.params[0].typ.native_type,
                    RawNativeType::Named {
                        namespace,
                        name,
                        kind: RawNamedKind::Struct,
                        ..
                    } if namespace == "Windows.Win32.System.Com" && name == "FORMATETC"
                )
                && raw.params[1].name == "pmedium"
                && raw.params[1].direction == RawParamDirection::In
                && !raw.params[1].optional
                && raw.params[1].typ.pointer_depth == 1
                && matches!(
                    &raw.params[1].typ.native_type,
                    RawNativeType::Named {
                        namespace,
                        name,
                        kind: RawNamedKind::Struct,
                        ..
                    } if namespace == "Windows.Win32.System.Com" && name == "STGMEDIUM"
                )
                && raw.params[2].name == "fRelease"
                && raw.params[2].direction == RawParamDirection::In
                && !raw.params[2].optional
                && raw.params[2].typ.pointer_depth == 0
                && matches!(
                    &raw.params[2].typ.native_type,
                    RawNativeType::Named {
                        namespace,
                        name,
                        ..
                    } if namespace == "Windows.Win32.Foundation" && name == "BOOL"
                )
                && raw.params[2]
                    .typ
                    .underlying
                    .as_deref()
                    .is_some_and(|underlying| {
                        underlying.pointer_depth == 0
                            && matches!(underlying.native_type, RawNativeType::I32)
                    })
                && raw_hresult(&raw.return_type)
        }
        RawExactMethodContractKind::NullableAudioFormatInput => {
            raw_method_shape(raw)
                == "Record@6(pFormat:in:required:noconstattr:Windows.Win32.Media.Audio.WAVEFORMATEX[Struct]/ptr1/Mutable)->Windows.Win32.Foundation.HRESULT[Struct]/ptr0/Unspecified/underlying=i32/ptr0/Unspecified:plain_hresult:not_enumerator_next"
        }
        RawExactMethodContractKind::AudioFormatOwnedOutput => {
            if contract.method_name == "GetMixFormat" {
                raw_method_shape(raw)
                    == "GetMixFormat@8(ppDeviceFormat:out:required:noconstattr:Windows.Win32.Media.Audio.WAVEFORMATEX[Struct]/ptr2/Mutable)->Windows.Win32.Foundation.HRESULT[Struct]/ptr0/Unspecified/underlying=i32/ptr0/Unspecified:plain_hresult:not_enumerator_next"
            } else {
                raw_method_shape(raw)
                    == "GetCurrentSharedModeEnginePeriod@19(ppFormat:out:required:noconstattr:Windows.Win32.Media.Audio.WAVEFORMATEX[Struct]/ptr2/Mutable,pCurrentPeriodInFrames:out:required:noconstattr:u32/ptr1/Mutable)->Windows.Win32.Foundation.HRESULT[Struct]/ptr0/Unspecified/underlying=i32/ptr0/Unspecified:plain_hresult:not_enumerator_next"
            }
        }
        RawExactMethodContractKind::AudioFormatSupport => {
            raw_method_shape(raw)
                == "IsFormatSupported@7(ShareMode:in:required:noconstattr:Windows.Win32.Media.Audio.AUDCLNT_SHAREMODE[Enum]/ptr0/Unspecified/underlying=i32/ptr0/Unspecified,pFormat:in:required:constattr:Windows.Win32.Media.Audio.WAVEFORMATEX[Struct]/ptr1/Mutable,ppClosestMatch:out:optional:noconstattr:Windows.Win32.Media.Audio.WAVEFORMATEX[Struct]/ptr2/Mutable)->Windows.Win32.Foundation.HRESULT[Struct]/ptr0/Unspecified/underlying=i32/ptr0/Unspecified:semantic_hresult:not_enumerator_next"
        }
        RawExactMethodContractKind::PreservedStgMediumInOut => {
            raw_method_shape(raw)
                == "GetDataHere@4(pformatetc:in:required:noconstattr:Windows.Win32.System.Com.FORMATETC[Struct]/ptr1/Mutable,pmedium:inout:required:noconstattr:Windows.Win32.System.Com.STGMEDIUM[Struct]/ptr1/Mutable)->Windows.Win32.Foundation.HRESULT[Struct]/ptr0/Unspecified/underlying=i32/ptr0/Unspecified:plain_hresult:not_enumerator_next"
        }
        RawExactMethodContractKind::CanonicalFormatEtc => {
            raw_method_shape(raw)
                == "GetCanonicalFormatEtc@6(pformatectIn:in:required:noconstattr:Windows.Win32.System.Com.FORMATETC[Struct]/ptr1/Mutable,pformatetcOut:out:required:noconstattr:Windows.Win32.System.Com.FORMATETC[Struct]/ptr1/Mutable)->Windows.Win32.Foundation.HRESULT[Struct]/ptr0/Unspecified/underlying=i32/ptr0/Unspecified:semantic_hresult:not_enumerator_next"
        }
    };
    let indices_valid = match contract.kind {
        RawExactMethodContractKind::RestrictedEndpointActivation => {
            contract.buffer_param_index == 3
                && contract.capacity_param_index == 0
                && contract.actual_length_param_index.is_none()
                && contract.discriminator_param_index.is_none()
                && contract.reserved_null_param_index.is_none()
                && contract.ownership_transfer_param_index.is_none()
        }
        RawExactMethodContractKind::FixedCapacityBytes
        | RawExactMethodContractKind::UnsafePrivateData
        | RawExactMethodContractKind::StatStg => {
            contract.buffer_param_index < raw.params.len()
                && contract.capacity_param_index < raw.params.len()
                && contract
                    .actual_length_param_index
                    .is_none_or(|index| index < raw.params.len())
        }
        RawExactMethodContractKind::FlagSelectedString => {
            contract.buffer_param_index < raw.params.len()
                && contract.capacity_param_index < raw.params.len()
                && contract
                    .discriminator_param_index
                    .is_some_and(|index| index < raw.params.len())
                && contract
                    .reserved_null_param_index
                    .is_some_and(|index| index < raw.params.len())
        }
        RawExactMethodContractKind::Malloc => true,
        RawExactMethodContractKind::BorrowedStgMediumInput => {
            contract.buffer_param_index == 1
                && contract.ownership_transfer_param_index == Some(2)
                && contract.actual_length_param_index.is_none()
                && contract.discriminator_param_index.is_none()
                && contract.reserved_null_param_index.is_none()
        }
        RawExactMethodContractKind::NullableAudioFormatInput => {
            contract.buffer_param_index == 0
                && contract.capacity_param_index == 0
                && contract.actual_length_param_index.is_none()
                && contract.discriminator_param_index.is_none()
                && contract.reserved_null_param_index.is_none()
                && contract.ownership_transfer_param_index.is_none()
        }
        RawExactMethodContractKind::AudioFormatOwnedOutput => {
            contract.buffer_param_index == 0
                && contract.discriminator_param_index.is_none()
                && contract.ownership_transfer_param_index.is_none()
        }
        RawExactMethodContractKind::AudioFormatSupport => {
            contract.buffer_param_index == 2
                && contract.discriminator_param_index == Some(0)
                && contract.ownership_transfer_param_index.is_none()
        }
        RawExactMethodContractKind::PreservedStgMediumInOut
        | RawExactMethodContractKind::CanonicalFormatEtc => {
            contract.buffer_param_index == 1
                && contract.ownership_transfer_param_index.is_none()
                && contract.actual_length_param_index.is_none()
                && contract.discriminator_param_index.is_none()
                && contract.reserved_null_param_index.is_none()
        }
    };
    if !valid_shape
        || (raw.semantic_hresult.is_some()
            && !matches!(
                contract.kind,
                RawExactMethodContractKind::AudioFormatSupport
                    | RawExactMethodContractKind::CanonicalFormatEtc
            ))
        || raw.enumerator_next.is_some()
        || !indices_valid
    {
        return Err(format!(
            "{}.{} signature no longer matches exact contract evidence",
            contract.declaring_interface, contract.method_name
        ));
    }
    Ok(())
}

fn known_array_contract_override(
    interface_namespace: &str,
    interface_name: &str,
    interface_iid: &str,
    method_name: &str,
    vtable_index: usize,
    param_index: usize,
    param_name: &str,
    metadata: Option<RawArrayRelation>,
) -> Option<RawArrayRelation> {
    if metadata.is_none()
        && method_name == "Next"
        && let Some(contract) = adapters::enumerator::exact_contract(
            interface_namespace,
            interface_name,
            interface_iid,
            vtable_index,
        )
        && contract.capacity_index == 0
        && param_index == 1
    {
        return Some(RawArrayRelation {
            count_param_index: Some(0),
            count_const: None,
            actual_length_param_index: None,
            unit: RawCountUnit::Elements,
            two_call: false,
            projected_capacity: false,
            constness: None,
            evidence: vec![enumerator_contract_evidence(
                contract,
                ENUMERATOR_ARRAY_REASON,
            )],
        });
    }
    let exact = match (
        interface_namespace,
        interface_name,
        method_name,
        param_index,
    ) {
        ("Windows.Win32.System.Com", "ISequentialStream", "Read", 0) => Some((
            1,
            Some(2),
            RawCountUnit::Bytes,
            false,
            RawConstness::Mutable,
            "ISequentialStream::Read documents pv as a cb-byte output buffer and pcbRead as the actual byte count",
            "https://learn.microsoft.com/windows/win32/api/objidl/nf-objidl-isequentialstream-read",
            false,
        )),
        ("Windows.Win32.System.Com", "ISequentialStream", "Write", 0) => Some((
            1,
            Some(2),
            RawCountUnit::Bytes,
            false,
            RawConstness::Const,
            "ISequentialStream::Write documents pv as a cb-byte const input buffer and pcbWritten as the actual byte count",
            "https://learn.microsoft.com/windows/win32/api/objidl/nf-objidl-isequentialstream-write",
            false,
        )),
        ("Windows.Win32.System.Com", "ITypeInfo", "GetNames", 1) => Some((
            2,
            Some(3),
            RawCountUnit::Elements,
            false,
            RawConstness::Mutable,
            "ITypeInfo::GetNames documents rgBstrNames as cMaxNames caller-owned slots and pcNames as the actual initialized count",
            "https://learn.microsoft.com/windows/win32/api/oaidl/nf-oaidl-itypeinfo-getnames",
            true,
        )),
        ("Windows.Win32.Storage.Imapi", "IDiscRecorder", "Init", 0) => Some((
            1,
            None,
            RawCountUnit::Bytes,
            false,
            RawConstness::Const,
            "IDiscRecorder::Init documents pbyUniqueID as a nulIDSize-byte input buffer",
            "https://learn.microsoft.com/windows/win32/api/imapi/nf-imapi-idiscrecorder-init",
            true,
        )),
        ("Windows.Win32.Storage.Imapi", "IDiscRecorder", "GetRecorderGUID", 0) => Some((
            1,
            Some(2),
            RawCountUnit::Bytes,
            true,
            RawConstness::Mutable,
            "IDiscRecorder::GetRecorderGUID explicitly documents NULL/zero sizing followed by a caller-owned byte buffer",
            "https://learn.microsoft.com/windows/win32/api/imapi/nf-imapi-idiscrecorder-getrecorderguid",
            true,
        )),
        ("Windows.Win32.Storage.Packaging.Opc", "IOpcSignatureCustomObject", "GetXml", 0) => {
            Some((
                1,
                None,
                RawCountUnit::Bytes,
                false,
                RawConstness::Mutable,
                "IOpcSignatureCustomObject::GetXml documents a callee-allocated byte buffer and output byte count",
                "https://learn.microsoft.com/windows/win32/api/msopc/nf-msopc-iopcsignaturecustomobject-getxml",
                true,
            ))
        }
        _ => None,
    };
    let Some((count, actual, unit, two_call, constness, reason, citation, requires_metadata)) =
        exact
    else {
        return metadata;
    };
    if requires_metadata
        && !metadata
            .as_ref()
            .is_some_and(|relation| relation.count_param_index == Some(count))
    {
        return metadata;
    }
    let mut evidence = metadata
        .map(|relation| relation.evidence)
        .unwrap_or_default();
    let (family_id, contract_kind) = if interface_namespace == "Windows.Win32.System.Com"
        && interface_name == "ISequentialStream"
        && matches!(method_name, "Read" | "Write")
    {
        (
            crate::contract_registry::ExactFamilyId::SequentialStreamBuffer,
            crate::contract_registry::ContractKind::CountedBuffer,
        )
    } else if two_call {
        (
            crate::contract_registry::ExactFamilyId::BoundedTwoCall,
            crate::contract_registry::ContractKind::BoundedTwoCall,
        )
    } else {
        (
            crate::contract_registry::ExactFamilyId::CountedBuffer,
            crate::contract_registry::ContractKind::CountedBuffer,
        )
    };
    evidence.push(RawEvidence::exact_registry(
        crate::contract_registry::exact_parameter_entry_id(
            family_id,
            interface_namespace,
            interface_name,
            interface_iid,
            method_name,
            vtable_index,
            param_index,
            param_name,
        ),
        family_id,
        contract_kind,
        reason,
        citation,
    ));
    Some(RawArrayRelation {
        count_param_index: Some(count),
        count_const: None,
        actual_length_param_index: actual,
        unit,
        two_call,
        projected_capacity: false,
        constness: Some(constness),
        evidence,
    })
}

const ENUMERATOR_ARRAY_REASON: &str =
    "the exact registered IEnum*::Next contract defines rgelt as celt caller-owned element slots";

fn known_enumerator_next_override(
    interface_namespace: &str,
    interface_name: &str,
    interface_iid: &str,
    method_name: &str,
    vtable_index: usize,
    params: &[RawComParam],
    return_type: &RawComType,
) -> Option<RawEnumeratorNext> {
    let expected = adapters::enumerator::exact_contract(
        interface_namespace,
        interface_name,
        interface_iid,
        vtable_index,
    )?;
    let expected_fetched_optional = expected.fetched_optional;
    let expected_fetched_direction = match expected.fetched_direction {
        adapters::enumerator::EnumeratorDirection::Out => RawParamDirection::Out,
        adapters::enumerator::EnumeratorDirection::InOut => RawParamDirection::InOut,
    };
    let expected_values_direction = match expected.values_direction {
        adapters::enumerator::EnumeratorDirection::Out => RawParamDirection::Out,
        adapters::enumerator::EnumeratorDirection::InOut => RawParamDirection::InOut,
    };
    let exact_hresult = return_type.pointer_depth == 0
        && matches!(
            &return_type.native_type,
            RawNativeType::Named {
                namespace,
                name,
                ..
            } if namespace == "Windows.Win32.Foundation" && name == "HRESULT"
        )
        && matches!(
            return_type.underlying.as_deref(),
            Some(RawComType {
                native_type: RawNativeType::I32,
                pointer_depth: 0,
                ..
            })
        );
    let exact_count = |param: &RawComParam, direction, pointer_depth| {
        param.direction == direction
            && !param.const_attribute
            && param.typ.pointer_depth == pointer_depth
            && matches!(param.typ.native_type, RawNativeType::U32)
            && param.typ.underlying.is_none()
    };
    let offset = expected.capacity_index;
    let exact_element = params.get(offset + 1).is_some_and(|param| {
        let exact_known_type = match &param.typ.native_type {
            RawNativeType::Named {
                namespace,
                name,
                kind,
                iid,
                ..
            } => {
                namespace == expected.element_namespace
                    && name == expected.element_name
                    && matches!(
                        (expected.element_kind, kind),
                        (
                            adapters::enumerator::EnumeratorElementKind::Interface,
                            RawNamedKind::Interface
                        ) | (
                            adapters::enumerator::EnumeratorElementKind::Struct,
                            RawNamedKind::Struct
                        ) | (
                            adapters::enumerator::EnumeratorElementKind::Unknown,
                            RawNamedKind::Unknown
                        )
                    )
                    && match (expected.element_iid, iid.as_deref()) {
                        (Some(expected), Some(actual)) => actual.eq_ignore_ascii_case(expected),
                        (None, None) => true,
                        _ => false,
                    }
            }
            _ => false,
        };
        param.direction == expected_values_direction
            && !param.optional
            && !param.const_attribute
            && (param.free_with.is_none()
                || param.free_with.as_ref().is_some_and(|free_with| {
                    free_with.function == "SysFreeString"
                        && matches!(
                            &param.typ.native_type,
                            RawNativeType::Named { namespace, name, .. }
                                if namespace == "Windows.Win32.Foundation" && name == "BSTR"
                        )
                }))
            && (param.string_pointer_array.is_none()
                || (interface_namespace == "Windows.Win32.System.Com"
                    && interface_name == "IEnumString"))
            && param.typ.pointer_depth == 1
            && param.typ.constness == RawConstness::Mutable
            && exact_known_type
            && param.native_array.as_ref().is_some_and(|relation| {
                relation.count_param_index == Some(offset)
                && relation.actual_length_param_index.is_none()
                && relation.unit == RawCountUnit::Elements
                && !relation.two_call
                && relation.evidence.iter().any(|evidence| {
                    matches!(
                        evidence,
                        RawEvidence::MetadataAttribute("NativeArrayInfoAttribute")
                    ) || matches!(
                        evidence,
                        RawEvidence::ComStandard(
                            crate::contract_registry::ComStandardRule::GenericEnumeratorNext
                        ) if expected.uses_generic_standard()
                    ) || matches!(
                        evidence,
                        RawEvidence::ExactRegistry {
                            contract_kind: crate::contract_registry::ContractKind::EnumeratorNext,
                            reason,
                            citation,
                            ..
                        } if !expected.uses_generic_standard()
                                && reason == ENUMERATOR_ARRAY_REASON
                                && citation == expected.citation
                    )
                })
            })
    });
    let exact_shape = method_name == "Next"
        && params.len() == offset + 3
        && params
            .get(offset)
            .is_some_and(|param| exact_count(param, RawParamDirection::In, 0) && !param.optional)
        && exact_element
        && params.get(offset + 2).is_some_and(|param| {
            exact_count(param, expected_fetched_direction, 1)
                && param.optional == expected_fetched_optional
                && param.typ.constness == RawConstness::Mutable
                && param.native_array.is_none()
                && param.free_with.is_none()
        })
        && exact_hresult;
    exact_shape.then_some(RawEnumeratorNext {
        capacity_param_index: offset,
        values_param_index: offset + 1,
        fetched_param_index: offset + 2,
        fetched_optional_for_single: expected_fetched_optional,
        evidence: enumerator_contract_evidence(expected, expected.reason),
    })
}

fn enumerator_contract_evidence(
    contract: &adapters::enumerator::EnumeratorContract,
    reason: &str,
) -> RawEvidence {
    if contract.uses_generic_standard() {
        RawEvidence::ComStandard(crate::contract_registry::ComStandardRule::GenericEnumeratorNext)
    } else {
        RawEvidence::exact_registry(
            contract.entry_id(),
            contract.family_id(),
            contract.contract_kind(),
            reason,
            contract.citation,
        )
    }
}

fn is_registered_enumerator_interface(interface_namespace: &str, interface_name: &str) -> bool {
    adapters::enumerator::contract_for_declaration(interface_namespace, interface_name).is_some()
}

pub(crate) fn validate_attached_enumerator_evidence(raw: &RawComMethod) -> Result<(), String> {
    if raw.metadata_name != "Next" {
        return if raw.enumerator_next.is_none() {
            Ok(())
        } else {
            Err(format!(
                "{}.{} has EnumeratorNext evidence on a non-Next method",
                raw.declaring_interface, raw.metadata_name
            ))
        };
    }
    let registered =
        is_registered_enumerator_interface(&raw.declaring_namespace, &raw.declaring_interface);
    if raw.declaring_interface.starts_with("IEnum") && !registered {
        return Err(format!(
            "{}.Next requires an exact enumerator registry entry",
            raw.declaring_interface
        ));
    }
    if !registered {
        return if raw.enumerator_next.is_none() {
            Ok(())
        } else {
            Err(format!(
                "{}.Next has unregistered EnumeratorNext evidence",
                raw.declaring_interface
            ))
        };
    }
    let expected = known_enumerator_next_override(
        &raw.declaring_namespace,
        &raw.declaring_interface,
        &raw.declaring_iid,
        &raw.metadata_name,
        raw.vtable_index,
        &raw.params,
        &raw.return_type,
    )
    .ok_or_else(|| {
        format!(
            "{}.Next signature no longer matches exact enumerator evidence (EnumeratorNext)",
            raw.declaring_interface
        )
    })?;
    if raw.enumerator_next.as_ref() != Some(&expected) {
        return Err(format!(
            "{}.Next EnumeratorNext evidence no longer matches the registry",
            raw.declaring_interface
        ));
    }
    Ok(())
}

pub(crate) fn validate_migrated_source_shape(raw: &RawComMethod) -> Result<(), String> {
    let caller_array_slot = match raw.declaring_interface.as_str() {
        "ID2D1GradientStopCollection" => {
            raw.vtable_index == 5 || raw.metadata_name == "GetGradientStops"
        }
        "ID2D1GradientStopCollection1" => {
            raw.vtable_index == 8 || raw.metadata_name == "GetGradientStops1"
        }
        "ID2D1SvgPointCollection" => raw.vtable_index == 8 || raw.metadata_name == "GetPoints",
        "ID2D1SvgStrokeDashArray" => {
            matches!(raw.vtable_index, 9 | 10) || raw.metadata_name == "GetDashes"
        }
        "IWICPalette" => raw.vtable_index == 9 || raw.metadata_name == "GetColors",
        _ => false,
    };
    if caller_array_slot && caller_array_contract(raw).is_none() {
        return Err(format!(
            "{}.{} requires exact caller-array evidence",
            raw.declaring_interface, raw.metadata_name
        ));
    }
    if (raw
        .declaring_iid
        .eq_ignore_ascii_case("1666fca1-9363-11d0-835c-00aa003ccabd")
        || (raw.declaring_namespace == "Windows.Win32.Devices.Tapi"
            && raw.declaring_interface == "IEnumAddress"))
        && (raw.vtable_index == 5 || raw.metadata_name == "Skip")
    {
        let mut source = raw.clone();
        let evidence = source.semantic_hresult.take();
        if evidence.is_none() || address_skip_evidence(&source) != evidence {
            return Err("IEnumAddress.Skip requires exact success HRESULT evidence".into());
        }
    }
    let enumerator = adapters::enumerator::contract_for_declaration(
        &raw.declaring_namespace,
        &raw.declaring_interface,
    )
    .filter(|entry| raw.metadata_name == "Next" || raw.vtable_index == entry.next_vtable_index);
    let selector = if let Some(entry) = enumerator {
        validate_attached_enumerator_evidence(raw)?;
        entry.selector
    } else if let Some(evidence) = adapters::borrowed_handle::borrowed_hwnd_evidence_for_declaration(
        &raw.declaring_namespace,
        &raw.declaring_interface,
        &raw.metadata_name,
        raw.vtable_index,
    ) {
        validate_borrowed_hwnd_output_evidence(raw)?;
        evidence.selector
    } else {
        return Ok(());
    };
    if raw.declaring_namespace != selector.interface.namespace
        || raw.declaring_interface != selector.interface.name
        || !raw
            .declaring_iid
            .eq_ignore_ascii_case(&selector.interface.iid)
        || !raw
            .declaring_iid
            .eq_ignore_ascii_case(&selector.declaring_iid)
        || raw.metadata_name != selector.method
        || raw.vtable_index != selector.absolute_slot
        || !raw_parameters_match_selector(raw, selector)
        || raw_method_shape(raw) != selector.raw_method_shape()
    {
        return Err(format!(
            "{}.{} signature no longer matches exact contract evidence (registry source shape)",
            raw.declaring_interface, raw.metadata_name
        ));
    }
    Ok(())
}

fn known_free_with_override(
    interface_namespace: &str,
    interface_name: &str,
    interface_iid: &str,
    method_name: &str,
    vtable_index: usize,
    parameter_index: usize,
    parameter_name: &str,
    typ: &windows_metadata::Type,
    direction: &ParamDirection,
) -> Option<RawFreeWith> {
    let (windows_metadata::Type::PtrMut(inner, depth)
    | windows_metadata::Type::PtrConst(inner, depth)) = typ
    else {
        return None;
    };
    if !matches!(
        direction,
        ParamDirection::Out | ParamDirection::InOut | ParamDirection::UnsupportedNativeArray { .. }
    ) {
        return None;
    }

    if *depth == 1
        && matches!(
            inner.as_ref(),
            windows_metadata::Type::Name(name)
                if name.namespace == "Windows.Win32.Foundation" && name.name == "BSTR"
        )
    {
        return Some(RawFreeWith {
            function: "SysFreeString".into(),
            evidence: RawEvidence::ComStandard(if matches!(direction, ParamDirection::InOut) {
                crate::contract_registry::ComStandardRule::BstrReplacement
            } else {
                crate::contract_registry::ComStandardRule::BstrOutputOwnershipCleanup
            }),
        });
    }
    let is_known_cotaskmem_wide_string = matches!(
        (interface_namespace, interface_name, method_name),
        ("Windows.Win32.UI.Shell", "IShellItem", "GetDisplayName")
            | ("Windows.Win32.UI.Shell", "IFileDialog", "GetFileName")
            | ("Windows.Win32.System.Com", "IPersistFile", "GetCurFile")
    );
    if *depth == 1
        && is_known_cotaskmem_wide_string
        && matches!(
            inner.as_ref(),
            windows_metadata::Type::Name(name)
                if name.namespace == "Windows.Win32.Foundation" && name.name == "PWSTR"
        )
    {
        return Some(RawFreeWith {
            function: "CoTaskMemFree".into(),
            evidence: RawEvidence::exact_registry(
                crate::contract_registry::exact_parameter_entry_id(
                    crate::contract_registry::ExactFamilyId::Ownership,
                    interface_namespace,
                    interface_name,
                    interface_iid,
                    method_name,
                    vtable_index,
                    parameter_index,
                    parameter_name,
                ),
                crate::contract_registry::ExactFamilyId::Ownership,
                crate::contract_registry::ContractKind::Ownership,
                "API documentation assigns the returned string to the COM task allocator",
                match (interface_namespace, interface_name, method_name) {
                    ("Windows.Win32.UI.Shell", "IShellItem", "GetDisplayName") => {
                        "https://learn.microsoft.com/windows/win32/api/shobjidl_core/nf-shobjidl_core-ishellitem-getdisplayname"
                    }
                    ("Windows.Win32.UI.Shell", "IFileDialog", "GetFileName") => {
                        "https://learn.microsoft.com/windows/win32/api/shobjidl_core/nf-shobjidl_core-ifiledialog-getfilename"
                    }
                    ("Windows.Win32.System.Com", "IPersistFile", "GetCurFile") => {
                        "https://learn.microsoft.com/windows/win32/api/objidl/nf-objidl-ipersistfile-getcurfile"
                    }
                    _ => unreachable!("guarded by exact override registry"),
                },
            ),
        });
    }
    if *depth == 2
        && matches!(
            (interface_namespace, interface_name, method_name),
            (
                "Windows.Win32.Storage.Packaging.Opc",
                "IOpcSignatureCustomObject",
                "GetXml"
            )
        )
        && matches!(inner.as_ref(), windows_metadata::Type::U8)
    {
        return Some(RawFreeWith {
            function: "CoTaskMemFree".into(),
            evidence: RawEvidence::exact_registry(
                crate::contract_registry::exact_parameter_entry_id(
                    crate::contract_registry::ExactFamilyId::Ownership,
                    interface_namespace,
                    interface_name,
                    interface_iid,
                    method_name,
                    vtable_index,
                    parameter_index,
                    parameter_name,
                ),
                crate::contract_registry::ExactFamilyId::Ownership,
                crate::contract_registry::ContractKind::Ownership,
                "IOpcSignatureCustomObject::GetXml assigns the returned byte buffer to the COM task allocator",
                "https://learn.microsoft.com/windows/win32/api/msopc/nf-msopc-iopcsignaturecustomobject-getxml",
            ),
        });
    }
    // Windows.Win32.winmd omits FreeWith on IShellLink::GetIDList.
    if *depth < 2
        || !matches!(
            (interface_namespace, interface_name, method_name),
            ("Windows.Win32.UI.Shell", "IShellLinkW", "GetIDList")
                | ("Windows.Win32.UI.Shell", "IShellLinkA", "GetIDList")
        )
    {
        return None;
    }
    match inner.as_ref() {
        windows_metadata::Type::Name(name)
            if name.namespace == "Windows.Win32.UI.Shell.Common" && name.name == "ITEMIDLIST" =>
        {
            Some(RawFreeWith {
                function: "CoTaskMemFree".into(),
                evidence: RawEvidence::exact_registry(
                    crate::contract_registry::exact_parameter_entry_id(
                        crate::contract_registry::ExactFamilyId::Ownership,
                        interface_namespace,
                        interface_name,
                        interface_iid,
                        method_name,
                        vtable_index,
                        parameter_index,
                        parameter_name,
                    ),
                    crate::contract_registry::ExactFamilyId::Ownership,
                    crate::contract_registry::ContractKind::Ownership,
                    "IShellLink::GetIDList returns a PIDL allocated by the Shell task allocator",
                    "https://learn.microsoft.com/windows/win32/api/shobjidl_core/nf-shobjidl_core-ishelllinkw-getidlist",
                ),
            })
        }
        _ => None,
    }
}

#[cfg(test)]
fn known_free_with(
    interface_namespace: &str,
    interface_name: &str,
    method_name: &str,
    typ: &windows_metadata::Type,
    direction: &ParamDirection,
) -> Option<String> {
    known_free_with_override(
        interface_namespace,
        interface_name,
        "",
        method_name,
        3,
        0,
        "value",
        typ,
        direction,
    )
    .map(|free_with| free_with.function)
}

struct SeekingStatusContract {
    slot: usize,
    method: &'static str,
    fingerprint: &'static str,
    reason: &'static str,
}

impl SeekingStatusContract {
    fn evidence(&self, raw: &RawComMethod) -> RawEvidence {
        use crate::contract_registry::{ContractKind, ExactFamilyId, exact_method_entry_id};
        RawEvidence::exact_registry(
            exact_method_entry_id(
                ExactFamilyId::SemanticHresult,
                &raw.declaring_namespace,
                &raw.declaring_interface,
                &raw.declaring_iid,
                self.method,
                self.slot,
            ),
            ExactFamilyId::SemanticHresult,
            ContractKind::SemanticHresult,
            self.reason,
            format!(
                "https://learn.microsoft.com/windows/win32/api/strmif/nf-strmif-imediaseeking-{}",
                self.method.to_ascii_lowercase()
            ),
        )
    }
}

// Pre-override fingerprints from Microsoft.Windows.SDK.Win32Metadata 71.0.14-preview
// (OFFICIAL_METADATA_SHA256). Match the declaration, including inherited slots.
const SEEKING_STATUS_CONTRACTS: &[SeekingStatusContract] = &[
    SeekingStatusContract {
        slot: 4,
        method: "CheckCapabilities",
        fingerprint: "F3C3371B1BDE69824F29CF3BCD3B1297BD3F3E0349EF024ADFEAB2E8BDE2930E",
        reason: "S_FALSE means the updated mask contains only some requested capabilities.",
    },
    SeekingStatusContract {
        slot: 5,
        method: "IsFormatSupported",
        fingerprint: "CA089FB81A1D24EB8217A68DB952C97505DE51D9E64C78B64AA02A1D6C396421",
        reason: "S_FALSE means the requested time format is unsupported.",
    },
    SeekingStatusContract {
        slot: 8,
        method: "IsUsingTimeFormat",
        fingerprint: "D05719962DDE10016FF4B83018960E812DEEC1A12F63598AE4B2E7232B1A4B74",
        reason: "S_FALSE means the requested time format is not current.",
    },
    SeekingStatusContract {
        slot: 14,
        method: "SetPositions",
        fingerprint: "4DCAEAAB17995CE715A6B64D7071CAA1779D8811610C8F6D61149C9BDD40DA4F",
        reason: "S_FALSE means neither position changed. Each initialized time slot is optional only for NoPositioning without ReturnTime.",
    },
];
const SEEKING_IID: &str = "36b73880-c2c8-11cf-8b46-00805f6cef60";

fn seeking_declaration(raw: &RawComMethod) -> bool {
    raw.declaring_namespace == "Windows.Win32.Media.DirectShow"
        && raw.declaring_interface == "IMediaSeeking"
}

fn seeking_status_contract(raw: &RawComMethod) -> Option<&'static SeekingStatusContract> {
    if !seeking_declaration(raw) || !raw.declaring_iid.eq_ignore_ascii_case(SEEKING_IID) {
        return None;
    }
    SEEKING_STATUS_CONTRACTS
        .iter()
        .find(|entry| entry.slot == raw.vtable_index && entry.method == raw.metadata_name)
}

pub(crate) fn validate_seeking_status(raw: &RawComMethod) -> Result<bool, String> {
    let Some(contract) = seeking_status_contract(raw) else {
        if (seeking_declaration(raw) || raw.declaring_iid.eq_ignore_ascii_case(SEEKING_IID))
            && SEEKING_STATUS_CONTRACTS
                .iter()
                .any(|entry| entry.slot == raw.vtable_index || entry.method == raw.metadata_name)
        {
            return Err(format!(
                "{} no longer matches exact contract evidence for its success HRESULT",
                raw.metadata_name
            ));
        }
        return Ok(false);
    };
    let mut source = raw.clone();
    if source.semantic_hresult.take() != Some(contract.evidence(raw))
        || raw_method_fingerprint(&source) != contract.fingerprint
    {
        return Err(format!(
            "{} requires exact contract evidence for its success HRESULT",
            raw.metadata_name
        ));
    }
    Ok(contract.method == "SetPositions")
}

fn known_semantic_hresult_override(
    interface_namespace: &str,
    interface_name: &str,
    interface_iid: &str,
    method_name: &str,
    vtable_index: usize,
) -> Option<RawEvidence> {
    matches!(
        (interface_namespace, interface_name, method_name),
        ("Windows.Win32.System.Com", "IPersistFile", "GetCurFile")
    )
    .then(|| {
        RawEvidence::exact_registry(
            crate::contract_registry::exact_method_entry_id(
                crate::contract_registry::ExactFamilyId::SemanticHresult,
                interface_namespace,
                interface_name,
                interface_iid,
                method_name,
                vtable_index,
            ),
            crate::contract_registry::ExactFamilyId::SemanticHresult,
            crate::contract_registry::ContractKind::SemanticHresult,
            "GetCurFile uses S_OK and S_FALSE as distinct successful ownership states",
            "https://learn.microsoft.com/windows/win32/api/objidl/nf-objidl-ipersistfile-getcurfile",
        )
    })
}

#[cfg(test)]
fn is_known_semantic_hresult(
    interface_namespace: &str,
    interface_name: &str,
    method_name: &str,
) -> bool {
    known_semantic_hresult_override(interface_namespace, interface_name, "", method_name, 0)
        .is_some()
}

fn map_parameter_type(
    typ: &windows_metadata::Type,
    direction: &ParamDirection,
    ctx: ComParseContext<'_>,
) -> Result<TypeMeta, String> {
    use windows_metadata::Type;

    match typ {
        Type::PtrMut(inner, depth) | Type::PtrConst(inner, depth) => {
            if matches!(direction, ParamDirection::Out | ParamDirection::InOut) && *depth == 1 {
                map_com_type_ctx(inner, ctx)
            } else {
                Ok(TypeMeta::Object)
            }
        }
        Type::ConstRef(inner)
            if matches!(direction, ParamDirection::Out | ParamDirection::InOut) =>
        {
            map_com_type_ctx(inner, ctx)
        }
        Type::ConstRef(_) => Ok(TypeMeta::Object),
        _ => map_com_type_ctx(typ, ctx),
    }
}

fn map_return_type(
    typ: &windows_metadata::Type,
    ctx: ComParseContext<'_>,
) -> Result<TypeMeta, String> {
    use windows_metadata::Type;

    match typ {
        Type::PtrMut(_, _) | Type::PtrConst(_, _) | Type::ConstRef(_) => Ok(TypeMeta::Object),
        _ => map_com_type_ctx(typ, ctx),
    }
}

fn map_raw_com_type(
    typ: &windows_metadata::Type,
    index: &reader::Index,
) -> Result<RawComType, String> {
    map_raw_com_type_ctx(typ, ComParseContext::uncached(index))
}

fn map_raw_com_type_ctx(
    typ: &windows_metadata::Type,
    ctx: ComParseContext<'_>,
) -> Result<RawComType, String> {
    map_raw_com_type_inner(typ, ctx, &mut Vec::new())
}

fn map_raw_com_type_inner(
    typ: &windows_metadata::Type,
    ctx: ComParseContext<'_>,
    layout_stack: &mut Vec<RowKey>,
) -> Result<RawComType, String> {
    use windows_metadata::Type;

    let scalar = |native_type| RawComType {
        native_type,
        underlying: None,
        pointer_depth: 0,
        constness: RawConstness::Unspecified,
    };
    Ok(match typ {
        Type::PtrMut(inner, depth) => add_raw_pointer(
            map_raw_com_type_inner(inner, ctx, layout_stack)?,
            *depth,
            RawConstness::Mutable,
        ),
        Type::PtrConst(inner, depth) => add_raw_pointer(
            map_raw_com_type_inner(inner, ctx, layout_stack)?,
            *depth,
            RawConstness::Const,
        ),
        Type::ConstRef(inner) => add_raw_pointer(
            map_raw_com_type_inner(inner, ctx, layout_stack)?,
            1,
            RawConstness::Const,
        ),
        Type::Void => scalar(RawNativeType::Void),
        Type::Bool => scalar(RawNativeType::Bool),
        Type::I8 => scalar(RawNativeType::I8),
        Type::U8 => scalar(RawNativeType::U8),
        Type::I16 => scalar(RawNativeType::I16),
        Type::U16 => scalar(RawNativeType::U16),
        Type::I32 => scalar(RawNativeType::I32),
        Type::U32 => scalar(RawNativeType::U32),
        Type::I64 => scalar(RawNativeType::I64),
        Type::U64 => scalar(RawNativeType::U64),
        Type::F32 => scalar(RawNativeType::F32),
        Type::F64 => scalar(RawNativeType::F64),
        Type::Char => scalar(RawNativeType::Char16),
        Type::ISize => scalar(RawNativeType::ISize),
        Type::USize => scalar(RawNativeType::USize),
        Type::String => scalar(RawNativeType::String),
        Type::Object => scalar(RawNativeType::Object),
        Type::Name(name) => {
            if !name.generics.is_empty() {
                return Ok(scalar(RawNativeType::Unknown(format!(
                    "closed generic type {}.{} requires a computed IID",
                    name.namespace, name.name
                ))));
            }
            let definition = ctx.index.get(&name.namespace, &name.name).next();
            let cache_key = if layout_stack.is_empty() {
                definition
                    .as_ref()
                    .map(|def| (def.to_row().file, def.to_row().pos))
            } else {
                None
            };
            if let Some(key) = cache_key
                && let Some(caches) = ctx.caches
                && let Some(cached) = caches
                    .raw_named_types
                    .read()
                    .expect("ComParseCaches.raw_named_types read lock poisoned")
                    .get(&key)
                    .cloned()
            {
                return Ok(cached);
            }
            let underlying = match definition.as_ref() {
                Some(definition) => {
                    let mut fields = definition.fields().filter(|field| {
                        !field
                            .flags()
                            .contains(windows_metadata::FieldAttributes::Static)
                    });
                    match fields.next() {
                        Some(field)
                            if matches!(field.name(), "Value" | "value__")
                                && fields.next().is_none() =>
                        {
                            Some(Box::new(map_raw_com_type_inner(
                                &field.ty(),
                                ctx,
                                layout_stack,
                            )?))
                        }
                        _ => None,
                    }
                }
                None => None,
            };
            let kind = definition
                .as_ref()
                .map_or(RawNamedKind::Unknown, |definition| {
                    if definition
                        .flags()
                        .contains(windows_metadata::TypeAttributes::Interface)
                    {
                        RawNamedKind::Interface
                    } else if is_com_enum_def(definition) {
                        RawNamedKind::Enum
                    } else if is_com_delegate_def(definition) {
                        RawNamedKind::Delegate
                    } else if definition.extends().is_some_and(|base| {
                        base.namespace() == "System" && base.name() == "ValueType"
                    }) {
                        RawNamedKind::Struct
                    } else {
                        RawNamedKind::RuntimeClass
                    }
                });
            let iid = match definition.as_ref() {
                Some(definition) if kind == RawNamedKind::RuntimeClass => {
                    raw_runtime_class_default_iid(definition, ctx)?
                }
                Some(definition) => extract_iid_cached(ctx, definition)?,
                None => None,
            };
            let layout = if kind == RawNamedKind::Struct {
                let first_def = definition
                    .as_ref()
                    .expect("RawNamedKind::Struct requires a TypeDef");
                let first_row = (first_def.to_row().file, first_def.to_row().pos);
                Some(Box::new(parse_raw_native_layouts(
                    ctx,
                    &name.namespace,
                    &name.name,
                    first_row,
                    layout_stack,
                )?))
            } else {
                None
            };
            let resolved = RawComType {
                native_type: RawNativeType::Named {
                    namespace: name.namespace.clone(),
                    name: name.name.clone(),
                    kind,
                    iid,
                    layout,
                },
                underlying,
                pointer_depth: 0,
                constness: RawConstness::Unspecified,
            };
            if let Some(key) = cache_key
                && let Some(caches) = ctx.caches
            {
                caches
                    .raw_named_types
                    .write()
                    .expect("ComParseCaches.raw_named_types write lock poisoned")
                    .insert(key, resolved.clone());
            }
            resolved
        }
        Type::Array(inner) => scalar(RawNativeType::Array(Box::new(map_raw_com_type_inner(
            inner,
            ctx,
            layout_stack,
        )?))),
        Type::ArrayFixed(inner, count) => scalar(RawNativeType::FixedArray {
            element: Box::new(map_raw_com_type_inner(inner, ctx, layout_stack)?),
            count: *count,
        }),
        unsupported => scalar(RawNativeType::Unknown(format!("{unsupported:?}"))),
    })
}

fn parse_raw_native_layouts(
    ctx: ComParseContext<'_>,
    namespace: &str,
    name: &str,
    key: RowKey,
    layout_stack: &mut Vec<RowKey>,
) -> Result<RawNativeLayoutSet, String> {
    if layout_stack.contains(&key) {
        return Ok(RawNativeLayoutSet {
            recursive: true,
            variants: Vec::new(),
        });
    }
    layout_stack.push(key);
    let variants = ctx
        .index
        .get(namespace, name)
        .filter(|definition| {
            definition
                .extends()
                .is_some_and(|base| base.namespace() == "System" && base.name() == "ValueType")
        })
        .map(|definition| {
            let flags = definition.flags();
            let is_union = is_known_win32_union(&definition.namespace(), definition.name());
            let kind = if flags.contains(windows_metadata::TypeAttributes::SequentialLayout) {
                RawLayoutKind::Sequential
            } else if flags.contains(windows_metadata::TypeAttributes::ExplicitLayout) && is_union {
                RawLayoutKind::Explicit
            } else {
                RawLayoutKind::Unknown
            };
            let (packing, declared_size) =
                definition
                    .class_layout()
                    .map_or((RawPacking::Default, None), |layout| {
                        (
                            if layout.packing_size() == 0 {
                                RawPacking::Default
                            } else {
                                RawPacking::Explicit(layout.packing_size())
                            },
                            (layout.class_size() != 0).then_some(layout.class_size() as usize),
                        )
                    });
            let fields = definition
                .fields()
                .filter(|field| field.name() != "value__" && field.constant().is_none())
                .map(|field| {
                    let field_type = field.ty();
                    let (typ, fixed_count) = match field_type {
                        windows_metadata::Type::ArrayFixed(ref element, count) => (
                            map_raw_com_type_inner(element, ctx, layout_stack)?,
                            Some(count),
                        ),
                        _ => (
                            map_raw_com_type_inner(&field_type, ctx, layout_stack)?,
                            None,
                        ),
                    };
                    Ok(RawNativeField {
                        name: field.name().to_string(),
                        typ,
                        // windows-metadata 0.59 does not expose the ECMA-335
                        // FieldLayout table. Explicit Win32 layouts therefore
                        // remain fail-closed unless an adapter supplies offsets.
                        explicit_offset: None,
                        fixed_count,
                        bitfield: field.has_attribute("NativeBitfieldAttribute"),
                        flexible_array: field.has_attribute("FlexibleArrayAttribute"),
                    })
                })
                .collect::<Result<Vec<_>, String>>()?;
            Ok(RawNativeLayout {
                architectures: supported_architecture_mask(&definition),
                kind,
                packing,
                declared_size,
                fields,
                is_union,
            })
        })
        .collect::<Result<Vec<_>, String>>();
    layout_stack.pop();
    Ok(RawNativeLayoutSet {
        recursive: false,
        variants: variants?,
    })
}

fn is_known_win32_union(namespace: &str, name: &str) -> bool {
    matches!((namespace, name), ("Windows.Win32.System.Com", "BINDPTR"))
}

#[cfg(test)]
mod explicit_layout_tests {
    use super::is_known_win32_union;

    #[test]
    fn explicit_layout_requires_exact_union_identity() {
        assert!(is_known_win32_union("Windows.Win32.System.Com", "BINDPTR"));
        assert!(!is_known_win32_union("Contoso", "BINDPTR"));
        assert!(!is_known_win32_union(
            "Windows.Win32.System.Com",
            "EXPLICIT_STRUCT"
        ));
    }
}

fn supported_architecture_mask(definition: &reader::TypeDef) -> u8 {
    definition
        .find_attribute("SupportedArchitectureAttribute")
        .and_then(|attribute| {
            attribute
                .value()
                .into_iter()
                .next()
                .and_then(|(_, value)| match value {
                    windows_metadata::Value::I32(value) => u8::try_from(value).ok(),
                    windows_metadata::Value::U32(value) => u8::try_from(value).ok(),
                    _ => None,
                })
        })
        .unwrap_or(0b111)
        & 0b111
}

fn raw_runtime_class_default_iid(
    definition: &reader::TypeDef,
    ctx: ComParseContext<'_>,
) -> Result<Option<String>, String> {
    let Some((name, target_def, _)) =
        crate::meta::resolve_default_interface_def(ctx.index, definition)?
    else {
        return Ok(None);
    };
    if !name.generics.is_empty() {
        return Ok(None);
    }
    extract_iid_cached(ctx, &target_def)
}

fn add_raw_pointer(mut inner: RawComType, depth: usize, constness: RawConstness) -> RawComType {
    if inner.pointer_depth > 0
        && !matches!(
            inner.constness,
            RawConstness::Mixed | RawConstness::Unspecified
        )
        && inner.constness != constness
    {
        inner.constness = RawConstness::Mixed;
    } else if !matches!(
        inner.constness,
        RawConstness::Mixed | RawConstness::Unspecified
    ) {
        inner.constness = constness;
    } else if inner.pointer_depth == 0 {
        inner.constness = constness;
    }
    inner.pointer_depth = inner.pointer_depth.saturating_add(depth);
    inner
}

#[cfg(test)]
fn map_com_type(typ: &windows_metadata::Type, index: &reader::Index) -> TypeMeta {
    map_com_type_ctx(typ, ComParseContext::uncached(index)).expect("valid COM metadata")
}

fn map_com_type_ctx(
    typ: &windows_metadata::Type,
    ctx: ComParseContext<'_>,
) -> Result<TypeMeta, String> {
    match typ {
        windows_metadata::Type::ISize => Ok(native_isize_type()),
        windows_metadata::Type::USize => Ok(native_usize_type()),
        windows_metadata::Type::Array(inner) | windows_metadata::Type::ArrayRef(inner) => {
            Ok(TypeMeta::Array(Box::new(map_com_type_ctx(inner, ctx)?)))
        }
        windows_metadata::Type::Name(name)
            if is_canonical_hstring_name(&name.namespace, &name.name) =>
        {
            Ok(TypeMeta::String)
        }
        windows_metadata::Type::Name(name) if name.namespace == "System" && name.name == "Guid" => {
            Ok(TypeMeta::Guid)
        }
        windows_metadata::Type::Name(name) => {
            if let Some(def) = ctx.index.get(&name.namespace, &name.name).next() {
                if name.generics.is_empty() {
                    let key = (def.to_row().file, def.to_row().pos);
                    if let Some(caches) = ctx.caches
                        && let Some(cached) = caches
                            .com_named_types
                            .read()
                            .expect("ComParseCaches.com_named_types read lock poisoned")
                            .get(&key)
                            .cloned()
                    {
                        return Ok(cached);
                    }
                    let resolved = if let Some(enum_meta) = parse_com_enum_def_cached(ctx, &def) {
                        enum_meta.as_type_meta()
                    } else if let Some(delegate) = parse_com_delegate_def_cached(ctx, &def)? {
                        delegate
                    } else if def.extends().is_some_and(|base| {
                        base.namespace() == "System" && base.name() == "ValueType"
                    }) {
                        TypeMeta::Struct {
                            namespace: name.namespace.clone(),
                            name: name.name.clone(),
                            fields: def
                                .fields()
                                .map(|field| {
                                    Ok(crate::types::FieldMeta {
                                        name: field.name().to_string(),
                                        typ: map_com_type_ctx(&field.ty(), ctx)?,
                                    })
                                })
                                .collect::<Result<Vec<_>, String>>()?,
                        }
                    } else {
                        crate::meta::map_winmd_type_with_generics(typ, ctx.index, &[])?
                    };
                    if let Some(caches) = ctx.caches {
                        caches
                            .com_named_types
                            .write()
                            .expect("ComParseCaches.com_named_types write lock poisoned")
                            .insert(key, resolved.clone());
                    }
                    return Ok(resolved);
                }
                if let Some(enum_meta) = parse_com_enum_def_cached(ctx, &def) {
                    return Ok(enum_meta.as_type_meta());
                }
                if let Some(delegate) = parse_com_delegate_def_cached(ctx, &def)? {
                    return Ok(delegate);
                }
            }
            if name.namespace.is_empty() && name.generics.is_empty() {
                // Nested Win32 structs/unions (e.g. `_Anonymous_e__Union`) have an empty
                // namespace in ECMA-335 metadata and are absent from top-level `index.get`.
                // `map_raw_com_type` resolves nested layouts directly; return the identical
                // fallback `TypeMeta` here without triggering noisy WinRT stderr warnings.
                return Ok(TypeMeta::Interface {
                    namespace: String::new(),
                    name: name.name.clone(),
                    iid: String::new(),
                });
            }
            crate::meta::map_winmd_type_with_generics(typ, ctx.index, &[])
        }
        _ => crate::meta::map_winmd_type_with_generics(typ, ctx.index, &[]),
    }
}

fn is_canonical_hstring_name(namespace: &str, name: &str) -> bool {
    namespace == "Windows.Win32.System.WinRT" && name == "HSTRING"
}

fn is_com_delegate_def(def: &reader::TypeDef) -> bool {
    def.extends().is_some_and(|extends| {
        matches!(
            (extends.namespace(), extends.name()),
            ("System", "Delegate") | ("System", "MulticastDelegate")
        )
    })
}

fn parse_com_delegate_def_cached(
    ctx: ComParseContext<'_>,
    def: &reader::TypeDef,
) -> Result<Option<TypeMeta>, String> {
    if !is_com_delegate_def(def) {
        return Ok(None);
    }
    Ok(Some(TypeMeta::Delegate {
        namespace: def.namespace().to_string(),
        name: def.name().to_string(),
        iid: extract_iid_cached(ctx, def)?.unwrap_or_default(),
    }))
}

fn is_com_enum_def(def: &reader::TypeDef) -> bool {
    def.fields()
        .find(|field| field.name() == "value__")
        .and_then(|field| map_com_enum_underlying(&field.ty()))
        .is_some()
}

impl ComEnumMeta {
    fn as_type_meta(&self) -> TypeMeta {
        TypeMeta::Enum {
            namespace: self.namespace.clone(),
            name: self.name.clone(),
            underlying: Box::new(self.underlying.clone()),
            members: Vec::new(),
            is_flags: self.is_flags,
            doc: None,
            deprecated: None,
        }
    }
}

fn parse_com_enum_def(def: &reader::TypeDef) -> Option<ComEnumMeta> {
    let mut fields = def.fields();
    let underlying = fields
        .find(|field| field.name() == "value__")
        .and_then(|field| map_com_enum_underlying(&field.ty()))?;
    let members = def
        .fields()
        .filter(|field| field.name() != "value__")
        .filter_map(|field| {
            let value = match field.constant()?.value() {
                windows_metadata::Value::I8(value) => ComEnumValue::Signed(i64::from(value)),
                windows_metadata::Value::U8(value) => ComEnumValue::Unsigned(u64::from(value)),
                windows_metadata::Value::I16(value) => ComEnumValue::Signed(i64::from(value)),
                windows_metadata::Value::U16(value) => ComEnumValue::Unsigned(u64::from(value)),
                windows_metadata::Value::I32(value) => ComEnumValue::Signed(i64::from(value)),
                windows_metadata::Value::U32(value) => ComEnumValue::Unsigned(u64::from(value)),
                windows_metadata::Value::I64(value) => ComEnumValue::Signed(value),
                windows_metadata::Value::U64(value) => ComEnumValue::Unsigned(value),
                _ => return None,
            };
            Some(ComEnumMember {
                name: field.name().to_string(),
                value,
            })
        })
        .collect();
    Some(ComEnumMeta {
        namespace: def.namespace().to_string(),
        name: def.name().to_string(),
        underlying,
        members,
        is_flags: def.has_attribute("FlagsAttribute"),
    })
}

fn map_com_enum_underlying(typ: &windows_metadata::Type) -> Option<TypeMeta> {
    match typ {
        windows_metadata::Type::I8 => Some(TypeMeta::I8),
        windows_metadata::Type::U8 => Some(TypeMeta::U8),
        windows_metadata::Type::I16 => Some(TypeMeta::I16),
        windows_metadata::Type::U16 => Some(TypeMeta::U16),
        windows_metadata::Type::I32 => Some(TypeMeta::I32),
        windows_metadata::Type::U32 => Some(TypeMeta::U32),
        windows_metadata::Type::I64 => Some(TypeMeta::I64),
        windows_metadata::Type::U64 => Some(TypeMeta::U64),
        _ => None,
    }
}

pub fn native_isize_type() -> TypeMeta {
    TypeMeta::Struct {
        namespace: "System".into(),
        name: "IntPtr".into(),
        fields: Vec::new(),
    }
}

pub fn native_usize_type() -> TypeMeta {
    TypeMeta::Struct {
        namespace: "System".into(),
        name: "UIntPtr".into(),
        fields: Vec::new(),
    }
}

pub fn is_native_isize(typ: &TypeMeta) -> bool {
    matches!(
        typ,
        TypeMeta::Struct {
            namespace,
            name,
            ..
        } if namespace == "System" && name == "IntPtr"
    )
}

pub fn is_native_usize(typ: &TypeMeta) -> bool {
    matches!(
        typ,
        TypeMeta::Struct {
            namespace,
            name,
            ..
        } if namespace == "System" && name == "UIntPtr"
    )
}

fn native_array_info(param: &reader::MethodParam) -> Option<(Option<usize>, Option<usize>)> {
    let attribute = param.find_attribute("NativeArrayInfoAttribute")?;
    let values = attribute.value();
    let parse_usize = |key: &str| {
        values
            .iter()
            .find(|(name, _)| name == key)
            .and_then(|(_, value)| match value {
                windows_metadata::Value::I16(value) if *value >= 0 => Some(*value as usize),
                windows_metadata::Value::U16(value) => Some(*value as usize),
                windows_metadata::Value::I32(value) if *value >= 0 => Some(*value as usize),
                windows_metadata::Value::U32(value) => usize::try_from(*value).ok(),
                _ => None,
            })
    };
    Some((parse_usize("CountParamIndex"), parse_usize("CountConst")))
}

fn classify_raw_string_pointer_array(
    typ: &RawComType,
    direction: RawParamDirection,
    free_with: Option<&RawFreeWith>,
) -> Option<RawStringPointerArray> {
    if typ.pointer_depth == 0 {
        return None;
    }
    let RawNativeType::Named {
        namespace,
        name,
        layout,
        ..
    } = &typ.native_type
    else {
        return None;
    };
    if namespace != "Windows.Win32.Foundation" {
        return None;
    }
    let encoding = if matches!(name.as_str(), "PWSTR" | "PCWSTR" | "LPWSTR" | "LPCWSTR") {
        RawStringEncoding::Utf16
    } else if matches!(name.as_str(), "PSTR" | "PCSTR" | "LPSTR" | "LPCSTR") {
        RawStringEncoding::Ansi
    } else {
        return None;
    };
    let (pointer_depth, constness) = layout
        .as_deref()
        .and_then(|set| set.variants.first())
        .and_then(|layout| layout.fields.first())
        .map(|field| (field.typ.pointer_depth, field.typ.constness))
        .unwrap_or((
            1,
            if matches!(name.as_str(), "PCWSTR" | "LPCWSTR" | "PCSTR" | "LPCSTR") {
                RawConstness::Const
            } else {
                RawConstness::Mutable
            },
        ));
    Some(RawStringPointerArray {
        encoding,
        pointer_depth,
        constness,
        ownership: if direction == RawParamDirection::In && free_with.is_none() {
            RawElementOwnership::Borrowed
        } else {
            RawElementOwnership::Unknown
        },
    })
}

fn classify_direction(flags: windows_metadata::ParamAttributes, is_array: bool) -> ParamDirection {
    let is_in = flags.contains(windows_metadata::ParamAttributes::In);
    let is_out = flags.contains(windows_metadata::ParamAttributes::Out);
    match (is_in, is_out, is_array) {
        (true, true, _) => ParamDirection::InOut,
        (_, true, true) => ParamDirection::OutFill,
        (_, true, false) => ParamDirection::Out,
        _ => ParamDirection::In,
    }
}

fn raw_param_direction(flags: windows_metadata::ParamAttributes) -> RawParamDirection {
    let is_in = flags.contains(windows_metadata::ParamAttributes::In);
    let is_out = flags.contains(windows_metadata::ParamAttributes::Out);
    match (is_in, is_out) {
        (true, true) => RawParamDirection::InOut,
        (_, true) => RawParamDirection::Out,
        _ => RawParamDirection::In,
    }
}

fn find_coclass(
    ctx: ComParseContext<'_>,
    namespace: &str,
    interface_name: &str,
) -> Result<(Option<String>, Option<String>), String> {
    let Some(stripped) = interface_name.strip_prefix('I') else {
        return Ok((None, None));
    };
    let without_version = stripped.trim_end_matches(|character: char| character.is_ascii_digit());
    let candidates = if without_version != stripped {
        [Some(stripped), Some(without_version)]
    } else {
        [Some(stripped), None]
    };
    for candidate in candidates.into_iter().flatten() {
        let Some(def) = ctx.index.get(namespace, candidate).next() else {
            continue;
        };
        if is_com_coclass_shape(&def) {
            if let Some(clsid) = extract_iid_cached(ctx, &def)? {
                return Ok((Some(candidate.to_string()), Some(clsid)));
            }
        }
    }
    Ok((None, None))
}

fn coclass_interface_matches_name(interface_name: &str, coclass_name: &str) -> bool {
    let Some(stripped) = interface_name.strip_prefix('I') else {
        return false;
    };
    stripped == coclass_name
        || stripped.trim_end_matches(|character: char| character.is_ascii_digit()) == coclass_name
}

fn is_com_coclass_shape(def: &reader::TypeDef) -> bool {
    !def.flags()
        .contains(windows_metadata::TypeAttributes::Interface)
        && def
            .extends()
            .is_some_and(|base| base.namespace() == "System" && base.name() == "ValueType")
}

pub(crate) fn is_com_coclass(def: &reader::TypeDef) -> Result<bool, String> {
    if !is_com_coclass_shape(def) {
        return Ok(false);
    }
    Ok(crate::meta::extract_iid(def)?.is_some())
}

fn collect_referenced_enums(
    ctx: ComParseContext<'_>,
    interface: &InterfaceMeta,
) -> Vec<ComEnumMeta> {
    let mut names: HashSet<(&str, &str)> = HashSet::new();
    let mut result = Vec::new();
    for method in &interface.methods {
        for typ in method
            .params
            .iter()
            .map(|param| &param.typ)
            .chain(method.return_type.iter())
        {
            if let TypeMeta::Enum {
                namespace, name, ..
            } = typ
            {
                if names.insert((namespace.as_str(), name.as_str()))
                    && let Some(enum_meta) = ctx
                        .index
                        .get(namespace, name)
                        .next()
                        .and_then(|def| parse_com_enum_def_cached(ctx, &def))
                {
                    result.push(enum_meta);
                }
            }
        }
    }
    result
}

fn is_string_buffer(typ: &TypeMeta) -> bool {
    matches!(
        typ,
        TypeMeta::Struct { namespace, name, .. }
            if namespace == "Windows.Win32.Foundation" && (name == "PWSTR" || name == "PSTR")
    )
}

pub fn find_runtime_class_default_iid(
    winmd_paths: &str,
    simple_name: &str,
) -> Result<Option<(String, String, String)>, String> {
    let Some(index) = crate::meta::try_load_index(winmd_paths)? else {
        return Ok(None);
    };
    find_runtime_class_default_iid_from_index(&index, simple_name)
}

pub fn find_runtime_class_default_iid_with_com_session(
    session: &ComMetadataSession,
    winmd_paths: &str,
    simple_name: &str,
) -> Result<Option<(String, String, String)>, String> {
    let session_map = session
        .runtime_class_default_iids
        .get_or_init(|| build_runtime_class_default_iid_map(session.index()))
        .as_ref()
        .map_err(Clone::clone)?;
    if let Some(found) = session_map.get(simple_name) {
        return Ok(found.clone());
    }
    let Some(sdk) = session.sdk_winmd_index(winmd_paths) else {
        return Ok(None);
    };
    let sdk_map = session
        .sdk_runtime_class_default_iids
        .get_or_init(|| build_runtime_class_default_iid_map(sdk))
        .as_ref()
        .map_err(Clone::clone)?;
    Ok(sdk_map.get(simple_name).and_then(Clone::clone))
}

fn build_runtime_class_default_iid_map(
    index: &reader::Index,
) -> Result<HashMap<String, Option<(String, String, String)>>, String> {
    let mut map: HashMap<String, Option<(String, String, String)>> = HashMap::new();
    for def in index.all() {
        if !def
            .flags()
            .contains(windows_metadata::TypeAttributes::WindowsRuntime)
            || def
                .flags()
                .contains(windows_metadata::TypeAttributes::Interface)
            || def.generic_params().next().is_some()
        {
            continue;
        }
        let Some((name, _, iid)) = crate::meta::resolve_default_interface_def(index, &def)? else {
            continue;
        };
        if !name.generics.is_empty() {
            continue;
        }
        let candidate = (def.namespace().to_string(), name.name, iid);
        match map.get_mut(def.name()) {
            None => {
                map.insert(def.name().to_string(), Some(candidate));
            }
            Some(Some(existing)) if existing == &candidate => {}
            Some(slot) => {
                *slot = None;
            }
        }
    }
    Ok(map)
}

fn find_runtime_class_default_iid_from_index(
    index: &reader::Index,
    simple_name: &str,
) -> Result<Option<(String, String, String)>, String> {
    let mut found = None;
    let mut collision = false;
    for def in index.all() {
        if def.name() != simple_name
            || !def
                .flags()
                .contains(windows_metadata::TypeAttributes::WindowsRuntime)
            || def
                .flags()
                .contains(windows_metadata::TypeAttributes::Interface)
        {
            continue;
        }
        let Some((name, _, iid)) = crate::meta::resolve_default_interface_def(index, &def)? else {
            continue;
        };
        if !name.generics.is_empty() {
            continue;
        }
        let candidate = (def.namespace().to_string(), name.name, iid);
        match &found {
            None => found = Some(candidate),
            Some(existing) if existing == &candidate => {}
            Some(_) => collision = true,
        }
    }
    Ok((!collision).then_some(found).flatten())
}

pub fn discover_newest_windows_winmd() -> Option<String> {
    let base = std::path::Path::new(r"C:\Program Files (x86)\Windows Kits\10\UnionMetadata");
    let mut versions = std::fs::read_dir(base)
        .ok()?
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .filter(|name| name.starts_with("10."))
        .collect::<Vec<_>>();
    versions.sort_by_key(|version| {
        version
            .split('.')
            .filter_map(|part| part.parse::<u64>().ok())
            .collect::<Vec<_>>()
    });
    versions.into_iter().rev().find_map(|version| {
        let path = base.join(version).join("Windows.winmd");
        path.exists().then(|| path.to_string_lossy().to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const IWBEM_SERVICES_IID: &str = "9556dc99-828c-11cf-a37e-00aa003240c7";
    const IWBEM_CALL_RESULT_IID: &str = "44aca675-e8fc-11d0-a07c-00c04fb68820";

    #[test]
    fn nested_native_enums_keep_com_backing_types_without_winrt_validation() {
        use windows_metadata::{FieldAttributes, Type, TypeAttributes, writer};

        const NAMESPACE: &str = "Tests.NativeEnums";
        let cases = [
            ("SignedByte", Type::I8, TypeMeta::I8),
            ("UnsignedByte", Type::U8, TypeMeta::U8),
            ("SignedWord", Type::I16, TypeMeta::I16),
            ("UnsignedWord", Type::U16, TypeMeta::U16),
            ("SignedDword", Type::I32, TypeMeta::I32),
            ("UnsignedDword", Type::U32, TypeMeta::U32),
            ("SignedQword", Type::I64, TypeMeta::I64),
            ("UnsignedQword", Type::U64, TypeMeta::U64),
        ];
        let mut file = writer::File::new("NativeEnums");
        let enum_base = file.TypeRef("System", "Enum");
        let value_base = file.TypeRef("System", "ValueType");
        for (name, underlying, _) in &cases {
            file.TypeDef(
                NAMESPACE,
                name,
                writer::TypeDefOrRef::TypeRef(enum_base),
                TypeAttributes::Public | TypeAttributes::Sealed,
            );
            file.Field(
                "value__",
                underlying,
                FieldAttributes::Public
                    | FieldAttributes::SpecialName
                    | FieldAttributes::RTSpecialName,
            );
        }
        file.TypeDef(
            NAMESPACE,
            "Inner",
            writer::TypeDefOrRef::TypeRef(value_base),
            TypeAttributes::Public | TypeAttributes::SequentialLayout,
        );
        for (name, _, _) in &cases {
            file.Field(name, &Type::named(NAMESPACE, name), FieldAttributes::Public);
        }
        file.TypeDef(
            NAMESPACE,
            "Outer",
            writer::TypeDefOrRef::TypeRef(value_base),
            TypeAttributes::Public | TypeAttributes::SequentialLayout,
        );
        file.Field(
            "Inner",
            &Type::named(NAMESPACE, "Inner"),
            FieldAttributes::Public,
        );
        file.Field(
            "Next",
            &Type::PtrMut(Box::new(Type::named(NAMESPACE, "Outer")), 1),
            FieldAttributes::Public,
        );
        file.TypeDef(
            "System",
            "Guid",
            writer::TypeDefOrRef::TypeRef(value_base),
            TypeAttributes::Public | TypeAttributes::SequentialLayout,
        );
        file.Field("Data1", &Type::U32, FieldAttributes::Public);
        file.Field("Data2", &Type::U16, FieldAttributes::Public);
        file.Field("Data3", &Type::U16, FieldAttributes::Public);
        file.Field(
            "Data4",
            &Type::ArrayFixed(Box::new(Type::U8), 8),
            FieldAttributes::Public,
        );
        let index = reader::Index::new(vec![reader::File::new(file.into_stream()).unwrap()]);
        let TypeMeta::Struct { fields, .. } =
            map_com_type(&Type::named(NAMESPACE, "Outer"), &index)
        else {
            panic!("expected the outer native struct");
        };
        let TypeMeta::Struct { fields: inner, .. } = &fields[0].typ else {
            panic!("expected the nested native struct");
        };
        for (field, (name, _, expected)) in inner.iter().zip(&cases) {
            let TypeMeta::Enum {
                namespace,
                name: actual_name,
                underlying,
                ..
            } = &field.typ
            else {
                panic!("expected a native enum for {name}");
            };
            assert_eq!(namespace, NAMESPACE);
            assert_eq!(actual_name, name);
            assert_eq!(underlying.as_ref(), expected);
        }
        assert_eq!(inner.len(), cases.len());
        assert_eq!(fields[1].typ, TypeMeta::Object);
        assert_eq!(
            map_com_type(&Type::named("System", "Guid"), &index),
            TypeMeta::Guid
        );
        for (name, _, expected) in &cases {
            for array in [
                Type::Array(Box::new(Type::named(NAMESPACE, name))),
                Type::ArrayRef(Box::new(Type::named(NAMESPACE, name))),
            ] {
                let TypeMeta::Array(element) = map_com_type(&array, &index) else {
                    panic!("expected an array of native enums");
                };
                assert!(
                    matches!(element.as_ref(), TypeMeta::Enum { underlying, .. } if underlying.as_ref() == expected)
                );
            }
        }
    }

    fn wbem_open_namespace_fixture() -> (MethodMeta, RawComMethod) {
        let scalar_type = |native_type| RawComType {
            native_type,
            underlying: None,
            pointer_depth: 0,
            constness: RawConstness::Unspecified,
        };
        let wrapper_type =
            |namespace: &str, name: &str, field_type: RawComType, underlying: RawComType| {
                RawComType {
                    native_type: RawNativeType::Named {
                        namespace: namespace.into(),
                        name: name.into(),
                        kind: RawNamedKind::Struct,
                        iid: None,
                        layout: Some(Box::new(RawNativeLayoutSet {
                            recursive: false,
                            variants: vec![RawNativeLayout {
                                architectures: 7,
                                kind: RawLayoutKind::Sequential,
                                packing: RawPacking::Default,
                                declared_size: None,
                                fields: vec![RawNativeField {
                                    name: "Value".into(),
                                    typ: field_type,
                                    explicit_offset: None,
                                    fixed_count: None,
                                    bitfield: false,
                                    flexible_array: false,
                                }],
                                is_union: false,
                            }],
                        })),
                    },
                    underlying: Some(Box::new(underlying)),
                    pointer_depth: 0,
                    constness: RawConstness::Unspecified,
                }
            };
        let input = |name: &str, typ: RawComType, const_attribute| RawComParam {
            name: name.into(),
            typ,
            direction: RawParamDirection::In,
            optional: false,
            const_attribute,
            native_array: None,
            string_pointer_array: None,
            free_with: None,
            safe_array_evidence: None,
            exact_interface_output: None,
        };
        let char_pointer = RawComType {
            native_type: RawNativeType::Char16,
            underlying: None,
            pointer_depth: 1,
            constness: RawConstness::Mutable,
        };
        let bstr = wrapper_type(
            "Windows.Win32.Foundation",
            "BSTR",
            char_pointer.clone(),
            char_pointer,
        );
        let i32_type = scalar_type(RawNativeType::I32);
        let flags = RawComType {
            native_type: RawNativeType::Named {
                namespace: "Windows.Win32.System.Wmi".into(),
                name: "WBEM_GENERIC_FLAG_TYPE".into(),
                kind: RawNamedKind::Enum,
                iid: None,
                layout: None,
            },
            underlying: Some(Box::new(i32_type.clone())),
            pointer_depth: 0,
            constness: RawConstness::Unspecified,
        };
        let context = RawComType {
            native_type: RawNativeType::Named {
                namespace: "Windows.Win32.System.Wmi".into(),
                name: "IWbemContext".into(),
                kind: RawNamedKind::Interface,
                iid: Some("44aca674-e8fc-11d0-a07c-00c04fb68820".into()),
                layout: None,
            },
            underlying: None,
            pointer_depth: 0,
            constness: RawConstness::Unspecified,
        };
        let hresult = wrapper_type(
            "Windows.Win32.Foundation",
            "HRESULT",
            i32_type.clone(),
            i32_type,
        );
        let output = |name: &str, interface: &str, iid: &str, optional| RawComParam {
            name: name.into(),
            typ: RawComType {
                native_type: RawNativeType::Named {
                    namespace: "Windows.Win32.System.Wmi".into(),
                    name: interface.into(),
                    kind: RawNamedKind::Interface,
                    iid: Some(iid.into()),
                    layout: None,
                },
                underlying: None,
                pointer_depth: 1,
                constness: RawConstness::Mutable,
            },
            direction: RawParamDirection::InOut,
            optional,
            const_attribute: false,
            native_array: None,
            string_pointer_array: None,
            free_with: None,
            safe_array_evidence: None,
            exact_interface_output: None,
        };
        let raw = RawComMethod {
            declaring_namespace: "Windows.Win32.System.Wmi".into(),
            declaring_interface: "IWbemServices".into(),
            declaring_iid: IWBEM_SERVICES_IID.into(),
            metadata_name: "OpenNamespace".into(),
            projected_name: "OpenNamespace".into(),
            vtable_index: 3,
            params: vec![
                input("strNamespace", bstr, true),
                input("lFlags", flags, false),
                input("pCtx", context, false),
                output(
                    "ppWorkingNamespace",
                    "IWbemServices",
                    IWBEM_SERVICES_IID,
                    true,
                ),
                output("ppResult", "IWbemCallResult", IWBEM_CALL_RESULT_IID, true),
            ],
            return_type: hresult,
            semantic_hresult: None,
            enumerator_next: None,
            exact_contract: None,
            interface_replacement_contracts: Vec::new(),
            output_ownership_contracts: Vec::new(),
            exact_null_input_contracts: Vec::new(),
            exact_parameter_direction_contracts: Vec::new(),
            exact_interface_output_call: None,
            safe_array_contract_error: None,
        };
        let compatibility = MethodMeta {
            name: "openNamespace".into(),
            vtable_index: 3,
            params: raw
                .params
                .iter()
                .map(|param| ParamMeta {
                    name: param.name.clone(),
                    typ: crate::types::TypeMeta::I32,
                    direction: match param.direction {
                        RawParamDirection::In => ParamDirection::In,
                        RawParamDirection::Out => ParamDirection::Out,
                        RawParamDirection::InOut => ParamDirection::InOut,
                    },
                })
                .collect(),
            ..MethodMeta::default()
        };
        (compatibility, raw)
    }

    fn assert_open_namespace_override_rejects_drift(mutate: impl FnOnce(&mut RawComMethod)) {
        let (mut compatibility, mut raw) = wbem_open_namespace_fixture();
        mutate(&mut raw);
        compatibility.params.truncate(raw.params.len());
        assert!(!apply_exact_parameter_direction_overrides(
            &mut compatibility,
            &mut raw
        ));
    }

    #[test]
    fn iwbem_open_namespace_out_override_is_exact_and_cited() {
        let (mut compatibility, mut raw) = wbem_open_namespace_fixture();
        assert_eq!(
            raw_method_fingerprint(&raw),
            crate::contract_registry::conditional_output_contract(
                crate::contract_registry::WMI_OPEN_NAMESPACE_ENTRY_ID
            )
            .unwrap()
            .selector
            .source_fingerprint
        );
        assert!(apply_exact_parameter_direction_overrides(
            &mut compatibility,
            &mut raw
        ));
        let call = raw.exact_interface_output_call.as_ref().unwrap();
        assert_eq!(call.synchronous_flags, 0);
        assert_eq!(call.semisynchronous_flag_value, 16);
        for index in [3, 4] {
            assert_eq!(raw.params[index].direction, RawParamDirection::Out);
            assert_eq!(compatibility.params[index].direction, ParamDirection::Out);
            let evidence = &raw.params[index]
                .exact_interface_output
                .as_ref()
                .unwrap()
                .evidence;
            let RawEvidence::ExactRegistry {
                entry_id,
                family_id,
                contract_kind,
                reason,
                citation,
            } = evidence
            else {
                panic!("OpenNamespace output must carry override evidence");
            };
            assert_eq!(
                entry_id,
                crate::contract_registry::WMI_OPEN_NAMESPACE_ENTRY_ID
            );
            assert_eq!(
                *family_id,
                crate::contract_registry::ExactFamilyId::ConditionalOutput
            );
            assert_eq!(
                *contract_kind,
                crate::contract_registry::ContractKind::ConditionalOutput
            );
            assert!(reason.contains("owned +1"));
            assert!(citation.contains("learn.microsoft.com"));
            assert!(citation.contains("WbemIdl.idl"));
        }
    }

    #[test]
    fn external_evidence_families_have_stable_typed_provenance() {
        let borrowed = adapters::borrowed_handle::borrowed_hwnd_evidence_for_declaration(
            "Windows.Win32.System.Ole",
            "IOleWindow",
            "GetWindow",
            3,
        )
        .unwrap();
        assert!(
            borrowed
                .entry_id()
                .starts_with("windows.borrowed-hwnd-output.entry.")
        );
        assert_eq!(
            borrowed.family_id(),
            crate::contract_registry::ExactFamilyId::BorrowedHwndOutput
        );
        assert_eq!(
            borrowed.contract_kind(),
            crate::contract_registry::ContractKind::BorrowedHandle
        );

        let enumerator = adapters::enumerator::contract_for_declaration(
            "Windows.Win32.System.Com",
            "IEnumString",
        )
        .unwrap();
        assert!(
            enumerator
                .entry_id()
                .starts_with("com.enumerator-next-exception.entry.")
        );
        assert_eq!(
            enumerator.family_id(),
            crate::contract_registry::ExactFamilyId::EnumeratorException
        );
        assert_eq!(
            enumerator.contract_kind(),
            crate::contract_registry::ContractKind::EnumeratorNext
        );

        let safe_array = &adapters::safearray::all_safe_array_evidence()[0];
        assert!(
            safe_array
                .entry_id()
                .starts_with("automation.safearray.entry.")
        );
        assert_eq!(
            safe_array.family_id(),
            crate::contract_registry::ExactFamilyId::SafeArray
        );
        assert_eq!(
            safe_array.contract_kind(),
            crate::contract_registry::ContractKind::Safearray
        );

        for (namespace, interface, method, expected_family, kind) in [
            (
                "Windows.Win32.System.Com",
                "IStream",
                "Stat",
                crate::contract_registry::ExactFamilyId::Ownership,
                crate::contract_registry::ContractKind::Ownership,
            ),
            (
                "Windows.Win32.System.Com",
                "IMalloc",
                "Alloc",
                crate::contract_registry::ExactFamilyId::Ownership,
                crate::contract_registry::ContractKind::Ownership,
            ),
            (
                "Windows.Win32.Graphics.Dxgi",
                "IDXGIObject",
                "GetPrivateData",
                crate::contract_registry::ExactFamilyId::PrivateDataHazard,
                crate::contract_registry::ContractKind::Hazard,
            ),
        ] {
            let contract = registered_exact_method_contract(namespace, interface, method).unwrap();
            assert_eq!(contract.family_id(), expected_family);
            assert!(crate::contract_registry::valid_exact_entry_id(
                &contract.entry_id()
            ));
            assert_eq!(contract.contract_kind(), kind);
        }
    }

    #[test]
    fn iwbem_open_namespace_out_override_rejects_every_identity_and_shape_drift() {
        assert_open_namespace_override_rejects_drift(|method| {
            method.declaring_namespace.push_str(".Drift")
        });
        assert_open_namespace_override_rejects_drift(|method| {
            method.declaring_interface.push_str("Drift")
        });
        assert_open_namespace_override_rejects_drift(|method| {
            method.declaring_iid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".into()
        });
        assert_open_namespace_override_rejects_drift(|method| {
            method.metadata_name.push_str("Drift")
        });
        assert_open_namespace_override_rejects_drift(|method| {
            method.projected_name.push_str("Drift")
        });
        assert_open_namespace_override_rejects_drift(|method| method.vtable_index += 1);
        assert_open_namespace_override_rejects_drift(|method| {
            method.params.pop();
        });
        assert_open_namespace_override_rejects_drift(|method| method.params.swap(3, 4));
        for index in 0..3 {
            assert_open_namespace_override_rejects_drift(|method| {
                method.params[index].name.push_str("Drift")
            });
            assert_open_namespace_override_rejects_drift(|method| {
                method.params[index].typ.pointer_depth += 1
            });
            assert_open_namespace_override_rejects_drift(|method| {
                method.params[index].direction = RawParamDirection::Out
            });
            assert_open_namespace_override_rejects_drift(|method| {
                method.params[index].optional = true
            });
            assert_open_namespace_override_rejects_drift(|method| {
                method.params[index].const_attribute = !method.params[index].const_attribute
            });
        }
        assert_open_namespace_override_rejects_drift(|method| {
            method.return_type = RawComType {
                native_type: RawNativeType::Void,
                underlying: None,
                pointer_depth: 0,
                constness: RawConstness::Unspecified,
            }
        });
        assert_open_namespace_override_rejects_drift(|method| {
            method.semantic_hresult = Some(RawEvidence::MetadataAttribute(
                "CanReturnMultipleSuccessValuesAttribute",
            ))
        });
        assert_open_namespace_override_rejects_drift(|method| {
            method.enumerator_next = Some(RawEnumeratorNext {
                capacity_param_index: 1,
                values_param_index: 3,
                fetched_param_index: 4,
                fetched_optional_for_single: false,
                evidence: RawEvidence::exact_registry(
                    "tests.enumerator.drift.v1",
                    crate::contract_registry::ExactFamilyId::EnumeratorException,
                    crate::contract_registry::ContractKind::EnumeratorNext,
                    "drift",
                    "test://drift",
                ),
            })
        });
        assert_open_namespace_override_rejects_drift(|method| {
            method.params[0].native_array = Some(RawArrayRelation {
                count_param_index: Some(1),
                count_const: None,
                actual_length_param_index: None,
                unit: RawCountUnit::Elements,
                two_call: false,
                projected_capacity: false,
                constness: Some(RawConstness::Const),
                evidence: Vec::new(),
            })
        });
        assert_open_namespace_override_rejects_drift(|method| {
            method.params[0].string_pointer_array = Some(RawStringPointerArray {
                encoding: RawStringEncoding::Utf16,
                pointer_depth: 1,
                constness: RawConstness::Const,
                ownership: RawElementOwnership::Borrowed,
            })
        });
        assert_open_namespace_override_rejects_drift(|method| {
            method.params[0].free_with = Some(RawFreeWith {
                function: "CoTaskMemFree".into(),
                evidence: RawEvidence::MetadataAttribute("FreeWithAttribute"),
            })
        });
        assert_open_namespace_override_rejects_drift(|method| {
            method.params[0].safe_array_evidence = Some(RawSafeArrayEvidence {
                declaring_namespace: "Tests",
                declaring_interface: "ITest",
                declaring_iid: IWBEM_SERVICES_IID,
                method_name: "OpenNamespace",
                vtable_index: 3,
                parameter_index: 0,
                parameter_name: "strNamespace",
                element_vartype: RawSafeArrayVartype::I4,
                element_iid: None,
                ownership: RawSafeArrayOwnership::BorrowedInput,
                raw_method_shape: "drift",
                reason: "drift",
                citation: "test://drift",
            })
        });
        assert_open_namespace_override_rejects_drift(|method| {
            method.exact_contract = Some(RawExactMethodContract {
                kind: RawExactMethodContractKind::FixedCapacityBytes,
                declaring_namespace: "Tests",
                declaring_interface: "ITest",
                declaring_iid: IWBEM_SERVICES_IID,
                method_name: "OpenNamespace",
                vtable_index: 3,
                buffer_param_index: 0,
                capacity_param_index: 1,
                actual_length_param_index: None,
                discriminator_param_index: None,
                reserved_null_param_index: None,
                ownership_transfer_param_index: None,
                source_fingerprint: None,
                citation: "test://drift",
                reason: "drift",
            })
        });
        assert_open_namespace_override_rejects_drift(|method| {
            method
                .interface_replacement_contracts
                .push(RawInterfaceReplacementContract {
                    parameter_index: 3,
                    semantics: RawInterfaceReplacementSemantics::Unchanged,
                    evidence: RawEvidence::exact_registry(
                        "tests.replacement.drift.v1",
                        crate::contract_registry::ExactFamilyId::Ownership,
                        crate::contract_registry::ContractKind::Ownership,
                        "drift",
                        "test://drift",
                    ),
                })
        });
        assert_open_namespace_override_rejects_drift(|method| {
            method.exact_interface_output_call = Some(RawExactInterfaceOutputCallContract {
                source_fingerprint: "drift".into(),
                public_input_param_indices: vec![0],
                flags_param_index: 1,
                context_param_index: 2,
                synchronous_output_param_index: Some(3),
                semisynchronous_output_param_index: Some(4),
                synchronous_flags: 0,
                semisynchronous_flag_value: 0x10,
                flags_option_name: "lFlags".into(),
                synchronous_output_option_name: Some("workingNamespace".into()),
                semisynchronous_output_option_name: Some("result".into()),
                evidence: RawEvidence::exact_registry(
                    "tests.conditional-output.drift.v1",
                    crate::contract_registry::ExactFamilyId::ConditionalOutput,
                    crate::contract_registry::ContractKind::ConditionalOutput,
                    "drift",
                    "test://drift",
                ),
            })
        });
        assert_open_namespace_override_rejects_drift(|method| {
            method.safe_array_contract_error = Some("drift".into())
        });
        for index in [3, 4] {
            assert_open_namespace_override_rejects_drift(|method| {
                method.params[index].name.push_str("Drift")
            });
            assert_open_namespace_override_rejects_drift(|method| {
                method.params[index].typ.native_type = RawNativeType::U32
            });
            assert_open_namespace_override_rejects_drift(|method| {
                if let RawNativeType::Named { namespace, .. } =
                    &mut method.params[index].typ.native_type
                {
                    namespace.push_str(".Drift");
                }
            });
            assert_open_namespace_override_rejects_drift(|method| {
                if let RawNativeType::Named { name, .. } = &mut method.params[index].typ.native_type
                {
                    name.push_str("Drift");
                }
            });
            assert_open_namespace_override_rejects_drift(|method| {
                if let RawNativeType::Named { kind, .. } = &mut method.params[index].typ.native_type
                {
                    *kind = RawNamedKind::Struct;
                }
            });
            assert_open_namespace_override_rejects_drift(|method| {
                method.params[index].typ.pointer_depth += 1
            });
            assert_open_namespace_override_rejects_drift(|method| {
                method.params[index].typ.underlying = Some(Box::new(RawComType {
                    native_type: RawNativeType::U32,
                    underlying: None,
                    pointer_depth: 0,
                    constness: RawConstness::Unspecified,
                }))
            });
            assert_open_namespace_override_rejects_drift(|method| {
                method.params[index].typ.constness = RawConstness::Const
            });
            assert_open_namespace_override_rejects_drift(|method| {
                method.params[index].exact_interface_output =
                    Some(RawExactInterfaceOutputContract {
                        interface_iid: IWBEM_SERVICES_IID.into(),
                        argument_optional: true,
                        nullable_on_success: false,
                        evidence: RawEvidence::exact_registry(
                            "tests.output.drift.v1",
                            crate::contract_registry::ExactFamilyId::Ownership,
                            crate::contract_registry::ContractKind::Ownership,
                            "drift",
                            "test://drift",
                        ),
                    })
            });
            assert_open_namespace_override_rejects_drift(|method| {
                method.params[index].optional = !method.params[index].optional
            });
            assert_open_namespace_override_rejects_drift(|method| {
                method.params[index].direction = RawParamDirection::In
            });
            assert_open_namespace_override_rejects_drift(|method| {
                if let RawNativeType::Named { iid, .. } = &mut method.params[index].typ.native_type
                {
                    *iid = Some("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".into());
                }
            });
        }
    }

    #[test]
    fn safe_array_registry_matches_configured_win32_metadata() {
        let Ok(winmd) = std::env::var("DYNWINRT_WIN32_WINMD") else {
            return;
        };
        let index = crate::meta::load_index(&winmd).expect("configured Win32 metadata must load");
        let evidence = adapters::safearray::all_safe_array_evidence();
        let mut interfaces = std::collections::BTreeMap::new();
        for entry in evidence {
            interfaces
                .entry((entry.declaring_namespace, entry.declaring_interface))
                .or_insert_with(|| {
                    parse_com_interface_from_index(
                        &index,
                        entry.declaring_namespace,
                        entry.declaring_interface,
                    )
                    .unwrap()
                    .unwrap_or_else(|| {
                        panic!(
                            "{}.{} is missing",
                            entry.declaring_namespace, entry.declaring_interface
                        )
                    })
                });
        }
        for entry in evidence {
            let interface = &interfaces[&(entry.declaring_namespace, entry.declaring_interface)];
            let method = interface
                .raw_methods
                .as_ref()
                .unwrap()
                .iter()
                .find(|method| {
                    method.declaring_namespace == entry.declaring_namespace
                        && method.declaring_interface == entry.declaring_interface
                        && method
                            .declaring_iid
                            .eq_ignore_ascii_case(entry.declaring_iid)
                        && method.metadata_name == entry.method_name
                        && method.vtable_index == entry.vtable_index
                })
                .unwrap_or_else(|| {
                    panic!(
                        "{}.{}::{}@{} is missing",
                        entry.declaring_namespace,
                        entry.declaring_interface,
                        entry.method_name,
                        entry.vtable_index
                    )
                });
            assert!(
                method.safe_array_contract_error.is_none(),
                "{}.{}::{}@{}: {:?}",
                entry.declaring_namespace,
                entry.declaring_interface,
                entry.method_name,
                entry.vtable_index,
                method.safe_array_contract_error
            );
            assert_eq!(
                method
                    .params
                    .get(entry.parameter_index)
                    .and_then(|param| param.safe_array_evidence.as_ref()),
                Some(entry),
                "{}.{}::{}@{} parameter {}",
                entry.declaring_namespace,
                entry.declaring_interface,
                entry.method_name,
                entry.vtable_index,
                entry.parameter_index
            );
        }

        let entry = &evidence[0];
        let interface = &interfaces[&(entry.declaring_namespace, entry.declaring_interface)];
        let mut drifted = interface
            .raw_methods
            .as_ref()
            .unwrap()
            .iter()
            .find(|method| {
                method.declaring_namespace == entry.declaring_namespace
                    && method.declaring_interface == entry.declaring_interface
                    && method.metadata_name == entry.method_name
                    && method.vtable_index == entry.vtable_index
            })
            .unwrap()
            .clone();
        drifted.params[entry.parameter_index].typ.native_type = RawNativeType::U32;
        drifted.params[entry.parameter_index].safe_array_evidence = None;
        drifted.safe_array_contract_error = None;
        apply_safe_array_evidence(&mut drifted);
        assert!(
            drifted.safe_array_contract_error.is_some(),
            "registered SAFEARRAY type drift must fail closed"
        );
    }

    fn interface(name: &str, iid: &str, base_chain: &[&str]) -> ComInterfaceMeta {
        ComInterfaceMeta {
            interface: InterfaceMeta {
                name: name.into(),
                namespace: "Tests".into(),
                iid: iid.into(),
                ..Default::default()
            },
            base_offset: 3,
            is_iunknown_rooted: true,
            base_chain: base_chain.iter().map(|name| (*name).into()).collect(),
            base_iids: Vec::new(),
            coclass_clsid: None,
            coclass_name: None,
            own_methods_start: 3,
            referenced_enums: Vec::new(),
            raw_referenced_enums: None,
            raw_methods: None,
        }
    }

    #[test]
    fn coclass_primary_uses_inheritance_leaf_not_numeric_suffix() {
        let interfaces = vec![
            interface("IThing9", "1", &["IUnknown"]),
            interface("IThing", "2", &["IThing9", "IUnknown"]),
        ];

        let primary = select_primary_coclass_interface("Tests", "Thing", &interfaces).unwrap();
        assert_eq!(primary.interface.name, "IThing");
    }

    #[test]
    fn coclass_primary_rejects_unrelated_leaves() {
        let interfaces = vec![
            interface("IThing", "1", &["IUnknown"]),
            interface("IThing2", "2", &["IUnknown"]),
        ];

        let error = select_primary_coclass_interface("Tests", "Thing", &interfaces).unwrap_err();
        assert!(error.contains("multiple unrelated"));
    }

    #[test]
    fn unicode_pair_coclass_fallback_requires_exact_ansi_and_wide_interfaces() {
        use windows_metadata::{
            MethodCallAttributes, Signature, Type, TypeAttributes, Value, writer,
        };

        let build_winmd = |include_exact_w: bool| {
            let mut file = writer::File::new("UnicodePairTest");
            let value_type = file.TypeRef("System", "ValueType");
            let guid_attr = file.TypeRef("Windows.Win32.Foundation.Metadata", "GuidAttribute");
            let guid_ctor = file.MemberRef(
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
                writer::MemberRefParent::TypeRef(guid_attr),
            );
            let add_guid = |file: &mut writer::File, def: writer::HasAttribute, id: u32| {
                file.Attribute(
                    def,
                    writer::AttributeType::MemberRef(guid_ctor),
                    &[
                        Value::U32(id),
                        Value::U16(0x1111),
                        Value::U16(0x2222),
                        Value::U8(0x33),
                        Value::U8(0x44),
                        Value::U8(1),
                        Value::U8(2),
                        Value::U8(3),
                        Value::U8(4),
                        Value::U8(5),
                        Value::U8(6),
                    ]
                    .into_iter()
                    .map(|value| (String::new(), value))
                    .collect::<Vec<_>>(),
                );
            };

            let iunknown = file.TypeDef(
                "Windows.Win32.System.Com",
                "IUnknown",
                writer::TypeDefOrRef::default(),
                TypeAttributes::Public | TypeAttributes::Abstract | TypeAttributes::Interface,
            );
            add_guid(&mut file, writer::HasAttribute::TypeDef(iunknown), 0);

            let coclass = file.TypeDef(
                "Tests.Shell",
                "PairLink",
                writer::TypeDefOrRef::TypeRef(value_type),
                TypeAttributes::Public | TypeAttributes::SequentialLayout,
            );
            add_guid(&mut file, writer::HasAttribute::TypeDef(coclass), 0x100);

            let iunknown_ty = Type::named("Windows.Win32.System.Com", "IUnknown");
            let iface_a = file.TypeDef(
                "Tests.Shell",
                "IPairLinkA",
                writer::TypeDefOrRef::default(),
                TypeAttributes::Public | TypeAttributes::Abstract | TypeAttributes::Interface,
            );
            add_guid(&mut file, writer::HasAttribute::TypeDef(iface_a), 0x101);
            file.InterfaceImpl(iface_a, &iunknown_ty);

            if include_exact_w {
                let iface_w = file.TypeDef(
                    "Tests.Shell",
                    "IPairLinkW",
                    writer::TypeDefOrRef::default(),
                    TypeAttributes::Public | TypeAttributes::Abstract | TypeAttributes::Interface,
                );
                add_guid(&mut file, writer::HasAttribute::TypeDef(iface_w), 0x102);
                file.InterfaceImpl(iface_w, &iunknown_ty);

                let iface_w2 = file.TypeDef(
                    "Tests.Shell",
                    "IPairLinkW2",
                    writer::TypeDefOrRef::default(),
                    TypeAttributes::Public | TypeAttributes::Abstract | TypeAttributes::Interface,
                );
                add_guid(&mut file, writer::HasAttribute::TypeDef(iface_w2), 0x103);
                file.InterfaceImpl(iface_w2, &Type::named("Tests.Shell", "IPairLinkW"));
            } else {
                // Only IPairLinkA + IPairLinkW2 (no exact IPairLinkW): must fail closed.
                let iface_w2 = file.TypeDef(
                    "Tests.Shell",
                    "IPairLinkW2",
                    writer::TypeDefOrRef::default(),
                    TypeAttributes::Public | TypeAttributes::Abstract | TypeAttributes::Interface,
                );
                add_guid(&mut file, writer::HasAttribute::TypeDef(iface_w2), 0x103);
                file.InterfaceImpl(iface_w2, &iunknown_ty);
            }

            file.into_stream()
        };

        // Missing exact IPairLinkW must NOT match via IPairLinkW2 alone.
        let bytes_missing_w = build_winmd(false);
        let (session_missing_w, hash_missing_w) =
            ComMetadataSession::from_single_bytes(bytes_missing_w.clone()).unwrap();
        assert!(session_missing_w.has_sha256(&hash_missing_w));
        let err = parse_com_coclass_with_com_session(&session_missing_w, "Tests.Shell", "PairLink")
            .unwrap_err();
        assert!(err.contains("has no safely associated"), "{err}");

        // Exact IPairLinkA + IPairLinkW allows collecting the W family (including IPairLinkW2).
        let bytes_with_w = build_winmd(true);
        let (session_with_w, hash_with_w) =
            ComMetadataSession::from_single_bytes(bytes_with_w).unwrap();
        assert_ne!(hash_missing_w, hash_with_w);
        assert!(session_with_w.has_sha256(&hash_with_w));
        assert!(!session_with_w.has_sha256(&hash_missing_w));
        let coclass =
            parse_com_coclass_with_com_session(&session_with_w, "Tests.Shell", "PairLink")
                .unwrap()
                .expect("PairLink must resolve when exact IPairLinkA and IPairLinkW both exist");
        assert_eq!(coclass.primary_interface.interface.name, "IPairLinkW2");
    }

    #[test]
    fn in_out_is_com_only() {
        use windows_metadata::ParamAttributes;

        assert_eq!(
            classify_direction(ParamAttributes::In | ParamAttributes::Out, false),
            ParamDirection::InOut
        );
    }

    #[test]
    fn recognized_exact_contract_shape_drift_remains_fail_closed() {
        let Some(winmd) = std::env::var("DYNWINRT_WIN32_WINMD")
            .ok()
            .filter(|path| std::path::Path::new(path).exists())
        else {
            return;
        };
        let mut interface = parse_com_interface(
            &winmd,
            "Windows.Win32.Media.MediaFoundation",
            "IMFAttributes",
        )
        .unwrap()
        .unwrap();
        let raw_index = interface
            .raw_methods
            .as_ref()
            .unwrap()
            .iter()
            .position(|method| method.metadata_name == "GetBlob")
            .unwrap();
        let method_index = interface
            .interface
            .methods
            .iter()
            .position(|method| method.name == "GetBlob")
            .unwrap();
        let raw = &mut interface.raw_methods.as_mut().unwrap()[raw_index];
        raw.params.truncate(1);
        raw.exact_contract = None;
        let compatibility = &mut interface.interface.methods[method_index];
        apply_exact_method_contract(
            "Windows.Win32.Media.MediaFoundation",
            "IMFAttributes",
            "2cd2d921-c447-44a7-a13c-4adabfc247e3",
            compatibility,
            raw,
        );

        let contract = raw
            .exact_contract
            .as_ref()
            .expect("recognized method must retain fail-closed contract evidence");
        assert!(
            validate_exact_method_contract(
                "Windows.Win32.Media.MediaFoundation",
                "IMFAttributes",
                "2cd2d921-c447-44a7-a13c-4adabfc247e3",
                raw,
                contract,
            )
            .is_err()
        );
    }

    #[test]
    fn data_object_set_data_exact_contract_is_fingerprint_pinned() {
        let Some(winmd) = std::env::var("DYNWINRT_WIN32_WINMD")
            .ok()
            .filter(|path| std::path::Path::new(path).exists())
        else {
            return;
        };
        let interface = parse_com_interface(&winmd, "Windows.Win32.System.Com", "IDataObject")
            .unwrap()
            .unwrap();
        let raw = interface
            .raw_methods
            .as_ref()
            .unwrap()
            .iter()
            .find(|method| method.metadata_name == "SetData")
            .unwrap();
        let contract = raw.exact_contract.as_ref().unwrap();
        let mut source = raw.clone();
        source.exact_contract = None;
        assert_eq!(
            raw_method_fingerprint(&source),
            contract.source_fingerprint.unwrap()
        );
        validate_exact_method_contract(
            "Windows.Win32.System.Com",
            "IDataObject",
            "0000010e-0000-0000-c000-000000000046",
            raw,
            contract,
        )
        .unwrap();
    }

    #[test]
    fn endpoint_activation_contract_is_exact() {
        let Ok(winmd) = std::env::var("DYNWINRT_WIN32_WINMD") else {
            return;
        };
        let interface = parse_com_interface(&winmd, "Windows.Win32.Media.Audio", "IMMDevice")
            .unwrap()
            .unwrap();
        let method = interface
            .raw_methods
            .as_ref()
            .unwrap()
            .iter()
            .find(|method| method.metadata_name == "Activate")
            .unwrap();
        let contract = method.exact_contract.as_ref().unwrap_or_else(|| {
            panic!(
                "missing endpoint activation contract: {} ({})",
                raw_method_shape(method),
                raw_method_fingerprint(method)
            )
        });
        validate_exact_method_contract(
            "Windows.Win32.Media.Audio",
            "IMMDevice",
            &interface.interface.iid,
            method,
            contract,
        )
        .unwrap();
        let get_id = interface
            .raw_methods
            .as_ref()
            .unwrap()
            .iter()
            .find(|method| method.metadata_name == "GetId")
            .unwrap();
        assert!(
            !get_id.output_ownership_contracts.is_empty(),
            "missing GetId ownership: {} ({})",
            raw_method_shape(get_id),
            raw_method_fingerprint(get_id)
        );
    }

    #[test]
    fn audio_record_nullability_contracts_are_exact() {
        let Some(winmd) = std::env::var("DYNWINRT_WIN32_WINMD")
            .ok()
            .filter(|path| std::path::Path::new(path).exists())
        else {
            return;
        };
        let mut missing = Vec::new();
        for name in ["IMDSPDeviceControl", "IWMDMDeviceControl"] {
            let namespace = "Windows.Win32.Media.DeviceManager";
            let interface = parse_com_interface(&winmd, namespace, name)
                .unwrap()
                .unwrap();
            let raw = interface
                .raw_methods
                .as_ref()
                .unwrap()
                .iter()
                .find(|method| method.metadata_name == "Record")
                .unwrap();
            if let Some(contract) = &raw.exact_contract {
                assert_eq!(
                    contract.kind,
                    RawExactMethodContractKind::NullableAudioFormatInput
                );
                assert_eq!(contract.buffer_param_index, 0);
                validate_exact_method_contract(
                    namespace,
                    name,
                    &interface.interface.iid,
                    raw,
                    contract,
                )
                .unwrap();
            } else {
                missing.push(format!(
                    "{name} {}: {} ({})",
                    interface.interface.iid,
                    raw_method_shape(raw),
                    raw_method_fingerprint(raw)
                ));
            }
        }
        assert!(
            missing.is_empty(),
            "missing nullable Record evidence: {missing:#?}"
        );
    }

    #[test]
    fn audio_format_exact_contracts_are_fingerprint_pinned() {
        let Some(winmd) = std::env::var("DYNWINRT_WIN32_WINMD")
            .ok()
            .filter(|path| std::path::Path::new(path).exists())
        else {
            return;
        };
        let interface = parse_com_interface(&winmd, "Windows.Win32.Media.Audio", "IAudioClient3")
            .unwrap()
            .unwrap();
        let actual = interface
            .raw_methods
            .as_ref()
            .unwrap()
            .iter()
            .filter_map(|raw| {
                let contract = raw.exact_contract.as_ref()?;
                matches!(
                    contract.kind,
                    RawExactMethodContractKind::AudioFormatOwnedOutput
                        | RawExactMethodContractKind::AudioFormatSupport
                )
                .then(|| {
                    let mut source = raw.clone();
                    source.exact_contract = None;
                    (
                        raw.metadata_name.clone(),
                        raw_method_fingerprint(&source),
                        contract.source_fingerprint.unwrap().to_string(),
                    )
                })
            })
            .collect::<Vec<_>>();
        assert_eq!(
            actual
                .iter()
                .map(|(name, _, _)| name.as_str())
                .collect::<Vec<_>>(),
            [
                "IsFormatSupported",
                "GetMixFormat",
                "GetCurrentSharedModeEnginePeriod"
            ]
        );
        for (_, fingerprint, expected) in actual {
            assert_eq!(fingerprint, expected);
        }
        for raw in interface.raw_methods.as_ref().unwrap() {
            let Some(contract) = raw.exact_contract.as_ref().filter(|contract| {
                matches!(
                    contract.kind,
                    RawExactMethodContractKind::AudioFormatOwnedOutput
                        | RawExactMethodContractKind::AudioFormatSupport
                )
            }) else {
                continue;
            };
            if let Err(error) = validate_exact_method_contract(
                contract.declaring_namespace,
                contract.declaring_interface,
                contract.declaring_iid,
                raw,
                contract,
            ) {
                panic!("{error}: {}", raw_method_shape(raw));
            }
        }
        let mut drift = interface
            .raw_methods
            .as_ref()
            .unwrap()
            .iter()
            .find(|raw| raw.metadata_name == "IsFormatSupported")
            .unwrap()
            .clone();
        drift.params[2].optional = false;
        let contract = drift.exact_contract.clone().unwrap();
        assert!(
            validate_exact_method_contract(
                contract.declaring_namespace,
                contract.declaring_interface,
                contract.declaring_iid,
                &drift,
                &contract,
            )
            .is_err()
        );
    }

    #[test]
    fn storage_medium_contracts_pin_borrowing_and_canonical_results() {
        let Some(winmd) = std::env::var("DYNWINRT_WIN32_WINMD")
            .ok()
            .filter(|path| std::path::Path::new(path).exists())
        else {
            return;
        };
        let mut errors = Vec::new();
        for (namespace, name, method_name) in [
            ("Windows.Win32.System.Com", "IDataObject", "GetDataHere"),
            ("Windows.Win32.System.Ole", "IOleCache", "SetData"),
            ("Windows.Win32.System.Ole", "IOleCache2", "SetData"),
            (
                "Windows.Win32.System.Com",
                "IDataObject",
                "GetCanonicalFormatEtc",
            ),
        ] {
            let interface = parse_com_interface(&winmd, namespace, name)
                .unwrap()
                .unwrap();
            let method = interface
                .raw_methods
                .as_ref()
                .unwrap()
                .iter()
                .find(|method| method.metadata_name == method_name)
                .unwrap();
            let contract = method.exact_contract.as_ref().unwrap_or_else(|| {
                panic!(
                    "{name}.{method_name} is missing its exact storage-medium contract: {} ({})",
                    raw_method_shape(method),
                    raw_method_fingerprint(method),
                )
            });
            if let Err(error) = validate_exact_method_contract(
                namespace,
                name,
                &interface.interface.iid,
                method,
                contract,
            ) {
                errors.push(format!("{error}: {}", raw_method_shape(method)));
            }
            for mutation in 0..9 {
                let mut drift = method.clone();
                match mutation {
                    0 => drift.declaring_iid = "00000000-0000-0000-0000-000000000001".into(),
                    1 => drift.vtable_index += 1,
                    2 => drift.params[0].typ.pointer_depth += 1,
                    3 => drift.params[0].direction = RawParamDirection::InOut,
                    4 => drift.params[0].optional = true,
                    5 => drift.params[0].const_attribute = !drift.params[0].const_attribute,
                    6 => drift.params[1].typ.pointer_depth += 1,
                    7 => drift.params[1].optional = !drift.params[1].optional,
                    8 => drift.params[1].const_attribute = !drift.params[1].const_attribute,
                    _ => unreachable!(),
                }
                assert!(
                    validate_exact_method_contract(
                        namespace,
                        name,
                        &interface.interface.iid,
                        &drift,
                        contract,
                    )
                    .is_err(),
                    "{name}.{method_name} admitted contract mutation {mutation}"
                );
            }
        }
        assert!(errors.is_empty(), "{errors:#?}");
    }

    #[test]
    fn hstring_mapping_requires_the_canonical_namespace() {
        assert!(is_canonical_hstring_name(
            "Windows.Win32.System.WinRT",
            "HSTRING"
        ));
        assert!(!is_canonical_hstring_name("Contoso.Interop", "HSTRING"));
    }

    #[test]
    fn mixed_pointer_constness_fails_closed_as_unspecified() {
        let scalar = RawComType {
            native_type: RawNativeType::U8,
            underlying: None,
            pointer_depth: 0,
            constness: RawConstness::Unspecified,
        };
        let inner = add_raw_pointer(scalar, 1, RawConstness::Const);
        let mixed = add_raw_pointer(inner, 1, RawConstness::Mutable);

        assert_eq!(mixed.pointer_depth, 2);
        assert_eq!(mixed.constness, RawConstness::Mixed);
    }

    #[test]
    fn com_inheritance_requires_one_acyclic_bounded_base_chain() {
        let resolve = |graph: std::collections::BTreeMap<
            (&'static str, &'static str),
            Vec<(&'static str, &'static str, usize)>,
        >| {
            resolve_com_base_chain("Tests", "ILeaf", |namespace, name| {
                graph.get(&(namespace, name)).map(|bases| {
                    bases
                        .iter()
                        .map(|(namespace, name, count)| {
                            ((*namespace).into(), (*name).into(), *count)
                        })
                        .collect()
                })
            })
        };

        let valid = std::collections::BTreeMap::from([
            (("Tests", "ILeaf"), vec![("Tests", "IBase", 2)]),
            (
                ("Tests", "IBase"),
                vec![("Windows.Win32.System.Com", "IUnknown", 0)],
            ),
        ]);
        let (iunknown, slot, chain) = resolve(valid).unwrap();
        assert!(iunknown);
        assert_eq!(slot, 3);
        assert_eq!(chain[0].1, "IBase");

        let multiple = std::collections::BTreeMap::from([(
            ("Tests", "ILeaf"),
            vec![("Tests", "IBase", 2), ("Tests", "ISecond", 1)],
        )]);
        assert!(resolve(multiple).is_none());

        let cyclic = std::collections::BTreeMap::from([
            (("Tests", "ILeaf"), vec![("Tests", "IBase", 2)]),
            (("Tests", "IBase"), vec![("Tests", "ILeaf", 1)]),
        ]);
        assert!(resolve(cyclic).is_none());

        let mut deep = std::collections::BTreeMap::new();
        deep.insert(("Tests", "ILeaf"), vec![("Tests", "I0", 1)]);
        for index in 0..32 {
            let current: &'static str = Box::leak(format!("I{index}").into_boxed_str());
            let next: &'static str = Box::leak(format!("I{}", index + 1).into_boxed_str());
            deep.insert(("Tests", current), vec![("Tests", next, 1)]);
        }
        assert!(resolve(deep).is_none());
    }

    #[test]
    fn only_terminated_character_pointer_aliases_are_strings() {
        let named = |name: &str| RawComType {
            native_type: RawNativeType::Named {
                namespace: "Windows.Win32.Foundation".into(),
                name: name.into(),
                kind: RawNamedKind::Struct,
                iid: None,
                layout: None,
            },
            underlying: None,
            pointer_depth: 1,
            constness: RawConstness::Const,
        };
        for name in [
            "PWSTR", "PCWSTR", "LPWSTR", "LPCWSTR", "PSTR", "PCSTR", "LPSTR", "LPCSTR",
        ] {
            assert!(
                classify_raw_string_pointer_array(&named(name), RawParamDirection::In, None)
                    .is_some(),
                "{name}"
            );
        }
        for name in ["PWCHAR", "PCWCHAR", "LPWCH", "LPCWCH", "LPCH", "LPCCH"] {
            assert!(
                classify_raw_string_pointer_array(&named(name), RawParamDirection::In, None)
                    .is_none(),
                "{name}"
            );
        }
    }

    #[test]
    fn enumerator_contracts_require_exact_registered_identity() {
        let Ok(winmd) = std::env::var("DYNWINRT_WIN32_WINMD") else {
            return;
        };
        for (namespace, name) in [
            ("Windows.Win32.System.Com", "IEnumGUID"),
            ("Windows.Win32.System.Com", "IEnumConnectionPoints"),
            ("Windows.Win32.System.Ole", "IEnumVARIANT"),
            ("Windows.Win32.System.Com", "IEnumString"),
            ("Windows.Win32.System.Com", "IEnumUnknown"),
            ("Windows.Win32.Storage.VirtualDiskService", "IEnumVdsObject"),
            ("Windows.Win32.System.Com.Events", "IEnumEventObject"),
            ("Windows.Win32.UI.TextServices", "IEnumITfCompositionView"),
        ] {
            let interface = parse_com_interface(&winmd, namespace, name)
                .unwrap()
                .unwrap_or_else(|| panic!("{namespace}.{name} is missing"));
            let next = interface
                .raw_methods
                .as_ref()
                .unwrap()
                .iter()
                .find(|method| {
                    method.declaring_namespace == namespace
                        && method.declaring_interface == name
                        && method.metadata_name == "Next"
                })
                .unwrap_or_else(|| panic!("{namespace}.{name}::Next is missing"));
            assert!(
                next.enumerator_next.is_some(),
                "{namespace}.{name}: slot={}, element={:?}",
                next.vtable_index,
                next.params[1].typ
            );
        }

        let unknown = parse_com_interface(&winmd, "Windows.Win32.System.Com", "IEnumUnknown")
            .unwrap()
            .unwrap();
        let next = unknown
            .raw_methods
            .as_ref()
            .unwrap()
            .iter()
            .find(|method| method.metadata_name == "Next")
            .unwrap();
        assert!(
            known_enumerator_next_override(
                "Windows.Win32.System.Com",
                "IEnumUnknown",
                "ffffffff-ffff-ffff-ffff-ffffffffffff",
                "Next",
                next.vtable_index,
                &next.params,
                &next.return_type,
            )
            .is_none()
        );
        assert!(
            known_enumerator_next_override(
                "Contoso",
                "IEnumUnknown",
                &unknown.interface.iid,
                "Next",
                next.vtable_index,
                &next.params,
                &next.return_type,
            )
            .is_none()
        );
        assert!(
            known_enumerator_next_override(
                "Windows.Win32.System.Com",
                "IEnumUnknown",
                &unknown.interface.iid,
                "Next",
                next.vtable_index + 1,
                &next.params,
                &next.return_type,
            )
            .is_none()
        );
        let mut element_drift = next.params.clone();
        {
            let RawNativeType::Named { name, .. } = &mut element_drift[1].typ.native_type else {
                panic!("IEnumUnknown must expose a named IUnknown element");
            };
            *name = "INotUnknown".into();
        }
        assert!(
            known_enumerator_next_override(
                "Windows.Win32.System.Com",
                "IEnumUnknown",
                &unknown.interface.iid,
                "Next",
                next.vtable_index,
                &element_drift,
                &next.return_type,
            )
            .is_none()
        );
        {
            let RawNativeType::Named { name, iid, .. } = &mut element_drift[1].typ.native_type
            else {
                unreachable!()
            };
            *name = "IUnknown".into();
            *iid = Some("ffffffff-ffff-ffff-ffff-ffffffffffff".into());
        }
        assert!(
            known_enumerator_next_override(
                "Windows.Win32.System.Com",
                "IEnumUnknown",
                &unknown.interface.iid,
                "Next",
                next.vtable_index,
                &element_drift,
                &next.return_type,
            )
            .is_none()
        );
        let mut signature_drift = next.params.clone();
        signature_drift[2].direction = RawParamDirection::In;
        assert!(
            known_enumerator_next_override(
                "Windows.Win32.System.Com",
                "IEnumUnknown",
                &unknown.interface.iid,
                "Next",
                next.vtable_index,
                &signature_drift,
                &next.return_type,
            )
            .is_none()
        );

        let mut identity_drift = next.clone();
        identity_drift.declaring_iid = "ffffffff-ffff-ffff-ffff-ffffffffffff".into();
        assert!(validate_attached_enumerator_evidence(&identity_drift).is_err());

        let mut slot_drift = next.clone();
        slot_drift.vtable_index += 1;
        assert!(validate_attached_enumerator_evidence(&slot_drift).is_err());

        let mut element_iid_drift = next.clone();
        let RawNativeType::Named { iid, .. } = &mut element_iid_drift.params[1].typ.native_type
        else {
            unreachable!()
        };
        *iid = Some("ffffffff-ffff-ffff-ffff-ffffffffffff".into());
        assert!(validate_attached_enumerator_evidence(&element_iid_drift).is_err());

        for (namespace, name) in [
            ("Windows.Win32.System.WindowsSync", "IEnumItemIds"),
            ("Windows.Win32.Web.MsHtml", "IEnumPrivacyRecords"),
        ] {
            let unregistered = parse_com_interface(&winmd, namespace, name)
                .unwrap()
                .unwrap();
            let next = unregistered
                .raw_methods
                .as_ref()
                .unwrap()
                .iter()
                .find(|method| method.declaring_interface == name && method.metadata_name == "Next")
                .unwrap();
            assert!(next.enumerator_next.is_none(), "{namespace}.{name}");
            assert!(
                validate_attached_enumerator_evidence(next).is_err(),
                "{namespace}.{name}"
            );
        }
    }

    #[test]
    fn callee_array_contracts_reject_drift_before_projection() {
        let Ok(winmd) = std::env::var("DYNWINRT_WIN32_WINMD") else {
            return;
        };
        let index = crate::meta::load_index(&winmd).unwrap();
        for (ns, name, slot) in [
            ("UI.Accessibility", "IUIAutomation6", 43),
            ("UI.Accessibility", "IUIAutomation6", 46),
            ("UI.Accessibility", "IUIAutomationAndCondition", 4),
            ("UI.Accessibility", "IUIAutomationOrCondition", 4),
            ("System.TaskScheduler", "IRegisteredTask", 24),
        ] {
            let iface =
                parse_com_interface_from_index(&index, &format!("Windows.Win32.{ns}"), name)
                    .unwrap()
                    .unwrap();
            let raw = iface
                .raw_methods
                .unwrap()
                .into_iter()
                .find(|m| m.vtable_index == slot)
                .unwrap();
            let array = automation::lookup(&raw)
                .unwrap()
                .unwrap()
                .callee_array
                .unwrap();
            let mut changed = raw.clone();
            changed.params[array.buffer].typ.pointer_depth -= 1;
            assert!(automation::lookup(&changed).is_err());
            let mut changed = raw.clone();
            changed.params[array.count].direction = RawParamDirection::In;
            assert!(automation::lookup(&changed).is_err());
            let mut changed = raw;
            changed.declaring_iid = "00000000-0000-0000-c000-000000000046".into();
            assert!(automation::lookup(&changed).is_err());
        }
    }

    #[test]
    fn timed_enumerator_and_caller_array_evidence_reject_drift() {
        let Ok(winmd) = std::env::var("DYNWINRT_WIN32_WINMD") else {
            return;
        };
        let index = crate::meta::load_index(&winmd).unwrap();
        let method = |ns, name, slot| {
            parse_com_interface_from_index(&index, ns, name)
                .unwrap()
                .unwrap()
                .raw_methods
                .unwrap()
                .into_iter()
                .find(|m| m.vtable_index == slot)
                .unwrap()
        };
        let mut next = method("Windows.Win32.System.Wmi", "IEnumWbemClassObject", 4);
        validate_migrated_source_shape(&next).unwrap();
        next.params[0].typ.native_type = RawNativeType::U32;
        assert!(validate_migrated_source_shape(&next).is_err());
        let mut skip = method("Windows.Win32.Devices.Tapi", "IEnumAddress", 5);
        validate_migrated_source_shape(&skip).unwrap();
        skip.semantic_hresult = None;
        assert!(validate_migrated_source_shape(&skip).is_err());
        let mut getter = method(
            "Windows.Win32.Graphics.Direct2D",
            "ID2D1GradientStopCollection1",
            5,
        );
        assert_eq!(caller_array_contract(&getter).unwrap().buffer, 0);
        getter.params[1].direction = RawParamDirection::InOut;
        assert!(caller_array_contract(&getter).is_none());
        assert!(validate_migrated_source_shape(&getter).is_err());
        let mut colors = method("Windows.Win32.Graphics.Imaging", "IWICPalette", 9);
        colors.params[1].native_array = None;
        assert!(validate_migrated_source_shape(&colors).is_err());
    }

    #[test]
    fn registered_enumerator_contracts_match_win32_metadata() {
        let Ok(winmd) = std::env::var("DYNWINRT_WIN32_WINMD") else {
            return;
        };
        let index = crate::meta::load_index(&winmd).unwrap();
        let mut failures = Vec::new();
        for contract in adapters::enumerator::contracts() {
            let Some(interface) = parse_com_interface_from_index(
                &index,
                contract.interface_namespace,
                contract.interface_name,
            )
            .unwrap() else {
                failures.push(format!(
                    "{}.{} is missing",
                    contract.interface_namespace, contract.interface_name
                ));
                continue;
            };
            let next = interface
                .raw_methods
                .as_ref()
                .unwrap()
                .iter()
                .find(|method| {
                    method.declaring_namespace == contract.interface_namespace
                        && method.declaring_interface == contract.interface_name
                        && method.metadata_name == "Next"
                });
            match next {
                Some(next) if next.enumerator_next.is_some() => {}
                Some(next) => failures.push(format!(
                    "{}.{} slot={} element={:?}",
                    contract.interface_namespace,
                    contract.interface_name,
                    next.vtable_index,
                    next.params.get(1).map(|param| &param.typ)
                )),
                None => failures.push(format!(
                    "{}.{}::Next is missing",
                    contract.interface_namespace, contract.interface_name
                )),
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn item_id_list_double_pointer_uses_cotaskmem_ownership() {
        let typ = windows_metadata::Type::PtrMut(
            Box::new(windows_metadata::Type::named(
                "Windows.Win32.UI.Shell.Common",
                "ITEMIDLIST",
            )),
            2,
        );
        assert_eq!(
            known_free_with(
                "Windows.Win32.UI.Shell",
                "IShellLinkW",
                "GetIDList",
                &typ,
                &ParamDirection::Out
            )
            .as_deref(),
            Some("CoTaskMemFree")
        );
    }

    #[test]
    fn exact_output_ownership_registry_attaches_and_fails_closed_on_drift() {
        let Ok(winmd) = std::env::var("DYNWINRT_WIN32_WINMD") else {
            return;
        };
        let hash = format!(
            "{:X}",
            Sha256::digest(std::fs::read(&winmd).expect("configured metadata must be readable"))
        );
        if hash != crate::codegen::com::capability::OFFICIAL_METADATA_SHA256 {
            return;
        }
        let interface =
            parse_com_interface(&winmd, "Windows.Win32.Media.Audio", "IAudioSessionControl")
                .unwrap()
                .expect("configured metadata must contain IAudioSessionControl");
        let method_index = interface
            .raw_methods
            .as_ref()
            .unwrap()
            .iter()
            .position(|method| method.metadata_name == "GetDisplayName")
            .unwrap();
        let method = &interface.raw_methods.as_ref().unwrap()[method_index];
        let parameter_index = method
            .params
            .iter()
            .position(|parameter| parameter.name == "pRetVal")
            .unwrap();
        let ownership = method
            .output_ownership_contracts
            .iter()
            .find(|contract| contract.parameter_index == parameter_index)
            .expect("exact output ownership must be attached");
        assert_eq!(
            method.params[parameter_index]
                .free_with
                .as_ref()
                .map(|free_with| free_with.function.as_str()),
            Some("CoTaskMemFree")
        );
        let RawEvidence::ExactRegistry {
            entry_id,
            family_id,
            contract_kind,
            citation,
            ..
        } = &ownership.evidence
        else {
            panic!("output ownership must retain exact provenance");
        };
        assert_eq!(
            *family_id,
            crate::contract_registry::ExactFamilyId::Ownership
        );
        assert_eq!(
            *contract_kind,
            crate::contract_registry::ContractKind::Ownership
        );
        assert!(entry_id.contains("iaudiosessioncontrol"));
        assert!(citation.contains("learn.microsoft.com"));

        let mut baseline = method.clone();
        baseline.params[parameter_index].free_with = None;
        baseline.output_ownership_contracts.clear();
        assert_eq!(
            raw_method_fingerprint(&baseline),
            ownership.source_fingerprint
        );

        baseline.params[parameter_index].name.push_str("Drift");
        let mut compatibility = interface.interface.methods[method_index].clone();
        compatibility
            .owned_outputs
            .retain(|output| output.param_index != parameter_index);
        assert!(!apply_exact_output_ownership_contracts(
            &mut compatibility,
            &mut baseline
        ));
        assert!(baseline.params[parameter_index].free_with.is_none());
        assert!(baseline.output_ownership_contracts.is_empty());
    }

    #[test]
    fn bstr_array_does_not_claim_scalar_sysfree_ownership() {
        let typ = windows_metadata::Type::PtrMut(
            Box::new(windows_metadata::Type::named(
                "Windows.Win32.Foundation",
                "BSTR",
            )),
            2,
        );
        assert_eq!(
            known_free_with("", "", "", &typ, &ParamDirection::Out),
            None
        );
    }

    #[test]
    fn documented_shell_wide_string_outputs_use_cotaskmem() {
        let typ = windows_metadata::Type::PtrMut(
            Box::new(windows_metadata::Type::named(
                "Windows.Win32.Foundation",
                "PWSTR",
            )),
            1,
        );
        for (interface, method) in [
            ("IShellItem", "GetDisplayName"),
            ("IFileDialog", "GetFileName"),
        ] {
            assert_eq!(
                known_free_with(
                    "Windows.Win32.UI.Shell",
                    interface,
                    method,
                    &typ,
                    &ParamDirection::Out
                )
                .as_deref(),
                Some("CoTaskMemFree")
            );
        }
        assert_eq!(
            known_free_with(
                "Windows.Win32.System.Com",
                "IPersistFile",
                "GetCurFile",
                &typ,
                &ParamDirection::Out
            )
            .as_deref(),
            Some("CoTaskMemFree")
        );
    }

    #[test]
    fn documented_get_cur_file_hresult_is_semantic() {
        assert!(is_known_semantic_hresult(
            "Windows.Win32.System.Com",
            "IPersistFile",
            "GetCurFile"
        ));
        assert!(!is_known_semantic_hresult(
            "Windows.Win32.System.Com",
            "IPersistFile",
            "Load"
        ));
    }

    #[test]
    fn com_metadata_session_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<ComMetadataSession>();
    }

    #[test]
    fn com_metadata_session_lazy_sha256_preserves_single_snapshot_provenance() {
        use windows_metadata::{Type, TypeAttributes, writer};

        let mut file = writer::File::new("LazyHashSnapshot.winmd");
        let iunknown_ty = Type::named("Windows.Win32.System.Com", "IUnknown");
        let iface = file.TypeDef(
            "Tests.LazyHash",
            "ISnapshot",
            writer::TypeDefOrRef::default(),
            TypeAttributes::Public | TypeAttributes::Abstract | TypeAttributes::Interface,
        );
        file.InterfaceImpl(iface, &iunknown_ty);
        let original_bytes = file.into_stream();
        let expected_sha256 = format!("{:X}", Sha256::digest(&original_bytes));

        let temp_path = std::env::temp_dir().join(format!(
            "dynwinrt_lazy_sha256_{}_{}.winmd",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(&temp_path, &original_bytes).expect("write temp winmd");

        let session =
            ComMetadataSession::open(temp_path.to_str().unwrap()).expect("open ComMetadataSession");
        // SHA-256 must NOT be eagerly computed on open().
        assert!(
            session.files.get().is_none(),
            "ComMetadataSession::open must compute SHA-256 lazily"
        );

        // Mutate and remove the on-disk file before requesting the hash.
        std::fs::write(&temp_path, b"corrupted-after-open").expect("mutate temp winmd");
        let _ = std::fs::remove_file(&temp_path);

        assert!(session.has_sha256(&expected_sha256));
        assert_eq!(session.files().len(), 1);
        assert_eq!(session.files()[0].sha256, expected_sha256);
        assert!(
            session.raw_files.lock().unwrap().is_none(),
            "snapshot byte buffers should be released once hashed"
        );
    }

    #[test]
    fn com_metadata_session_caches_and_namespace_index_match_uncached_parsing() {
        use windows_metadata::{FieldAttributes, Type, TypeAttributes, writer};

        let mut file = writer::File::new("CachedCom.winmd");
        let value_type = file.TypeRef("System", "ValueType");
        let guid_attr_type = file.TypeRef("Windows.Win32.Foundation.Metadata", "GuidAttribute");
        let guid_ctor = file.MemberRef(
            ".ctor",
            &windows_metadata::Signature {
                flags: windows_metadata::MethodCallAttributes::HASTHIS,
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
            writer::MemberRefParent::TypeRef(guid_attr_type),
        );
        let add_guid = |file: &mut writer::File, target: writer::HasAttribute, id: u32| {
            file.Attribute(
                target,
                writer::AttributeType::MemberRef(guid_ctor),
                &[
                    (String::new(), windows_metadata::Value::U32(id)),
                    (String::new(), windows_metadata::Value::U16(0)),
                    (String::new(), windows_metadata::Value::U16(0)),
                    (String::new(), windows_metadata::Value::U8(0)),
                    (String::new(), windows_metadata::Value::U8(0)),
                    (String::new(), windows_metadata::Value::U8(0)),
                    (String::new(), windows_metadata::Value::U8(0)),
                    (String::new(), windows_metadata::Value::U8(0)),
                    (String::new(), windows_metadata::Value::U8(0)),
                    (String::new(), windows_metadata::Value::U8(0)),
                    (String::new(), windows_metadata::Value::U8(0)),
                ],
            );
        };

        let point = file.TypeDef(
            "Tests.Cache",
            "POINT",
            writer::TypeDefOrRef::TypeRef(value_type),
            TypeAttributes::Public | TypeAttributes::SequentialLayout,
        );
        file.Field("x", &Type::I32, FieldAttributes::Public);
        file.Field("y", &Type::I32, FieldAttributes::Public);
        let _ = point;

        let iunknown_ty = Type::named("Windows.Win32.System.Com", "IUnknown");
        let base_iface = file.TypeDef(
            "Tests.Cache",
            "IWidget",
            writer::TypeDefOrRef::default(),
            TypeAttributes::Public | TypeAttributes::Abstract | TypeAttributes::Interface,
        );
        add_guid(&mut file, writer::HasAttribute::TypeDef(base_iface), 0x201);
        file.InterfaceImpl(base_iface, &iunknown_ty);
        file.MethodDef(
            "GetPoint",
            &windows_metadata::Signature {
                flags: windows_metadata::MethodCallAttributes::HASTHIS,
                return_type: Type::I32,
                types: vec![Type::PtrMut(
                    Box::new(Type::named("Tests.Cache", "POINT")),
                    1,
                )],
            },
            windows_metadata::MethodAttributes::Public
                | windows_metadata::MethodAttributes::Abstract,
            Default::default(),
        );
        file.Param("pt", 1, windows_metadata::ParamAttributes::Out);

        let derived_iface = file.TypeDef(
            "Tests.Cache",
            "IWidget2",
            writer::TypeDefOrRef::default(),
            TypeAttributes::Public | TypeAttributes::Abstract | TypeAttributes::Interface,
        );
        add_guid(
            &mut file,
            writer::HasAttribute::TypeDef(derived_iface),
            0x202,
        );
        file.InterfaceImpl(derived_iface, &Type::named("Tests.Cache", "IWidget"));
        file.MethodDef(
            "Reset",
            &windows_metadata::Signature {
                flags: windows_metadata::MethodCallAttributes::HASTHIS,
                return_type: Type::I32,
                types: vec![],
            },
            windows_metadata::MethodAttributes::Public
                | windows_metadata::MethodAttributes::Abstract,
            Default::default(),
        );

        let coclass = file.TypeDef(
            "Tests.Cache",
            "Widget",
            writer::TypeDefOrRef::TypeRef(value_type),
            TypeAttributes::Public,
        );
        add_guid(&mut file, writer::HasAttribute::TypeDef(coclass), 0x203);

        let (session, _) = ComMetadataSession::from_single_bytes(file.into_stream()).unwrap();
        let cached_derived =
            parse_com_interface_with_com_session(&session, "Tests.Cache", "IWidget2")
                .unwrap()
                .unwrap();
        let uncached_derived =
            parse_com_interface_from_index(session.index(), "Tests.Cache", "IWidget2")
                .unwrap()
                .unwrap();
        assert_eq!(cached_derived.interface.iid, uncached_derived.interface.iid);
        assert_eq!(cached_derived.base_chain, uncached_derived.base_chain);
        assert_eq!(cached_derived.raw_methods, uncached_derived.raw_methods);
        assert!(session.caches.interface_methods.read().unwrap().len() >= 2);
        assert!(!session.caches.raw_named_types.read().unwrap().is_empty());

        let cached_coclass = parse_com_coclass_with_com_session(&session, "Tests.Cache", "Widget")
            .unwrap()
            .unwrap();
        let uncached_coclass = parse_com_coclass_from_ctx(
            ComParseContext::uncached(session.index()),
            "Tests.Cache",
            "Widget",
        )
        .unwrap()
        .unwrap();
        assert_eq!(cached_coclass.clsid, uncached_coclass.clsid);
        assert_eq!(
            cached_coclass.primary_interface.interface.name,
            uncached_coclass.primary_interface.interface.name
        );
        assert_eq!(
            cached_coclass.primary_interface.raw_methods,
            uncached_coclass.primary_interface.raw_methods
        );
        assert!(
            session.by_namespace.get().is_some(),
            "coclass resolution should populate lazy namespace buckets"
        );
    }

    #[test]
    fn com_metadata_session_cached_parse_matches_uncached_on_configured_win32_winmd() {
        let Some(winmd) = std::env::var("DYNWINRT_WIN32_WINMD")
            .ok()
            .filter(|path| std::path::Path::new(path).exists())
        else {
            return;
        };
        let session = ComMetadataSession::open(&winmd).expect("open Win32 metadata");
        assert!(session.files.get().is_none());

        for (ns, name) in [
            ("Windows.Win32.System.Com", "IStream"),
            ("Windows.Win32.System.Com", "IDataObject"),
            ("Windows.Win32.Media.Audio", "IAudioClient3"),
            ("Windows.Win32.UI.Shell", "IShellLinkW"),
        ] {
            let cached = parse_com_interface_with_com_session(&session, ns, name)
                .unwrap()
                .unwrap();
            let uncached = parse_com_interface_from_index(session.index(), ns, name)
                .unwrap()
                .unwrap();
            assert_eq!(cached.interface.iid, uncached.interface.iid, "{ns}.{name}");
            assert_eq!(cached.base_chain, uncached.base_chain, "{ns}.{name}");
            assert_eq!(cached.base_iids, uncached.base_iids, "{ns}.{name}");
            assert_eq!(cached.coclass_clsid, uncached.coclass_clsid, "{ns}.{name}");
            assert_eq!(
                cached.own_methods_start, uncached.own_methods_start,
                "{ns}.{name}"
            );
            assert_eq!(cached.raw_methods, uncached.raw_methods, "{ns}.{name}");
        }

        let cached_shelllink =
            parse_com_coclass_with_com_session(&session, "Windows.Win32.UI.Shell", "ShellLink")
                .unwrap()
                .unwrap();
        let uncached_shelllink = parse_com_coclass_from_ctx(
            ComParseContext::uncached(session.index()),
            "Windows.Win32.UI.Shell",
            "ShellLink",
        )
        .unwrap()
        .unwrap();
        assert_eq!(cached_shelllink.clsid, uncached_shelllink.clsid);
        assert_eq!(
            cached_shelllink.primary_interface.raw_methods,
            uncached_shelllink.primary_interface.raw_methods
        );
        assert_eq!(
            cached_shelllink.associated_interfaces.len(),
            uncached_shelllink.associated_interfaces.len()
        );
        // Parsing interfaces and coclasses must not trigger SHA-256 hashing.
        assert!(session.files.get().is_none());
    }

    #[test]
    fn bulk_com_parse_skips_open_generic_interfaces_without_panicking() {
        use windows_metadata::{
            GenericParamAttributes, MethodAttributes, MethodCallAttributes, Signature, Type,
            TypeAttributes, TypeName, writer,
        };

        let mut file = writer::File::new("MixedGenericCom.winmd");
        let guid_attr_type = file.TypeRef("Windows.Win32.Foundation.Metadata", "GuidAttribute");
        let guid_ctor = file.MemberRef(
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
            writer::MemberRefParent::TypeRef(guid_attr_type),
        );
        let add_guid = |file: &mut writer::File, target: writer::HasAttribute, id: u32| {
            file.Attribute(
                target,
                writer::AttributeType::MemberRef(guid_ctor),
                &[
                    (String::new(), windows_metadata::Value::U32(id)),
                    (String::new(), windows_metadata::Value::U16(0)),
                    (String::new(), windows_metadata::Value::U16(0)),
                    (String::new(), windows_metadata::Value::U8(0)),
                    (String::new(), windows_metadata::Value::U8(0)),
                    (String::new(), windows_metadata::Value::U8(0)),
                    (String::new(), windows_metadata::Value::U8(0)),
                    (String::new(), windows_metadata::Value::U8(0)),
                    (String::new(), windows_metadata::Value::U8(0)),
                    (String::new(), windows_metadata::Value::U8(0)),
                    (String::new(), windows_metadata::Value::U8(0)),
                ],
            );
        };

        // Open generic interfaces `IParent<T>` and `IChild<T> : IParent<T>` (mirrors
        // WinRT's `IVector<T> : IIterable<T>` whose InterfaceImpl uses ELEMENT_TYPE_VAR).
        let parent_generic = file.TypeDef(
            "Tests.Mixed",
            "IParent`1",
            writer::TypeDefOrRef::default(),
            TypeAttributes::Public
                | TypeAttributes::Abstract
                | TypeAttributes::Interface
                | TypeAttributes::WindowsRuntime,
        );
        file.GenericParam(
            "T",
            writer::TypeOrMethodDef::TypeDef(parent_generic),
            0,
            GenericParamAttributes::default(),
        );

        let child_generic = file.TypeDef(
            "Tests.Mixed",
            "IChild`1",
            writer::TypeDefOrRef::default(),
            TypeAttributes::Public
                | TypeAttributes::Abstract
                | TypeAttributes::Interface
                | TypeAttributes::WindowsRuntime,
        );
        file.GenericParam(
            "T",
            writer::TypeOrMethodDef::TypeDef(child_generic),
            0,
            GenericParamAttributes::default(),
        );
        file.InterfaceImpl(
            child_generic,
            &Type::Name(TypeName {
                namespace: "Tests.Mixed".into(),
                name: "IParent`1".into(),
                generics: vec![Type::Generic(0)],
            }),
        );

        // Normal IUnknown-rooted Classic COM base + derived interfaces in the same metadata set.
        let iunknown_ty = Type::named("Windows.Win32.System.Com", "IUnknown");
        let base_com = file.TypeDef(
            "Tests.Mixed",
            "IBaseCom",
            writer::TypeDefOrRef::default(),
            TypeAttributes::Public | TypeAttributes::Abstract | TypeAttributes::Interface,
        );
        add_guid(&mut file, writer::HasAttribute::TypeDef(base_com), 0x301);
        file.InterfaceImpl(base_com, &iunknown_ty);
        file.MethodDef(
            "Ping",
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: Type::I32,
                types: vec![],
            },
            MethodAttributes::Public | MethodAttributes::Abstract,
            Default::default(),
        );

        let derived_com = file.TypeDef(
            "Tests.Mixed",
            "IDerivedCom",
            writer::TypeDefOrRef::default(),
            TypeAttributes::Public | TypeAttributes::Abstract | TypeAttributes::Interface,
        );
        add_guid(&mut file, writer::HasAttribute::TypeDef(derived_com), 0x302);
        file.InterfaceImpl(derived_com, &Type::named("Tests.Mixed", "IBaseCom"));
        file.MethodDef(
            "Pong",
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: Type::I32,
                types: vec![],
            },
            MethodAttributes::Public | MethodAttributes::Abstract,
            Default::default(),
        );

        let (session, _) = ComMetadataSession::from_single_bytes(file.into_stream()).unwrap();

        // Bulk parse must not panic on `IChild<T> : IParent<T>` and must return exact COM interfaces.
        let mut parsed = parse_all_com_interfaces_with_com_session(&session).unwrap();
        parsed.sort_by(|left, right| left.interface.name.cmp(&right.interface.name));
        let names: Vec<&str> = parsed.iter().map(|i| i.interface.name.as_str()).collect();
        assert_eq!(names, vec!["IBaseCom", "IDerivedCom"]);

        for interface in &parsed {
            let uncached = parse_com_interface_from_index(
                session.index(),
                &interface.interface.namespace,
                &interface.interface.name,
            )
            .unwrap()
            .expect("uncached parse");
            assert_eq!(interface.interface.iid, uncached.interface.iid);
            assert_eq!(interface.base_chain, uncached.base_chain);
            assert_eq!(interface.raw_methods, uncached.raw_methods);
        }

        // Direct lookups of open generic interfaces (with or without arity suffix) must also fail closed without panicking.
        assert!(
            parse_com_interface_with_com_session(&session, "Tests.Mixed", "IChild`1")
                .unwrap()
                .is_none()
        );
        assert!(
            parse_com_interface_with_com_session(&session, "Tests.Mixed", "IChild")
                .unwrap()
                .is_none()
        );
        assert!(
            parse_com_interface_with_com_session(&session, "Tests.Mixed", "IParent")
                .unwrap()
                .is_none()
        );

        // Base interface methods should be lazily cached after parsing derived COM interface.
        assert!(!session.caches.interface_methods.read().unwrap().is_empty());

        // Single-threaded vs multi-threaded bulk parse must produce identical ordered output.
        let serial = parse_all_com_interfaces_from_ctx_with_workers(session.ctx(), 1).unwrap();
        let parallel = parse_all_com_interfaces_from_ctx_with_workers(session.ctx(), 4).unwrap();
        assert_eq!(serial.len(), parallel.len());
        for (left, right) in serial.iter().zip(parallel.iter()) {
            assert_eq!(left.interface.namespace, right.interface.namespace);
            assert_eq!(left.interface.name, right.interface.name);
            assert_eq!(left.interface.iid, right.interface.iid);
            assert_eq!(left.base_chain, right.base_chain);
            assert_eq!(left.raw_methods, right.raw_methods);
        }
    }

    #[test]
    fn extract_iid_cached_and_coclass_fail_closed_on_malformed_and_conflicting_guid() {
        use windows_metadata::{
            MethodCallAttributes, Signature, Type, TypeAttributes, Value, writer,
        };

        let mut file = writer::File::new("ComGuidValidation.winmd");
        let value_type = file.TypeRef("System", "ValueType");
        let guid_attr = file.TypeRef("Windows.Win32.Foundation.Metadata", "GuidAttribute");
        let valid_ctor = file.MemberRef(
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
            writer::MemberRefParent::TypeRef(guid_attr),
        );
        let bad_ctor = file.MemberRef(
            ".ctor",
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: Type::Void,
                types: vec![
                    Type::I32,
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
            writer::MemberRefParent::TypeRef(guid_attr),
        );

        let plain_struct = file.TypeDef(
            "Tests.ComGuid",
            "PlainStruct",
            writer::TypeDefOrRef::TypeRef(value_type),
            TypeAttributes::Public | TypeAttributes::Sealed,
        );
        let _ = plain_struct;

        let malformed_coclass = file.TypeDef(
            "Tests.ComGuid",
            "BadGuidCoclass",
            writer::TypeDefOrRef::TypeRef(value_type),
            TypeAttributes::Public | TypeAttributes::Sealed,
        );
        file.Attribute(
            writer::HasAttribute::TypeDef(malformed_coclass),
            writer::AttributeType::MemberRef(bad_ctor),
            &[
                (String::new(), Value::I32(1)),
                (String::new(), Value::U16(2)),
                (String::new(), Value::U16(3)),
                (String::new(), Value::U8(4)),
                (String::new(), Value::U8(5)),
                (String::new(), Value::U8(6)),
                (String::new(), Value::U8(7)),
                (String::new(), Value::U8(8)),
                (String::new(), Value::U8(9)),
                (String::new(), Value::U8(10)),
                (String::new(), Value::U8(11)),
            ],
        );

        let conflicting_coclass = file.TypeDef(
            "Tests.ComGuid",
            "ConflictingCoclass",
            writer::TypeDefOrRef::TypeRef(value_type),
            TypeAttributes::Public | TypeAttributes::Sealed,
        );
        for id in [0x1111_0001u32, 0x2222_0002u32] {
            file.Attribute(
                writer::HasAttribute::TypeDef(conflicting_coclass),
                writer::AttributeType::MemberRef(valid_ctor),
                &[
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
                ],
            );
        }

        let bytes = file.into_stream();
        let (com_session, _) = ComMetadataSession::from_single_bytes(bytes.clone()).unwrap();
        let meta_session = crate::meta::MetadataSession::from_index(reader::Index::new(vec![
            reader::File::new(bytes).unwrap(),
        ]));

        // Plain struct without GuidAttribute remains Ok(None) and non-coclass.
        let plain_def = com_session.index().expect("Tests.ComGuid", "PlainStruct");
        assert_eq!(
            extract_iid_cached(com_session.ctx(), &plain_def).unwrap(),
            None
        );
        assert_eq!(
            classify_com_request_with_metadata_session(
                &meta_session,
                "Tests.ComGuid",
                "PlainStruct"
            )
            .unwrap(),
            ComRequestKind::None
        );
        assert!(
            parse_com_coclass_with_com_session(&com_session, "Tests.ComGuid", "PlainStruct")
                .unwrap()
                .is_none()
        );

        // Malformed GuidAttribute fails closed with Err cleanly (cached, no panic).
        let classify_err = classify_com_request_with_metadata_session(
            &meta_session,
            "Tests.ComGuid",
            "BadGuidCoclass",
        )
        .unwrap_err();
        assert!(
            classify_err.contains("Tests.ComGuid.BadGuidCoclass"),
            "{classify_err}"
        );
        let bad_def = com_session
            .index()
            .expect("Tests.ComGuid", "BadGuidCoclass");
        let first_err = extract_iid_cached(com_session.ctx(), &bad_def).unwrap_err();
        let cached_err = extract_iid_cached(com_session.ctx(), &bad_def).unwrap_err();
        assert_eq!(first_err, cached_err);
        assert!(
            first_err.contains("Tests.ComGuid.BadGuidCoclass"),
            "{first_err}"
        );
        assert!(first_err.contains("argument 0"), "{first_err}");
        let coclass_err =
            parse_com_coclass_with_com_session(&com_session, "Tests.ComGuid", "BadGuidCoclass")
                .unwrap_err();
        assert_eq!(coclass_err, first_err);

        // Conflicting GuidAttributes on coclass fail closed with Err.
        let conflict_err =
            parse_com_coclass_with_com_session(&com_session, "Tests.ComGuid", "ConflictingCoclass")
                .unwrap_err();
        assert!(
            conflict_err.contains("Tests.ComGuid.ConflictingCoclass"),
            "{conflict_err}"
        );
        assert!(conflict_err.contains("conflicting"), "{conflict_err}");
    }

    #[test]
    fn parse_com_coclass_propagates_malformed_associated_interface_guid_as_err() {
        use windows_metadata::{
            MethodCallAttributes, Signature, Type, TypeAttributes, Value, writer,
        };

        let mut file = writer::File::new("CoclassBadIfaceGuid.winmd");
        let value_type = file.TypeRef("System", "ValueType");
        let guid_attr = file.TypeRef("Windows.Win32.Foundation.Metadata", "GuidAttribute");
        let valid_ctor = file.MemberRef(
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
            writer::MemberRefParent::TypeRef(guid_attr),
        );
        let short_ctor = file.MemberRef(
            ".ctor",
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: Type::Void,
                types: vec![Type::U32],
            },
            writer::MemberRefParent::TypeRef(guid_attr),
        );

        let _iunknown = file.TypeDef(
            "Windows.Win32.System.Com",
            "IUnknown",
            writer::TypeDefOrRef::default(),
            TypeAttributes::Public | TypeAttributes::Abstract | TypeAttributes::Interface,
        );
        let iface = file.TypeDef(
            "Tests.BadAssoc",
            "IBrokenThing",
            writer::TypeDefOrRef::default(),
            TypeAttributes::Public | TypeAttributes::Abstract | TypeAttributes::Interface,
        );
        file.InterfaceImpl(iface, &Type::named("Windows.Win32.System.Com", "IUnknown"));
        file.Attribute(
            writer::HasAttribute::TypeDef(iface),
            writer::AttributeType::MemberRef(short_ctor),
            &[(String::new(), Value::U32(0x1234))],
        );

        let coclass = file.TypeDef(
            "Tests.BadAssoc",
            "BrokenThing",
            writer::TypeDefOrRef::TypeRef(value_type),
            TypeAttributes::Public | TypeAttributes::Sealed,
        );
        file.Attribute(
            writer::HasAttribute::TypeDef(coclass),
            writer::AttributeType::MemberRef(valid_ctor),
            &[
                (String::new(), Value::U32(0x1111_2222)),
                (String::new(), Value::U16(0x3333)),
                (String::new(), Value::U16(0x4444)),
                (String::new(), Value::U8(1)),
                (String::new(), Value::U8(2)),
                (String::new(), Value::U8(3)),
                (String::new(), Value::U8(4)),
                (String::new(), Value::U8(5)),
                (String::new(), Value::U8(6)),
                (String::new(), Value::U8(7)),
                (String::new(), Value::U8(8)),
            ],
        );

        let (session, _) = ComMetadataSession::from_single_bytes(file.into_stream()).unwrap();
        let err = parse_com_coclass_with_com_session(&session, "Tests.BadAssoc", "BrokenThing")
            .unwrap_err();
        assert!(err.contains("Tests.BadAssoc.IBrokenThing"), "{err}");
        assert!(err.contains("malformed GuidAttribute"), "{err}");
    }

    #[test]
    fn com_runtime_class_default_iid_fails_closed_on_conflicting_and_broken_default_attributes() {
        use windows_metadata::{
            MethodCallAttributes, Signature, Type, TypeAttributes, Value, writer,
        };

        let mut file = writer::File::new("ComDefaultAttr.winmd");
        let object = file.TypeRef("System", "Object");
        let guid_attr = file.TypeRef("Windows.Foundation.Metadata", "GuidAttribute");
        let guid_ctor = file.MemberRef(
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
            writer::MemberRefParent::TypeRef(guid_attr),
        );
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

        let add_iface = |file: &mut writer::File, name: &str, id: u32| {
            let def = file.TypeDef(
                "Tests.ComDef",
                name,
                writer::TypeDefOrRef::default(),
                TypeAttributes::Public
                    | TypeAttributes::Abstract
                    | TypeAttributes::Interface
                    | TypeAttributes::WindowsRuntime,
            );
            file.Attribute(
                writer::HasAttribute::TypeDef(def),
                writer::AttributeType::MemberRef(guid_ctor),
                &[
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
                ],
            );
        };
        add_iface(&mut file, "IAlpha", 0xaaaa_0001);
        add_iface(&mut file, "IBeta", 0xbbbb_0002);
        let _unattributed = file.TypeDef(
            "Tests.ComDef",
            "IUnattributed",
            writer::TypeDefOrRef::default(),
            TypeAttributes::Public
                | TypeAttributes::Abstract
                | TypeAttributes::Interface
                | TypeAttributes::WindowsRuntime,
        );

        let valid_class = file.TypeDef(
            "Tests.ComDef",
            "GoodClass",
            writer::TypeDefOrRef::TypeRef(object),
            TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
        );
        let valid_impl = file.InterfaceImpl(valid_class, &Type::named("Tests.ComDef", "IAlpha"));
        file.Attribute(
            writer::HasAttribute::InterfaceImpl(valid_impl),
            writer::AttributeType::MemberRef(default_ctor),
            &[],
        );

        let bad_class = file.TypeDef(
            "Tests.ComDef",
            "BadClass",
            writer::TypeDefOrRef::TypeRef(object),
            TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
        );
        for target in ["IAlpha", "IBeta"] {
            let implementation =
                file.InterfaceImpl(bad_class, &Type::named("Tests.ComDef", target));
            file.Attribute(
                writer::HasAttribute::InterfaceImpl(implementation),
                writer::AttributeType::MemberRef(default_ctor),
                &[],
            );
        }

        // Reuse real SDK simple name `Uri` with an explicit broken `[Default]` target
        // to prove session lookup fails closed instead of falling back to Windows.winmd.
        let missing_default = file.TypeDef(
            "Tests.ComDef",
            "Uri",
            writer::TypeDefOrRef::TypeRef(object),
            TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
        );
        let missing_impl =
            file.InterfaceImpl(missing_default, &Type::named("Tests.ComDef", "IMissing"));
        file.Attribute(
            writer::HasAttribute::InterfaceImpl(missing_impl),
            writer::AttributeType::MemberRef(default_ctor),
            &[],
        );

        let unattributed_default = file.TypeDef(
            "Tests.ComDef",
            "UnattributedClass",
            writer::TypeDefOrRef::TypeRef(object),
            TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
        );
        let unattributed_impl = file.InterfaceImpl(
            unattributed_default,
            &Type::named("Tests.ComDef", "IUnattributed"),
        );
        file.Attribute(
            writer::HasAttribute::InterfaceImpl(unattributed_impl),
            writer::AttributeType::MemberRef(default_ctor),
            &[],
        );

        let bytes = file.into_stream();
        let (session, _) = ComMetadataSession::from_single_bytes(bytes.clone()).unwrap();
        let index = reader::Index::new(vec![reader::File::new(bytes).unwrap()]);
        let ctx = ComParseContext::uncached(&index);

        let good_def = index.expect("Tests.ComDef", "GoodClass");
        assert_eq!(
            raw_runtime_class_default_iid(&good_def, ctx).unwrap(),
            Some("aaaa0001-1000-2000-0102-030405060708".to_string())
        );
        assert_eq!(
            find_runtime_class_default_iid_from_index(&index, "GoodClass").unwrap(),
            Some((
                "Tests.ComDef".to_string(),
                "IAlpha".to_string(),
                "aaaa0001-1000-2000-0102-030405060708".to_string(),
            ))
        );

        let bad_def = index.expect("Tests.ComDef", "BadClass");
        let raw_err = raw_runtime_class_default_iid(&bad_def, ctx).unwrap_err();
        assert!(raw_err.contains("Tests.ComDef.BadClass"), "{raw_err}");
        assert!(raw_err.contains("conflicting"), "{raw_err}");

        let lookup_err = find_runtime_class_default_iid_from_index(&index, "BadClass").unwrap_err();
        assert!(lookup_err.contains("Tests.ComDef.BadClass"), "{lookup_err}");

        let missing_def = index.expect("Tests.ComDef", "Uri");
        let missing_raw_err = raw_runtime_class_default_iid(&missing_def, ctx).unwrap_err();
        assert!(
            missing_raw_err.contains("Tests.ComDef.IMissing"),
            "{missing_raw_err}"
        );
        let missing_lookup_err =
            find_runtime_class_default_iid_from_index(&index, "Uri").unwrap_err();
        assert!(
            missing_lookup_err.contains("Tests.ComDef.IMissing"),
            "{missing_lookup_err}"
        );

        let unattributed_def = index.expect("Tests.ComDef", "UnattributedClass");
        let unattributed_err = raw_runtime_class_default_iid(&unattributed_def, ctx).unwrap_err();
        assert!(
            unattributed_err.contains("Tests.ComDef.IUnattributed"),
            "{unattributed_err}"
        );
        assert!(
            unattributed_err.contains("missing GuidAttribute"),
            "{unattributed_err}"
        );
        let unattributed_lookup_err =
            find_runtime_class_default_iid_from_index(&index, "UnattributedClass").unwrap_err();
        assert!(
            unattributed_lookup_err.contains("missing GuidAttribute"),
            "{unattributed_lookup_err}"
        );

        let map_err = build_runtime_class_default_iid_map(&index).unwrap_err();
        assert!(map_err.contains("DefaultAttribute"), "{map_err}");

        let session_err =
            find_runtime_class_default_iid_with_com_session(&session, "", "Uri").unwrap_err();
        assert!(session_err.contains("DefaultAttribute"), "{session_err}");
    }

    #[test]
    fn win32_metadata_all_typedefs_pass_strict_iid_and_default_interface_validation() {
        let required = std::env::var("DYNWINRT_REQUIRE_WIN32_METADATA").as_deref() == Ok("1");
        let winmd = std::env::var("DYNWINRT_WIN32_WINMD")
            .ok()
            .filter(|path| std::path::Path::new(path).exists());
        let Some(winmd) = winmd else {
            assert!(
                !required,
                "DYNWINRT_REQUIRE_WIN32_METADATA=1 requires DYNWINRT_WIN32_WINMD"
            );
            return;
        };
        let session = ComMetadataSession::try_open(&winmd)
            .expect("Windows.Win32.winmd preflight")
            .expect("Windows.Win32.winmd");
        let index = session.index();
        let mut checked = 0usize;
        for def in index.all() {
            crate::meta::extract_iid(&def).unwrap_or_else(|error| {
                panic!("strict GuidAttribute check failed on Windows.Win32.winmd: {error}")
            });
            crate::meta::resolve_default_interface_def(index, &def).unwrap_or_else(|error| {
                panic!(
                    "strict DefaultAttribute target check failed on Windows.Win32.winmd: {error}"
                )
            });
            checked += 1;
        }
        assert!(
            checked > 1000,
            "expected real Windows.Win32.winmd TypeDefs, found {checked}"
        );
    }
}
