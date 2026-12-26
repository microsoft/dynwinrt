// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::OnceLock,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub(crate) mod adapters;
mod families;
pub(crate) use families::*;
#[cfg(test)]
mod migration_tests;

const MANIFEST_JSON: &str = include_str!("../contracts/classic-com/manifest.json");
const SCHEMA_JSON: &str = include_str!("../contracts/classic-com/schema.json");
const CONDITIONAL_OUTPUTS_JSON: &str =
    include_str!("../contracts/classic-com/conditional-outputs.json");
const OWNERSHIP_OUTPUTS_JSON: &str =
    include_str!("../contracts/classic-com/ownership-outputs.json");
const SAFEARRAYS_JSON: &str = include_str!("../contracts/classic-com/safearrays.json");
const NULL_INPUTS_JSON: &str = include_str!("../contracts/classic-com/null-inputs.json");
const PARAMETER_DIRECTIONS_JSON: &str =
    include_str!("../contracts/classic-com/parameter-directions.json");
const BORROWED_HANDLES_JSON: &str = include_str!("../contracts/classic-com/borrowed-handles.json");
const ENUMERATORS_JSON: &str = include_str!("../contracts/classic-com/enumerators.json");
const PINNED_METADATA_PACKAGE: &str = "Microsoft.Windows.SDK.Win32Metadata";
const PINNED_METADATA_VERSION: &str = "71.0.14-preview";
const PINNED_METADATA_SHA256: &str =
    "B64EE4818A7ED9F9D135038D58C51BD08369184D4D5ED428F20E9DE55DF8121D";
#[cfg(test)]
pub(crate) const WMI_OPEN_NAMESPACE_ENTRY_ID: &str = "wmi.conditional-output.entry.windows-win32-system-wmi.iwbemservices.9556dc99828c11cfa37e00aa003240c7.opennamespace.slot-3.v1";

#[derive(Debug, Clone, Copy, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ContractKind {
    Ownership,
    ConditionalOutput,
    CountedBuffer,
    BoundedTwoCall,
    BorrowedHandle,
    EnumeratorNext,
    Safearray,
    SemanticHresult,
    CompoundDispatch,
    Hazard,
    NullInput,
    ParameterDirection,
    FlagSelectedBuffer,
    BorrowedStorage,
    ContextualEffect,
}

impl ContractKind {
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Ownership => "ownership",
            Self::ConditionalOutput => "conditional-output",
            Self::CountedBuffer => "counted-buffer",
            Self::BoundedTwoCall => "bounded-two-call",
            Self::BorrowedHandle => "borrowed-handle",
            Self::EnumeratorNext => "enumerator-next",
            Self::Safearray => "safearray",
            Self::SemanticHresult => "semantic-hresult",
            Self::CompoundDispatch => "compound-dispatch",
            Self::Hazard => "hazard",
            Self::NullInput => "null-input",
            Self::ParameterDirection => "parameter-direction",
            Self::FlagSelectedBuffer => "flag-selected-buffer",
            Self::BorrowedStorage => "borrowed-storage",
            Self::ContextualEffect => "contextual-effect",
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum EvidenceSourceKind {
    MicrosoftLearn,
    SdkHeader,
}

#[derive(Debug, Clone, Default, Eq, PartialEq)]
pub(crate) struct EvidenceDependencies {
    pub metadata_attributes: BTreeSet<String>,
    pub standard_rule_ids: BTreeSet<String>,
    pub exact_entry_ids: BTreeSet<String>,
    pub exact_family_ids: BTreeSet<ExactFamilyId>,
    pub exact_contract_kinds: BTreeSet<ContractKind>,
    pub exact_entry_families: BTreeMap<String, ExactFamilyId>,
    pub exact_entry_kinds: BTreeMap<String, ContractKind>,
}

#[derive(Debug, Clone, Copy, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub enum ExactFamilyId {
    SafeArray,
    BorrowedHwndOutput,
    EnumeratorException,
    BoundedTwoCall,
    CountedBuffer,
    Ownership,
    SemanticHresult,
    PrivateDataHazard,
    ConditionalOutput,
    SequentialStreamBuffer,
    DispatchInvoke,
    ReservedNullInput,
    NullableInput,
    ParameterDirection,
    ShellCommandString,
    AudioConditionalOutput,
    BorrowedCopy,
    AudioContext,
}

impl ExactFamilyId {
    pub(crate) const fn id(self) -> &'static str {
        match self {
            Self::SafeArray => "automation.safearray.v1",
            Self::BorrowedHwndOutput => "windows.borrowed-hwnd-output.v1",
            Self::EnumeratorException => "com.enumerator-next-exception.v1",
            Self::BoundedTwoCall => "buffers.bounded-two-call.v1",
            Self::CountedBuffer => "buffers.counted-buffer.v1",
            Self::Ownership => "com.ownership.v1",
            Self::SemanticHresult => "com.semantic-hresult.v1",
            Self::PrivateDataHazard => "graphics.private-data-hazard.v1",
            Self::ConditionalOutput => "wmi.conditional-output.v1",
            Self::SequentialStreamBuffer => "com.sequential-stream-buffer.v1",
            Self::DispatchInvoke => "automation.idispatch-invoke.v1",
            Self::ReservedNullInput => "com.reserved-null-input.v1",
            Self::NullableInput => "com.nullable-input.v1",
            Self::ParameterDirection => "com.parameter-direction.v1",
            Self::ShellCommandString => "shell.flag-selected-string.v1",
            Self::AudioConditionalOutput => "audio.conditional-output.v1",
            Self::BorrowedCopy => "buffers.borrowed-copy.v1",
            Self::AudioContext => "audio.context-effect.v1",
        }
    }

    pub(crate) fn from_id(value: &str) -> Option<Self> {
        [
            Self::SafeArray,
            Self::BorrowedHwndOutput,
            Self::EnumeratorException,
            Self::BoundedTwoCall,
            Self::CountedBuffer,
            Self::Ownership,
            Self::SemanticHresult,
            Self::PrivateDataHazard,
            Self::ConditionalOutput,
            Self::SequentialStreamBuffer,
            Self::DispatchInvoke,
            Self::ReservedNullInput,
            Self::NullableInput,
            Self::ParameterDirection,
            Self::ShellCommandString,
            Self::AudioConditionalOutput,
            Self::BorrowedCopy,
            Self::AudioContext,
        ]
        .into_iter()
        .find(|family| family.id() == value)
    }
}

impl<'de> Deserialize<'de> for ExactFamilyId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::from_id(&value)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown exact family ID '{value}'")))
    }
}

pub(crate) fn exact_method_entry_id(
    family: ExactFamilyId,
    namespace: &str,
    interface: &str,
    iid: &str,
    method: &str,
    slot: usize,
) -> String {
    format!(
        "{}.entry.{}.{}.{}.{}.slot-{slot}.v1",
        family.id().trim_end_matches(".v1"),
        id_component(namespace),
        id_component(interface),
        iid.to_ascii_lowercase().replace('-', ""),
        id_component(method),
    )
}

pub(crate) fn exact_parameter_entry_id(
    family: ExactFamilyId,
    namespace: &str,
    interface: &str,
    iid: &str,
    method: &str,
    slot: usize,
    parameter_index: usize,
    parameter_name: &str,
) -> String {
    format!(
        "{}.param-{parameter_index}-{}.v1",
        exact_method_entry_id(family, namespace, interface, iid, method, slot)
            .trim_end_matches(".v1"),
        id_component(parameter_name),
    )
}

fn id_component(value: &str) -> String {
    value
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() {
                (byte as char).to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_string()
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum ComStandardRule {
    IUnknownIdentityRefcount,
    InterfaceInputBorrow,
    TypedInterfaceOutputPlusOne,
    QueryInterfaceOutputPlusOne,
    ActivationOutputPlusOne,
    HresultFailure,
    MatchingStandardCleanup,
    BorrowedHandleNoCleanup,
    BstrOutputOwnershipCleanup,
    BstrReplacement,
    GenericEnumeratorNext,
}

impl ComStandardRule {
    pub(crate) const fn id(self) -> &'static str {
        match self {
            Self::IUnknownIdentityRefcount => "com.iunknown.identity-refcount.v1",
            Self::InterfaceInputBorrow => "com.interface.input-borrow.v1",
            Self::TypedInterfaceOutputPlusOne => "com.interface.typed-output-plus-one.v1",
            Self::QueryInterfaceOutputPlusOne => "com.query-interface.output-plus-one.v1",
            Self::ActivationOutputPlusOne => "com.activation.output-plus-one.v1",
            Self::HresultFailure => "com.hresult.failure.v1",
            Self::MatchingStandardCleanup => "com.standard-cleanup.matching-allocator.v1",
            Self::BorrowedHandleNoCleanup => "com.handle.borrowed-no-cleanup.v1",
            Self::BstrOutputOwnershipCleanup => "com.automation.bstr-output-owned-sysfreestring.v1",
            Self::BstrReplacement => "com.automation.bstr-replacement.v1",
            Self::GenericEnumeratorNext => "com.enumerator-next.generic.v1",
        }
    }
}

impl EvidenceDependencies {
    pub(crate) fn consume_raw_evidence(&mut self, evidence: &crate::com_metadata::RawEvidence) {
        match evidence {
            crate::com_metadata::RawEvidence::MetadataAttribute(attribute) => {
                self.metadata_attributes.insert((*attribute).into());
            }
            crate::com_metadata::RawEvidence::ComStandard(rule) => {
                self.add_standard(*rule);
            }
            crate::com_metadata::RawEvidence::ExactRegistry {
                entry_id,
                family_id,
                contract_kind,
                ..
            } => {
                self.add_exact(entry_id.clone(), *family_id, *contract_kind);
            }
        }
    }

    pub(crate) fn add_exact(
        &mut self,
        entry_id: String,
        family_id: ExactFamilyId,
        kind: ContractKind,
    ) {
        self.exact_entry_ids.insert(entry_id.clone());
        self.exact_family_ids.insert(family_id);
        self.exact_contract_kinds.insert(kind);
        self.exact_entry_families
            .insert(entry_id.clone(), family_id);
        self.exact_entry_kinds.insert(entry_id, kind);
    }

    pub(crate) fn add_standard(&mut self, rule: ComStandardRule) {
        self.standard_rule_ids.insert(rule.id().into());
    }

    pub(crate) fn validate_exact_ids(&self) -> Result<(), String> {
        for id in &self.exact_entry_ids {
            if !valid_exact_entry_id(id) {
                return Err(format!("Exact evidence entry ID '{id}' is malformed"));
            }
            if !self.exact_entry_families.contains_key(id)
                || !self.exact_entry_kinds.contains_key(id)
            {
                return Err(format!(
                    "Exact evidence entry ID '{id}' has incomplete family/kind provenance"
                ));
            }
        }
        Ok(())
    }
}

pub(crate) fn valid_exact_entry_id(id: &str) -> bool {
    id.ends_with(".v1")
        && id.contains(".entry.")
        && id.contains(".slot-")
        && id.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'-' | b'_')
        })
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExactEntrySelector {
    pub namespace: String,
    pub interface: String,
    pub iid: String,
    pub method: String,
    pub slot: usize,
    pub parameter: Option<(usize, String)>,
}

impl ExactEntrySelector {
    pub(crate) fn entry_id(&self, family_id: ExactFamilyId) -> String {
        if let Some((index, name)) = &self.parameter {
            exact_parameter_entry_id(
                family_id,
                &self.namespace,
                &self.interface,
                &self.iid,
                &self.method,
                self.slot,
                *index,
                name,
            )
        } else {
            exact_method_entry_id(
                family_id,
                &self.namespace,
                &self.interface,
                &self.iid,
                &self.method,
                self.slot,
            )
        }
    }

    fn key(&self) -> String {
        format!(
            "{}.{}:{}:{}:{}:{}",
            self.namespace,
            self.interface,
            self.iid.to_ascii_lowercase(),
            self.method,
            self.slot,
            self.parameter
                .as_ref()
                .map(|(index, name)| format!("{index}:{name}"))
                .unwrap_or_else(|| "method".into())
        )
    }
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub(crate) struct ExactRegistryEntry {
    pub entry_id: String,
    pub family_id: ExactFamilyId,
    pub contract_kind: ContractKind,
    pub selector: ExactEntrySelector,
    pub source_fingerprint: String,
    pub reason: String,
    pub citation: String,
}

pub(crate) fn validate_exact_entry_catalog(
    entries: impl IntoIterator<Item = ExactRegistryEntry>,
) -> Result<BTreeMap<String, ExactRegistryEntry>, String> {
    let mut catalog = BTreeMap::<String, ExactRegistryEntry>::new();
    let mut selectors = BTreeMap::new();
    for entry in entries {
        if !valid_exact_entry_id(&entry.entry_id) {
            return Err(format!(
                "Exact registry entry ID '{}' is malformed",
                entry.entry_id
            ));
        }
        let expected = entry.selector.entry_id(entry.family_id);
        if entry.entry_id != expected {
            return Err(format!(
                "Exact registry entry ID '{}' does not match selector-derived ID '{expected}'",
                entry.entry_id
            ));
        }
        validate_sha256(
            &entry.source_fingerprint,
            &format!("source fingerprint for '{}'", entry.entry_id),
        )?;
        if entry.reason.is_empty() || entry.citation.is_empty() {
            return Err(format!(
                "Exact registry entry '{}' has incomplete evidence",
                entry.entry_id
            ));
        }
        let selector_key = format!(
            "{}:{}:{}",
            entry.family_id.id(),
            entry.contract_kind.key(),
            entry.selector.key()
        );
        if let Some(existing) = selectors.insert(selector_key.clone(), entry.entry_id.clone())
            && existing != entry.entry_id
        {
            return Err(format!(
                "Exact registry selector collision between '{existing}' and '{}' for {selector_key}",
                entry.entry_id
            ));
        }
        if let Some(existing) = catalog.get(&entry.entry_id) {
            if existing.family_id != entry.family_id
                || existing.contract_kind != entry.contract_kind
                || existing.selector != entry.selector
                || existing.source_fingerprint != entry.source_fingerprint
                || existing.citation != entry.citation
            {
                return Err(format!(
                    "Duplicate exact registry entry ID '{}' has conflicting definitions",
                    entry.entry_id
                ));
            }
        } else {
            catalog.insert(entry.entry_id.clone(), entry);
        }
    }
    Ok(catalog)
}

pub(crate) fn statically_declared_exact_entry_ids() -> Result<BTreeSet<String>, String> {
    let mut ids = registry()?.exact_entry_ids();
    ids.extend(
        crate::com_metadata::borrowed::all_evidence()
            .iter()
            .map(|entry| crate::com_metadata::borrowed::catalog_entry(entry).entry_id),
    );
    ids.extend(
        ADDITIONAL_EXACT_ENTRY_IDS
            .iter()
            .map(|id| (*id).to_string()),
    );
    Ok(ids)
}

const ADDITIONAL_EXACT_ENTRY_IDS: &[&str] = &[
    "buffers.counted-buffer.entry.windows-win32-graphics-direct2d.id2d1gradientstopcollection.2cd906a712e211dc9fed001143a055f9.getgradientstops.slot-5.param-0-gradientstops.v1",
    "buffers.counted-buffer.entry.windows-win32-graphics-direct2d.id2d1gradientstopcollection1.ae1572f45dd04777998b9279472ae63b.getgradientstops1.slot-8.param-0-gradientstops.v1",
    "buffers.counted-buffer.entry.windows-win32-graphics-direct2d.id2d1svgpointcollection.9dbe4c0d35724dd998255530813bb712.getpoints.slot-8.param-0-points.v1",
    "buffers.counted-buffer.entry.windows-win32-graphics-direct2d.id2d1svgstrokedasharray.f1c0ca5292a34f00b4cef35691efd9d9.getdashes.slot-9.param-0-dashes.v1",
    "buffers.counted-buffer.entry.windows-win32-graphics-direct2d.id2d1svgstrokedasharray.f1c0ca5292a34f00b4cef35691efd9d9.getdashes.slot-10.param-0-dashes.v1",
    "buffers.counted-buffer.entry.windows-win32-graphics-direct2d.id2d1transform.ef1a287d342a4f768fdbda0d6ea9f92b.mapoutputrecttoinputrects.slot-4.param-1-inputrects.v1",
    "buffers.counted-buffer.entry.windows-win32-graphics-imaging.iwicpalette.00000040a8f24877ba0afd2b6645fb94.getcolors.slot-9.param-1-pcolors.v1",
    "com.semantic-hresult.entry.windows-win32-devices-tapi.ienumaddress.1666fca1936311d0835c00aa003ccabd.skip.slot-5.v1",
    "com.ownership.entry.windows-win32-media-audio.immdevice.d666063f15874e4381f1b948e807363f.activate.slot-3.v1",
    "com.nullable-input.entry.windows-win32-media-devicemanager.imdspdevicecontrol.1dcb3a1433ed11d3847000c04f79dbc0.record.slot-6.v1",
    "com.nullable-input.entry.windows-win32-media-devicemanager.iwmdmdevicecontrol.1dcb3a0433ed11d3847000c04f79dbc0.record.slot-6.v1",
    "audio.conditional-output.entry.windows-win32-media-audio.iaudioclient.1cb9ad4cdbfa4c32b178c2f568a703b2.isformatsupported.slot-7.v1",
    "automation.idispatch-invoke.entry.windows-win32-system-com.idispatch.0002040000000000c000000000000046.invoke.slot-6.v1",
    "buffers.bounded-two-call.entry.windows-win32-media-mediafoundation.imfattributes.2cd2d921c44744a7a13c4adabfc247e3.getblob.slot-15.v1",
    "buffers.bounded-two-call.entry.windows-win32-storage-imapi.idiscrecorder.85ac9776ca884cf2894e09598c078a41.getrecorderguid.slot-4.param-0-pbyuniqueid.v1",
    "buffers.counted-buffer.entry.windows-win32-storage-imapi.idiscrecorder.85ac9776ca884cf2894e09598c078a41.init.slot-3.param-0-pbyuniqueid.v1",
    "buffers.counted-buffer.entry.windows-win32-storage-packaging-opc.iopcsignaturecustomobject.5d77a19e62c144e7becd45da5ae51a56.getxml.slot-3.param-0-xmlmarkup.v1",
    "buffers.counted-buffer.entry.windows-win32-system-com.itypeinfo.0002040100000000c000000000000046.getnames.slot-7.param-1-rgbstrnames.v1",
    "com.ownership.entry.windows-win32-media-audio.iaudioclient.1cb9ad4cdbfa4c32b178c2f568a703b2.getmixformat.slot-8.v1",
    "com.ownership.entry.windows-win32-media-audio.iaudioclient3.7ed4ee078e674cd48c1a2b7a5987ad42.getcurrentsharedmodeengineperiod.slot-19.v1",
    "com.ownership.entry.windows-win32-storage-packaging-opc.iopcsignaturecustomobject.5d77a19e62c144e7becd45da5ae51a56.getxml.slot-3.param-0-xmlmarkup.v1",
    "com.ownership.entry.windows-win32-system-com.idataobject.0000010e00000000c000000000000046.getdatahere.slot-4.v1",
    "com.ownership.entry.windows-win32-system-com.idataobject.0000010e00000000c000000000000046.setdata.slot-7.v1",
    "com.ownership.entry.windows-win32-system-com.imalloc.0000000200000000c000000000000046.alloc.slot-3.v1",
    "com.ownership.entry.windows-win32-system-com.imalloc.0000000200000000c000000000000046.didalloc.slot-7.v1",
    "com.ownership.entry.windows-win32-system-com.imalloc.0000000200000000c000000000000046.free.slot-5.v1",
    "com.ownership.entry.windows-win32-system-com.imalloc.0000000200000000c000000000000046.getsize.slot-6.v1",
    "com.ownership.entry.windows-win32-system-com.imalloc.0000000200000000c000000000000046.heapminimize.slot-8.v1",
    "com.ownership.entry.windows-win32-system-com.imalloc.0000000200000000c000000000000046.realloc.slot-4.v1",
    "com.ownership.entry.windows-win32-system-com.ipersistfile.0000010b00000000c000000000000046.getcurfile.slot-8.param-0-ppszfilename.v1",
    "com.ownership.entry.windows-win32-system-com.istream.0000000c00000000c000000000000046.stat.slot-12.v1",
    "com.ownership.entry.windows-win32-system-com-structuredstorage.istorage.0000000b00000000c000000000000046.stat.slot-17.v1",
    "com.ownership.entry.windows-win32-system-ole.iolecache.0000011e00000000c000000000000046.setdata.slot-7.v1",
    "shell.flag-selected-string.entry.windows-win32-ui-shell.icontextmenu.000214e400000000c000000000000046.getcommandstring.slot-5.v1",
    "com.ownership.entry.windows-win32-ui-shell.ifiledialog.42f85136db7e439c85f1e4075d135fc8.getfilename.slot-16.param-0-pszname.v1",
    "com.ownership.entry.windows-win32-ui-shell.ishellitem.43826d1ee71842eebc55a1e261c37bfe.getdisplayname.slot-5.param-1-ppszname.v1",
    "com.ownership.entry.windows-win32-ui-shell.ishelllinka.000214ee00000000c000000000000046.getidlist.slot-4.param-0-ppidl.v1",
    "com.ownership.entry.windows-win32-ui-shell.ishelllinkw.000214f900000000c000000000000046.getidlist.slot-4.param-0-ppidl.v1",
    "com.semantic-hresult.entry.windows-win32-system-com.ipersistfile.0000010b00000000c000000000000046.getcurfile.slot-8.v1",
    "com.semantic-hresult.entry.windows-win32-system-com.idataobject.0000010e00000000c000000000000046.getcanonicalformatetc.slot-6.v1",
    "com.semantic-hresult.entry.windows-win32-media-directshow.imediaseeking.36b73880c2c811cf8b4600805f6cef60.checkcapabilities.slot-4.v1",
    "com.semantic-hresult.entry.windows-win32-media-directshow.imediaseeking.36b73880c2c811cf8b4600805f6cef60.isformatsupported.slot-5.v1",
    "com.semantic-hresult.entry.windows-win32-media-directshow.imediaseeking.36b73880c2c811cf8b4600805f6cef60.isusingtimeformat.slot-8.v1",
    "com.semantic-hresult.entry.windows-win32-media-directshow.imediaseeking.36b73880c2c811cf8b4600805f6cef60.setpositions.slot-14.v1",
    "com.sequential-stream-buffer.entry.windows-win32-system-com.isequentialstream.0c733a302a1c11ceade500aa0044773d.read.slot-3.param-0-pv.v1",
    "com.sequential-stream-buffer.entry.windows-win32-system-com.isequentialstream.0c733a302a1c11ceade500aa0044773d.write.slot-4.param-0-pv.v1",
    "graphics.private-data-hazard.entry.windows-win32-ai-machinelearning-directml.idmlobject.c8263aac9e0c4a2d9b8e007521a3317c.getprivatedata.slot-3.v1",
    "graphics.private-data-hazard.entry.windows-win32-graphics-direct3d10.id3d10device.9b7e4c0f342c4106a19f4f2704f689f0.getprivatedata.slot-66.v1",
    "graphics.private-data-hazard.entry.windows-win32-graphics-direct3d10.id3d10devicechild.9b7e4c00342c4106a19f4f2704f689f0.getprivatedata.slot-4.v1",
    "graphics.private-data-hazard.entry.windows-win32-graphics-direct3d11.id3d11device.db6f6ddbac774e888253819df9bbf140.getprivatedata.slot-34.v1",
    "graphics.private-data-hazard.entry.windows-win32-graphics-direct3d11.id3d11devicechild.1841e5c816b0489bbcc844cfb0d5deae.getprivatedata.slot-4.v1",
    "graphics.private-data-hazard.entry.windows-win32-graphics-direct3d12.id3d12object.c4fec28f79664e959f94f431cb56c3b8.getprivatedata.slot-3.v1",
    "graphics.private-data-hazard.entry.windows-win32-graphics-dxgi.idxgiobject.aec22fb876f346399be028eb43a67a2e.getprivatedata.slot-5.v1",
];

impl EvidenceSourceKind {
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::MicrosoftLearn => "microsoft-learn",
            Self::SdkHeader => "sdk-header",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct RegistryManifest {
    schema_version: u32,
    files: Vec<RegistryManifestFile>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct RegistryManifestFile {
    path: String,
    kind: ContractKind,
    family_ids: Vec<ExactFamilyId>,
    sha256: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ContractFile<T> {
    schema_version: u32,
    contracts: Vec<T>,
}

type ConditionalOutputFile = ContractFile<ConditionalOutputContract>;
type OwnershipOutputFile = ContractFile<OwnershipOutputContract>;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct EvidenceContract<T> {
    pub entry_id: String,
    pub family_id: ExactFamilyId,
    pub kind: ContractKind,
    pub reason: String,
    pub selector: ContractSelector,
    pub contract: T,
    pub evidence: Vec<EvidenceCitation>,
    pub validated_metadata: Vec<ValidatedMetadata>,
}

pub(crate) type ConditionalOutputContract = EvidenceContract<ConditionalOutputSemantics>;
pub(crate) type OwnershipOutputContract = EvidenceContract<OutputOwnershipSemantics>;

impl<T> EvidenceContract<T> {
    pub(crate) fn microsoft_citation(&self) -> &str {
        self.evidence[0]
            .url
            .as_deref()
            .expect("validated migrated evidence must retain its Microsoft citation")
    }
}

#[derive(Debug, Clone, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct ContractSelector {
    pub interface: InterfaceSelector,
    pub declaring_iid: String,
    pub method: String,
    pub absolute_slot: usize,
    pub parameter_count: usize,
    pub parameters: Vec<ParameterSelector>,
    pub source_fingerprint: String,
    #[serde(default, deserialize_with = "present_source_shape")]
    pub source_shape: Option<SourceShape>,
}

fn present_source_shape<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<SourceShape>, D::Error> {
    SourceShape::deserialize(deserializer).map(Some)
}

fn required_nullable<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    Option::<T>::deserialize(deserializer)
}

#[derive(Debug, Clone, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct SourceShape {
    pub format: SourceShapeFormat,
    pub value: String,
}

#[derive(Debug, Clone, Copy, Deserialize, Eq, PartialEq)]
pub(crate) enum SourceShapeFormat {
    #[serde(rename = "raw-method-shape-v1")]
    RawMethodShapeV1,
}

impl ContractSelector {
    pub(crate) fn raw_method_shape(&self) -> &str {
        &self
            .source_shape
            .as_ref()
            .expect("validated shape-based contract must have a source shape")
            .value
    }
}

#[derive(Debug, Clone, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct InterfaceSelector {
    pub namespace: String,
    pub name: String,
    pub iid: String,
}

#[derive(Debug, Clone, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct ParameterSelector {
    pub index: usize,
    pub name: String,
    pub native_type: String,
    pub pointer_depth: usize,
    pub direction: String,
    pub optional: bool,
    pub constness: String,
    pub const_attribute: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct ConditionalOutputSemantics {
    pub public_input_parameter_indices: Vec<usize>,
    pub context_parameter_index: usize,
    pub context_must_be_native_null: bool,
    pub flags_parameter_index: usize,
    pub flags_option_name: String,
    pub synchronous: OutputMode,
    pub semisynchronous: OutputMode,
    pub outputs: Vec<InterfaceOutput>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct OutputMode {
    pub flags: i32,
    #[serde(deserialize_with = "required_nullable")]
    pub output_parameter_index: Option<usize>,
    #[serde(deserialize_with = "required_nullable")]
    pub option_name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct InterfaceOutput {
    pub parameter_index: usize,
    pub interface_iid: String,
    pub argument_optional: bool,
    pub nullable_on_success: bool,
    pub ownership: OutputOwnership,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct OutputOwnershipSemantics {
    pub parameter_index: usize,
    pub ownership: OutputAllocationOwnership,
    pub cleanup: OutputAllocationCleanup,
}

#[derive(Debug, Clone, Copy, Deserialize, Eq, PartialEq)]
pub(crate) enum OutputAllocationOwnership {
    #[serde(rename = "cotaskmem-owned")]
    CoTaskMemOwned,
    #[serde(rename = "handle-owned")]
    HandleOwned,
}

#[derive(Debug, Clone, Copy, Deserialize, Eq, PartialEq)]
pub(crate) enum OutputAllocationCleanup {
    CoTaskMemFree,
    DeleteObject,
}

#[derive(Debug, Clone, Copy, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum OutputOwnership {
    OwnedComPlusOne,
}

#[derive(Debug, Clone, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct EvidenceCitation {
    pub kind: EvidenceSourceKind,
    #[serde(deserialize_with = "required_nullable")]
    pub url: Option<String>,
    #[serde(deserialize_with = "required_nullable")]
    pub file: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct ValidatedMetadata {
    pub package: String,
    pub version: String,
    pub sha256: String,
}

#[derive(Debug)]
struct Registry {
    conditional_outputs: Vec<ConditionalOutputContract>,
    ownership_outputs: Vec<OwnershipOutputContract>,
    safe_arrays: Vec<SafeArrayContract>,
    null_inputs: Vec<NullInputContract>,
    parameter_directions: Vec<ParameterDirectionContract>,
    borrowed_handles: Vec<BorrowedHandleContract>,
    enumerators: Vec<EnumeratorContract>,
}

static REGISTRY: OnceLock<Result<Registry, String>> = OnceLock::new();

fn registry() -> Result<&'static Registry, String> {
    REGISTRY
        .get_or_init(load_registry)
        .as_ref()
        .map_err(Clone::clone)
}

impl Registry {
    fn exact_entry_ids(&self) -> BTreeSet<String> {
        fn ids<T>(entries: &[EvidenceContract<T>]) -> impl Iterator<Item = String> + '_ {
            entries.iter().map(|entry| entry.entry_id.clone())
        }
        ids(&self.conditional_outputs)
            .chain(ids(&self.ownership_outputs))
            .chain(ids(&self.safe_arrays))
            .chain(ids(&self.null_inputs))
            .chain(ids(&self.parameter_directions))
            .chain(ids(&self.borrowed_handles))
            .chain(
                self.enumerators
                    .iter()
                    .filter(|entry| {
                        entry.contract.evidence_source == EnumeratorEvidenceSource::ExactRegistry
                    })
                    .map(|entry| entry.entry_id.clone()),
            )
            .collect()
    }
}

#[cfg(test)]
pub(crate) fn conditional_output_contract(
    id: &str,
) -> Result<&'static ConditionalOutputContract, String> {
    let registry = REGISTRY
        .get_or_init(load_registry)
        .as_ref()
        .map_err(Clone::clone)?;
    registry
        .conditional_outputs
        .iter()
        .find(|entry| entry.entry_id == id)
        .ok_or_else(|| format!("Classic COM contract registry entry '{id}' was not found"))
}

pub(crate) fn conditional_output_contracts() -> Result<&'static [ConditionalOutputContract], String>
{
    let registry = REGISTRY
        .get_or_init(load_registry)
        .as_ref()
        .map_err(Clone::clone)?;
    Ok(&registry.conditional_outputs)
}

pub(crate) fn ownership_output_contracts() -> Result<&'static [OwnershipOutputContract], String> {
    let registry = REGISTRY
        .get_or_init(load_registry)
        .as_ref()
        .map_err(Clone::clone)?;
    Ok(&registry.ownership_outputs)
}

pub(crate) fn safe_array_contracts() -> Result<&'static [SafeArrayContract], String> {
    Ok(&registry()?.safe_arrays)
}

pub(crate) fn null_input_contracts() -> Result<&'static [NullInputContract], String> {
    Ok(&registry()?.null_inputs)
}

pub(crate) fn parameter_direction_contracts()
-> Result<&'static [ParameterDirectionContract], String> {
    Ok(&registry()?.parameter_directions)
}

pub(crate) fn borrowed_handle_contracts() -> Result<&'static [BorrowedHandleContract], String> {
    Ok(&registry()?.borrowed_handles)
}

pub(crate) fn enumerator_contracts() -> Result<&'static [EnumeratorContract], String> {
    Ok(&registry()?.enumerators)
}

pub(crate) fn validate_registry_usage(consumed_ids: &BTreeSet<String>) -> Result<(), String> {
    for entry_id in registry()?.exact_entry_ids() {
        if !consumed_ids.contains(&entry_id) {
            return Err(format!(
                "Classic COM contract registry entry '{entry_id}' is unused by the loaded metadata"
            ));
        }
    }
    Ok(())
}

fn load_registry() -> Result<Registry, String> {
    serde_json::from_str::<serde_json::Value>(SCHEMA_JSON)
        .map_err(|error| format!("Invalid Classic COM contract JSON schema: {error}"))?;
    validate_manifest(MANIFEST_JSON, &COMPILED_FILES)?;
    let file: ConditionalOutputFile =
        parse_contract_file(CONDITIONAL_OUTPUTS_JSON, "conditional-output")?;
    validate_conditional_outputs(&file.contracts)?;
    let ownership_file: OwnershipOutputFile =
        parse_contract_file(OWNERSHIP_OUTPUTS_JSON, "ownership-output")?;
    validate_ownership_outputs(&ownership_file.contracts)?;
    Ok(Registry {
        conditional_outputs: file.contracts,
        ownership_outputs: ownership_file.contracts,
        safe_arrays: families::load_family(SAFEARRAYS_JSON, "safearrays.json")?,
        null_inputs: families::load_family(NULL_INPUTS_JSON, "null-inputs.json")?,
        parameter_directions: families::load_family(
            PARAMETER_DIRECTIONS_JSON,
            "parameter-directions.json",
        )?,
        borrowed_handles: families::load_family(BORROWED_HANDLES_JSON, "borrowed-handles.json")?,
        enumerators: families::load_family(ENUMERATORS_JSON, "enumerators.json")?,
    })
}

const COMPILED_FILES: [&str; 7] = [
    CONDITIONAL_OUTPUTS_JSON,
    OWNERSHIP_OUTPUTS_JSON,
    SAFEARRAYS_JSON,
    NULL_INPUTS_JSON,
    PARAMETER_DIRECTIONS_JSON,
    BORROWED_HANDLES_JSON,
    ENUMERATORS_JSON,
];

const COMPILED_FILE_IDENTITIES: [(&str, ContractKind, ExactFamilyId); 7] = [
    (
        "conditional-outputs.json",
        ContractKind::ConditionalOutput,
        ExactFamilyId::ConditionalOutput,
    ),
    (
        "ownership-outputs.json",
        ContractKind::Ownership,
        ExactFamilyId::Ownership,
    ),
    (
        "safearrays.json",
        ContractKind::Safearray,
        ExactFamilyId::SafeArray,
    ),
    (
        "null-inputs.json",
        ContractKind::NullInput,
        ExactFamilyId::ReservedNullInput,
    ),
    (
        "parameter-directions.json",
        ContractKind::ParameterDirection,
        ExactFamilyId::ParameterDirection,
    ),
    (
        "borrowed-handles.json",
        ContractKind::BorrowedHandle,
        ExactFamilyId::BorrowedHwndOutput,
    ),
    (
        "enumerators.json",
        ContractKind::EnumeratorNext,
        ExactFamilyId::EnumeratorException,
    ),
];

fn validate_manifest(manifest_json: &str, sources: &[&str; 7]) -> Result<(), String> {
    let manifest: RegistryManifest = serde_json::from_str(manifest_json)
        .map_err(|error| format!("Invalid Classic COM contract manifest: {error}"))?;
    if manifest.schema_version != 2 {
        return Err(format!(
            "Unsupported Classic COM contract manifest schema {}",
            manifest.schema_version
        ));
    }
    if manifest.files.len() != COMPILED_FILE_IDENTITIES.len()
        || manifest.files.iter().zip(COMPILED_FILE_IDENTITIES).any(
            |(file, (path, kind, family))| {
                file.path != path || file.kind != kind || file.family_ids != [family]
            },
        )
    {
        return Err("Classic COM contract manifest does not list the compiled data files".into());
    }
    for (file, source) in manifest.files.iter().zip(sources) {
        validate_sha256(&file.sha256, &format!("{} manifest file hash", file.path))?;
        let hash = format!("{:X}", Sha256::digest(source.as_bytes()));
        if hash != file.sha256 {
            return Err(format!(
                "Classic COM contract file hash mismatch for {}: expected {}, found {hash}",
                file.path, file.sha256
            ));
        }
    }
    Ok(())
}

fn parse_contract_file<T: serde::de::DeserializeOwned>(
    json: &str,
    name: &str,
) -> Result<ContractFile<T>, String> {
    let file: ContractFile<T> =
        serde_json::from_str(json).map_err(|error| format!("Invalid {name} contracts: {error}"))?;
    if file.schema_version != 2 {
        return Err(format!(
            "Unsupported {name} contract schema {}",
            file.schema_version
        ));
    }
    Ok(file)
}

fn validate_ownership_outputs(entries: &[OwnershipOutputContract]) -> Result<(), String> {
    let mut ids = BTreeSet::new();
    let mut selectors = BTreeMap::new();
    for entry in entries {
        if entry.kind != ContractKind::Ownership || entry.family_id != ExactFamilyId::Ownership {
            return Err(format!(
                "Contract '{}' must use the exact ownership family and kind",
                entry.entry_id
            ));
        }
        if !valid_exact_entry_id(&entry.entry_id) {
            return Err(format!(
                "Contract registry entry ID is invalid: '{}'",
                entry.entry_id
            ));
        }
        let output = entry.contract.parameter_index;
        let parameter = entry.selector.parameters.get(output).ok_or_else(|| {
            format!(
                "Contract '{}' output parameter index {output} is outside its selector",
                entry.entry_id
            )
        })?;
        let expected_entry_id = exact_parameter_entry_id(
            entry.family_id,
            &entry.selector.interface.namespace,
            &entry.selector.interface.name,
            &entry.selector.interface.iid,
            &entry.selector.method,
            entry.selector.absolute_slot,
            output,
            &parameter.name,
        );
        if entry.entry_id != expected_entry_id {
            return Err(format!(
                "Contract registry entry ID '{}' does not match its exact selector; expected '{expected_entry_id}'",
                entry.entry_id
            ));
        }
        if !ids.insert(entry.entry_id.clone()) {
            return Err(format!(
                "Duplicate Classic COM contract registry ID '{}'",
                entry.entry_id
            ));
        }
        validate_contract_selector(
            &entry.entry_id,
            &entry.selector,
            &entry.evidence,
            &entry.validated_metadata,
        )?;
        if entry.selector.source_shape.is_some() {
            return Err(format!(
                "Contract '{}' uses an unsupported source fingerprint format",
                entry.entry_id
            ));
        }
        let valid_ownership = matches!(
            (entry.contract.ownership, entry.contract.cleanup),
            (
                OutputAllocationOwnership::CoTaskMemOwned,
                OutputAllocationCleanup::CoTaskMemFree
            ) | (
                OutputAllocationOwnership::HandleOwned,
                OutputAllocationCleanup::DeleteObject
            )
        );
        if parameter.direction != "out" || parameter.pointer_depth == 0 || !valid_ownership {
            return Err(format!(
                "Contract '{}' is not a supported output ownership/cleanup pair",
                entry.entry_id
            ));
        }
        let selector_key = format!(
            "{}.{}:{}:{}:{}:{}",
            entry.selector.interface.namespace,
            entry.selector.interface.name,
            entry.selector.interface.iid.to_ascii_lowercase(),
            entry.selector.method,
            entry.selector.absolute_slot,
            output
        );
        if let Some(existing) = selectors.insert(selector_key.clone(), entry.entry_id.clone()) {
            return Err(format!(
                "Conflicting contract selectors '{existing}' and '{}' for {selector_key}",
                entry.entry_id
            ));
        }
        if entry.reason.is_empty() {
            return Err(format!(
                "Contract '{}' has no ownership reason",
                entry.entry_id
            ));
        }
    }
    Ok(())
}

fn validate_contract_selector(
    entry_id: &str,
    selector: &ContractSelector,
    evidence: &[EvidenceCitation],
    validated_metadata: &[ValidatedMetadata],
) -> Result<(), String> {
    validate_sha256(
        &selector.source_fingerprint,
        &format!("source fingerprint for '{entry_id}'"),
    )?;
    validate_guid(&selector.interface.iid, entry_id)?;
    validate_guid(&selector.declaring_iid, entry_id)?;
    if selector.interface.namespace.is_empty()
        || selector.interface.name.is_empty()
        || selector.method.is_empty()
        || selector.absolute_slot < 3
        || selector.interface.iid != selector.declaring_iid
        || selector.parameters.len() != selector.parameter_count
        || selector
            .parameters
            .iter()
            .enumerate()
            .any(|(index, parameter)| {
                parameter.index != index
                    || parameter.name.is_empty()
                    || parameter.native_type.is_empty()
                    || !matches!(parameter.direction.as_str(), "in" | "out" | "inout")
                    || !matches!(
                        parameter.constness.as_str(),
                        "const" | "mutable" | "mixed" | "unspecified"
                    )
            })
    {
        return Err(format!(
            "Contract '{entry_id}' parameter selector is incomplete, unordered, or has mismatched IIDs"
        ));
    }
    if let Some(shape) = &selector.source_shape {
        let hash = match shape.format {
            SourceShapeFormat::RawMethodShapeV1 => {
                format!("{:X}", Sha256::digest(shape.value.as_bytes()))
            }
        };
        if hash != selector.source_fingerprint
            || !shape
                .value
                .starts_with(&format!("{}@{}(", selector.method, selector.absolute_slot))
        {
            return Err(format!(
                "Contract '{entry_id}' source shape does not match its selector/fingerprint"
            ));
        }
    }
    validate_citations(entry_id, evidence)?;
    if validated_metadata.is_empty() {
        return Err(format!(
            "Contract '{entry_id}' has no validated metadata identity"
        ));
    }
    for metadata in validated_metadata {
        if metadata.package.is_empty() || metadata.version.is_empty() {
            return Err(format!(
                "Contract '{entry_id}' has an incomplete metadata identity"
            ));
        }
        validate_sha256(
            &metadata.sha256,
            &format!("validated metadata hash for '{entry_id}'"),
        )?;
    }
    if !validated_metadata.iter().any(|metadata| {
        metadata.package == PINNED_METADATA_PACKAGE
            && metadata.version == PINNED_METADATA_VERSION
            && metadata.sha256 == PINNED_METADATA_SHA256
    }) {
        return Err(format!(
            "Contract '{entry_id}' is not validated against the pinned metadata package/version/hash"
        ));
    }
    Ok(())
}

fn validate_guid(value: &str, entry_id: &str) -> Result<(), String> {
    if value.len() != 36
        || value.bytes().enumerate().any(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte != b'-'
            } else {
                !byte.is_ascii_hexdigit()
            }
        })
    {
        return Err(format!(
            "Contract '{entry_id}' has an invalid GUID '{value}'"
        ));
    }
    Ok(())
}

fn validate_citations(entry_id: &str, evidence: &[EvidenceCitation]) -> Result<(), String> {
    if evidence.is_empty()
        || evidence.iter().any(|citation| match citation.kind {
            EvidenceSourceKind::MicrosoftLearn => {
                !citation
                    .url
                    .as_deref()
                    .is_some_and(|url| url.starts_with("https://learn.microsoft.com/"))
                    || citation.file.is_some()
            }
            EvidenceSourceKind::SdkHeader => {
                citation.file.as_deref().is_none_or(str::is_empty) || citation.url.is_some()
            }
        })
    {
        return Err(format!(
            "Contract '{entry_id}' has no usable authoritative citation"
        ));
    }
    Ok(())
}

fn validate_conditional_outputs(entries: &[ConditionalOutputContract]) -> Result<(), String> {
    let mut ids = BTreeSet::new();
    let mut selectors = BTreeMap::new();
    for entry in entries {
        if entry.kind != ContractKind::ConditionalOutput
            || entry.family_id != ExactFamilyId::ConditionalOutput
            || entry.reason.is_empty()
        {
            return Err(format!(
                "Contract '{}' has kind '{}', expected conditional-output",
                entry.entry_id,
                entry.kind.key()
            ));
        }
        if !valid_exact_entry_id(&entry.entry_id) {
            return Err(format!(
                "Contract registry entry ID is invalid: '{}'",
                entry.entry_id
            ));
        }
        let expected_entry_id = exact_method_entry_id(
            entry.family_id,
            &entry.selector.interface.namespace,
            &entry.selector.interface.name,
            &entry.selector.interface.iid,
            &entry.selector.method,
            entry.selector.absolute_slot,
        );
        if entry.entry_id != expected_entry_id {
            return Err(format!(
                "Contract registry entry ID '{}' does not match its exact selector; expected '{expected_entry_id}'",
                entry.entry_id
            ));
        }
        if !ids.insert(entry.entry_id.clone()) {
            return Err(format!(
                "Duplicate Classic COM contract registry ID '{}'",
                entry.entry_id
            ));
        }
        validate_contract_selector(
            &entry.entry_id,
            &entry.selector,
            &entry.evidence,
            &entry.validated_metadata,
        )?;
        if entry.selector.source_shape.is_some() {
            return Err(format!(
                "Contract '{}' uses an unsupported source fingerprint format",
                entry.entry_id
            ));
        }
        let selector_key = format!(
            "{}.{}:{}:{}:{}",
            entry.selector.interface.namespace,
            entry.selector.interface.name,
            entry.selector.interface.iid.to_ascii_lowercase(),
            entry.selector.method,
            entry.selector.absolute_slot
        );
        if let Some(existing) = selectors.insert(selector_key.clone(), entry.entry_id.clone()) {
            return Err(format!(
                "Conflicting contract selectors '{existing}' and '{}' for {selector_key}",
                entry.entry_id
            ));
        }
        let semantics = &entry.contract;
        let output_indices = semantics
            .outputs
            .iter()
            .map(|output| output.parameter_index)
            .collect::<BTreeSet<_>>();
        if !semantics.context_must_be_native_null
            || semantics.synchronous.flags != 0
            || semantics.semisynchronous.flags != 16
            || !(1..=2).contains(&semantics.outputs.len())
            || output_indices.len() != semantics.outputs.len()
            || semantics.synchronous.output_parameter_index.is_some()
                != semantics.synchronous.option_name.is_some()
            || semantics.semisynchronous.output_parameter_index.is_some()
                != semantics.semisynchronous.option_name.is_some()
            || semantics
                .synchronous
                .output_parameter_index
                .into_iter()
                .chain(semantics.semisynchronous.output_parameter_index)
                .collect::<BTreeSet<_>>()
                != output_indices
            || semantics.context_parameter_index >= entry.selector.parameter_count
            || semantics.flags_parameter_index >= entry.selector.parameter_count
            || semantics
                .public_input_parameter_indices
                .iter()
                .any(|index| *index >= entry.selector.parameter_count)
            || semantics.outputs.iter().any(|output| {
                output.parameter_index >= entry.selector.parameter_count
                    || output.ownership != OutputOwnership::OwnedComPlusOne
                    || output.interface_iid.is_empty()
                    || !output.argument_optional
                    || output.nullable_on_success
            })
        {
            return Err(format!(
                "Contract '{}' uses unsupported conditional-output semantics",
                entry.entry_id
            ));
        }
    }
    Ok(())
}

fn validate_sha256(value: &str, context: &str) -> Result<(), String> {
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Err(format!("{context} is not a 64-character SHA-256 value"))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_registry_is_strict_unique_and_hash_validated() {
        serde_json::from_str::<serde_json::Value>(SCHEMA_JSON).unwrap();
        let registry = load_registry().unwrap();
        let ids = statically_declared_exact_entry_ids().unwrap();
        assert_eq!(ids.len(), 548);
        assert_eq!(registry.conditional_outputs.len(), 7);
        assert_eq!(registry.ownership_outputs.len(), 149);
        assert_eq!(
            registry.conditional_outputs[0].entry_id,
            "wmi.conditional-output.entry.windows-win32-system-wmi.iwbemservices.9556dc99828c11cfa37e00aa003240c7.opennamespace.slot-3.v1"
        );
        assert_eq!(
            registry.conditional_outputs[0].family_id,
            ExactFamilyId::ConditionalOutput
        );
        assert!(registry.ownership_outputs.iter().all(|entry| {
            entry.family_id == ExactFamilyId::Ownership
                && entry.kind == ContractKind::Ownership
                && matches!(
                    (entry.contract.ownership, entry.contract.cleanup),
                    (
                        OutputAllocationOwnership::CoTaskMemOwned,
                        OutputAllocationCleanup::CoTaskMemFree
                    ) | (
                        OutputAllocationOwnership::HandleOwned,
                        OutputAllocationCleanup::DeleteObject
                    )
                )
        }));
        assert_eq!(
            registry
                .ownership_outputs
                .iter()
                .filter(|entry| {
                    entry.contract.ownership == OutputAllocationOwnership::HandleOwned
                })
                .count(),
            1
        );
    }

    #[test]
    fn strict_contract_types_reject_unknown_fields_and_kinds() {
        let unknown_field = r#"{"schemaVersion":2,"contracts":[],"extra":true}"#;
        assert!(serde_json::from_str::<ConditionalOutputFile>(unknown_field).is_err());
        let unknown_kind = r#"{"entryId":"x.v1","familyId":"wmi.conditional-output.v1","kind":"renderer-code","selector":{},"contract":{},"evidence":[],"validatedMetadata":[]}"#;
        assert!(serde_json::from_str::<ConditionalOutputContract>(unknown_kind).is_err());
    }

    #[test]
    fn exact_catalog_rejects_malformed_duplicate_and_selector_drift() {
        let family_id = ExactFamilyId::Ownership;
        let selector = ExactEntrySelector {
            namespace: "Tests".into(),
            interface: "IExact".into(),
            iid: "11111111-2222-3333-4444-555555555555".into(),
            method: "GetValue".into(),
            slot: 3,
            parameter: Some((0, "value".into())),
        };
        let entry = ExactRegistryEntry {
            entry_id: selector.entry_id(family_id),
            family_id,
            contract_kind: ContractKind::Ownership,
            selector,
            source_fingerprint: "A".repeat(64),
            reason: "exact test contract".into(),
            citation: "https://learn.microsoft.com/test".into(),
        };
        assert_eq!(
            validate_exact_entry_catalog([entry.clone()]).unwrap().len(),
            1
        );

        let mut malformed = entry.clone();
        malformed.entry_id = "family-wide.v1".into();
        assert!(
            validate_exact_entry_catalog([malformed])
                .unwrap_err()
                .contains("malformed")
        );

        let mut selector_drift = entry.clone();
        selector_drift.selector.method = "Other".into();
        assert!(
            validate_exact_entry_catalog([selector_drift])
                .unwrap_err()
                .contains("selector-derived")
        );

        let mut conflicting = entry.clone();
        conflicting.citation = "https://learn.microsoft.com/conflict".into();
        assert!(
            validate_exact_entry_catalog([entry, conflicting])
                .unwrap_err()
                .contains("conflicting definitions")
        );
    }

    #[test]
    fn validation_rejects_duplicate_ids_selectors_citations_and_fingerprints() {
        let registry = load_registry().unwrap();
        let entry = registry.conditional_outputs[0].clone();
        assert!(
            validate_conditional_outputs(&[entry.clone(), entry.clone()])
                .unwrap_err()
                .contains("Duplicate")
        );

        let mut malformed = entry.clone();
        malformed.selector.source_fingerprint = "not-a-hash".into();
        assert!(
            validate_conditional_outputs(&[malformed])
                .unwrap_err()
                .contains("SHA-256")
        );
        let mut uncited = entry;
        uncited.evidence.clear();
        assert!(
            validate_conditional_outputs(&[uncited])
                .unwrap_err()
                .contains("citation")
        );

        let mut conflict = registry.conditional_outputs[0].clone();
        conflict.entry_id =
            "wmi.conditional-output.entry.windows-win32-system-wmi.iwbemservices.9556dc99828c11cfa37e00aa003240c7.conflict.slot-3.v1".into();
        assert!(
            validate_conditional_outputs(&[registry.conditional_outputs[0].clone(), conflict])
                .unwrap_err()
                .contains("does not match its exact selector")
        );

        let mut metadata_hash = registry.conditional_outputs[0].clone();
        metadata_hash.validated_metadata[0].sha256 = "bad".into();
        assert!(
            validate_conditional_outputs(&[metadata_hash])
                .unwrap_err()
                .contains("SHA-256")
        );
        let mut wrong_metadata = registry.conditional_outputs[0].clone();
        wrong_metadata.validated_metadata[0].sha256 = "0".repeat(64);
        assert!(
            validate_conditional_outputs(&[wrong_metadata])
                .unwrap_err()
                .contains("pinned metadata")
        );

        let ownership = registry.ownership_outputs[0].clone();
        assert!(
            validate_ownership_outputs(&[ownership.clone(), ownership.clone()])
                .unwrap_err()
                .contains("Duplicate")
        );
        let mut ownership_drift = ownership.clone();
        ownership_drift.selector.parameters[ownership.contract.parameter_index].direction =
            "in".into();
        assert!(
            validate_ownership_outputs(&[ownership_drift])
                .unwrap_err()
                .contains("supported output ownership/cleanup pair")
        );
        let mut ownership_fingerprint = ownership;
        ownership_fingerprint.selector.source_fingerprint = "bad".into();
        assert!(
            validate_ownership_outputs(&[ownership_fingerprint])
                .unwrap_err()
                .contains("SHA-256")
        );
    }

    #[test]
    fn registry_usage_validation_rejects_unused_entries() {
        assert!(
            validate_registry_usage(&BTreeSet::new())
                .unwrap_err()
                .contains("unused")
        );
        let registry = load_registry().unwrap();
        let mut used = registry.exact_entry_ids();
        assert!(validate_registry_usage(&used).is_ok());
        used.remove(&registry.ownership_outputs[0].entry_id);
        assert!(
            validate_registry_usage(&used)
                .unwrap_err()
                .contains("unused")
        );
    }

    #[test]
    fn contract_data_cannot_inject_cleanup_or_renderer_fields() {
        let mut value: serde_json::Value = serde_json::from_str(CONDITIONAL_OUTPUTS_JSON).unwrap();
        value["contracts"][0]["contract"]["cleanup"] = "ArbitraryFree".into();
        assert!(
            serde_json::from_value::<ConditionalOutputFile>(value)
                .unwrap_err()
                .to_string()
                .contains("unknown field")
        );

        let mut ownership: serde_json::Value =
            serde_json::from_str(OWNERSHIP_OUTPUTS_JSON).unwrap();
        ownership["contracts"][0]["contract"]["cleanup"] = "ArbitraryFree".into();
        assert!(
            serde_json::from_value::<OwnershipOutputFile>(ownership)
                .unwrap_err()
                .to_string()
                .contains("unknown variant")
        );
    }
}
