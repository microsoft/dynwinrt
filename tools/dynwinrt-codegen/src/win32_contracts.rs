// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Independently pinned Win32 semantic evidence. Generic ABI facts do not
//! require function allowlisting; exact contracts only supply missing semantics.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::OnceLock,
};
use windows_metadata::{AsRow, HasAttributes, reader};

use crate::codegen::win32::ir::{
    AsyncIoKind, CallContract, Cleanup, ResultContract, ResultOwnership, ResultPolicy,
    ResultTarget, Subsystem,
};
use crate::codegen::win32::shared::ir::{AsyncIoRole, EnumerationKind};
use crate::win32_metadata::{RawFunction, RawScalar};

pub(crate) const METADATA_SHA256: &str =
    "B64EE4818A7ED9F9D135038D58C51BD08369184D4D5ED428F20E9DE55DF8121D";

pub(crate) fn sha256(bytes: &[u8]) -> String {
    format!("{:X}", Sha256::digest(bytes))
}

fn text_sha256(text: &str) -> String {
    sha256(text.replace("\r\n", "\n").as_bytes())
}

pub(crate) fn supports_null_only(raw: &RawFunction, index: usize) -> bool {
    use crate::win32_metadata::{RawBaseType, RawConstness, RawDirection, RawNamedKind};

    let Some(p) = raw.parameters.get(index) else {
        return false;
    };
    if p.buffer.is_some() || p.free_with.is_some() {
        return false;
    }
    let standard_null = p.direction == RawDirection::In
        && p.nullable
        && (p.typ.pointer_depth > 0
            || matches!(
                p.typ.base,
                RawBaseType::Named {
                    kind: RawNamedKind::DataPointer
                        | RawNamedKind::StringPointer { .. }
                        | RawNamedKind::FunctionPointer
                        | RawNamedKind::ComInterface { .. },
                    ..
                }
            ));
    let opaque_borrowed = matches!(
        p.typ.base,
        RawBaseType::Named {
            kind: RawNamedKind::OpaquePointerHandle,
            ..
        }
    ) && p.typ.pointer_depth == 1
        && matches!(p.direction, RawDirection::In | RawDirection::InOut);
    if standard_null || opaque_borrowed {
        return true;
    }

    // The pinned GDI+ imports lack Optional. Their SDK contracts allow NULL
    // only in these slots; neither type is generally nullable.
    if raw.namespace != "Windows.Win32.Graphics.GdiPlus" || p.direction != RawDirection::In {
        return false;
    }
    let RawBaseType::Named {
        namespace,
        name,
        kind,
    } = &p.typ.base
    else {
        return false;
    };
    match (raw.name.as_str(), index, p.typ.pointer_depth, kind) {
        ("GdipCreateBitmapFromHBITMAP", 1, 0, RawNamedKind::Handle { .. }) => {
            namespace == "Windows.Win32.Graphics.Gdi" && name == "HPALETTE"
        }
        ("GdipSaveImageToFile", 3, 1, RawNamedKind::NativeStruct { .. }) => {
            namespace == &raw.namespace
                && name == "EncoderParameters"
                && p.typ.constness == RawConstness::Const
        }
        _ => false,
    }
}

fn string_enum<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    let text = String::deserialize(deserializer)?;
    T::deserialize(serde::de::value::StringDeserializer::<D::Error>::new(text))
}

fn optional_string_enum<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<String>::deserialize(deserializer)?
        .map(|text| T::deserialize(serde::de::value::StringDeserializer::<D::Error>::new(text)))
        .transpose()
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct FunctionSelector {
    pub namespace: String,
    pub container: String,
    pub name: String,
    pub dll: String,
    pub entry_point: String,
    pub calling_convention: String,
    pub architectures: u8,
    pub source_fingerprint: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct TypeSelector {
    pub namespace: String,
    pub name: String,
    pub source_fingerprint: String,
}

fn bytes(mut blob: reader::Blob<'_>) -> Vec<u8> {
    let mut result = Vec::new();
    while !blob.is_empty() {
        result.push(blob.read_u8());
    }
    result
}

fn attributes<'a>(item: &impl HasAttributes<'a>) -> Vec<(String, Vec<u8>)> {
    let mut result = item
        .attributes()
        .map(|attribute| {
            let constructor = attribute.ctor();
            let parent = constructor.parent();
            (
                format!("{}.{}", parent.namespace(), parent.name()),
                bytes(attribute.blob(2)),
            )
        })
        .collect::<Vec<_>>();
    result.sort();
    result
}

pub(crate) fn method_fingerprint(
    namespace: &str,
    container: &str,
    method: &reader::MethodDef,
) -> String {
    let import = method
        .impl_map()
        .expect("only flat imports have Win32 evidence");
    let parameters = method
        .params()
        .map(|p| {
            (
                p.sequence(),
                p.name().to_owned(),
                format!("{:?}", p.flags()),
                attributes(&p),
            )
        })
        .collect::<Vec<_>>();
    sha256(
        &serde_json::to_vec(&(
            namespace,
            container,
            method.name(),
            import.import_scope().name(),
            import.import_name(),
            format!("{:?}", import.flags()),
            format!("{:?}", method.flags()),
            format!("{:?}", method.impl_flags()),
            bytes(method.blob(4)),
            attributes(method),
            parameters,
        ))
        .expect("raw metadata facts serialize"),
    )
}

pub(crate) fn type_fingerprint(index: &reader::Index, namespace: &str, name: &str) -> String {
    let definitions = index
        .get(namespace, name)
        .map(|definition| {
            let fields = definition
                .fields()
                .map(|field| {
                    (
                        field.name().to_owned(),
                        format!("{:?}", field.flags()),
                        bytes(field.blob(2)),
                        field.constant().map(|value| format!("{:?}", value.value())),
                        attributes(&field),
                    )
                })
                .collect::<Vec<_>>();
            (
                definition.namespace().to_owned(),
                definition.name().to_owned(),
                format!("{:?}", definition.flags()),
                definition
                    .extends()
                    .map(|base| (base.namespace().to_string(), base.name().to_string())),
                definition
                    .class_layout()
                    .map(|layout| (layout.packing_size(), layout.class_size())),
                attributes(&definition),
                fields,
            )
        })
        .collect::<Vec<_>>();
    sha256(&serde_json::to_vec(&definitions).expect("raw type metadata serializes"))
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(crate) enum FunctionEffect {
    CountedBuffer {
        parameter: usize,
        count_parameter: usize,
        nullable: bool,
    },
    UnsupportedCountUnit {
        parameter: usize,
    },
    OwnedReturn {
        #[serde(deserialize_with = "string_enum")]
        cleanup: Cleanup,
    },
    BorrowedReturn {},
    OwnedOutput {
        parameter: usize,
        #[serde(deserialize_with = "string_enum")]
        cleanup: Cleanup,
    },
    ConsumedInput {
        parameter: usize,
        #[serde(deserialize_with = "string_enum")]
        cleanup: Cleanup,
    },
    BorrowedResourceInput {
        parameter: usize,
        #[serde(deserialize_with = "string_enum")]
        cleanup: Cleanup,
    },
    RawHandleInput {
        parameter: usize,
    },
    CallScopedComInput {
        parameter: usize,
    },
    FixedComIid {
        parameter: usize,
    },
    ReturnStatus {
        #[serde(deserialize_with = "string_enum")]
        status: StatusMeaning,
    },
    MutableString {
        parameter: usize,
    },
    NullPointerOnly {
        parameter: usize,
    },
    ReservedZero {
        parameter: usize,
    },
    CallContract {
        contract: CallContract,
    },
    ResultContract {
        contract: ResultContract,
    },
    SynchronousEnumeration {
        #[serde(deserialize_with = "string_enum")]
        operation: EnumerationKind,
        callback: usize,
        context: usize,
    },
    OverlappedIo {
        #[serde(deserialize_with = "string_enum")]
        operation: AsyncIoKind,
        roles: Vec<AsyncIoRole>,
    },
    Subsystem {
        #[serde(deserialize_with = "string_enum")]
        subsystem: Subsystem,
    },
    SubsystemExempt {},
    ManagedLifecycle {
        #[serde(deserialize_with = "string_enum")]
        subsystem: Subsystem,
    },
    ManagedResourceCleanup {
        #[serde(deserialize_with = "string_enum")]
        cleanup: Cleanup,
    },
}

impl FunctionEffect {
    fn key(&self) -> String {
        match self {
            Self::CountedBuffer { parameter, .. } | Self::UnsupportedCountUnit { parameter } => {
                format!("buffer:{parameter}")
            }
            Self::OwnedReturn { .. } | Self::BorrowedReturn {} => "return".into(),
            Self::OwnedOutput { parameter, .. }
            | Self::RawHandleInput { parameter }
            | Self::CallScopedComInput { parameter }
            | Self::FixedComIid { parameter }
            | Self::ConsumedInput { parameter, .. }
            | Self::BorrowedResourceInput { parameter, .. } => {
                format!("ownership:{parameter}")
            }
            Self::ReturnStatus { .. } => "return-status".into(),
            Self::MutableString { parameter } => format!("mutable-string:{parameter}"),
            Self::NullPointerOnly { parameter } => format!("null-pointer:{parameter}"),
            Self::ReservedZero { parameter } => format!("reserved-zero:{parameter}"),
            Self::CallContract { .. } => "call-contract".into(),
            Self::ResultContract { contract } => match contract.target {
                ResultTarget::Return {} => "result:return".into(),
                ResultTarget::Parameter { index } => format!("result:parameter:{index}"),
                ResultTarget::AggregateField { parameter, field } => {
                    format!("result:aggregate-field:{parameter}:{field}")
                }
            },
            Self::SynchronousEnumeration { .. } => "enumeration".into(),
            Self::OverlappedIo { .. } => "async".into(),
            Self::Subsystem { .. } | Self::SubsystemExempt {} | Self::ManagedLifecycle { .. } => {
                "subsystem".into()
            }
            Self::ManagedResourceCleanup { .. } => "managed-resource-cleanup".into(),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Encoding {
    Utf16,
    Ansi,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(crate) enum TypeMeaning {
    Scalar {
        #[serde(deserialize_with = "string_enum")]
        scalar: RawScalar,
    },
    Handle {},
    OpaquePointerHandle {},
    DataPointer {},
    StringPointer {
        #[serde(deserialize_with = "string_enum")]
        encoding: Encoding,
        is_const: bool,
    },
    FunctionPointer {},
    Unsupported {},
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum StatusMeaning {
    Zero,
    SignedNonnegative,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum BuilderKind {
    SecurityAttributes,
    StartupInfoAnsi,
    StartupInfoWide,
    ProcessInformation,
    CryptIntegerBlob,
    CryptProtectPromptStruct,
    WsaBuf,
    ShellExecuteInfoAnsi,
    ShellExecuteInfoWide,
    NotifyIconDataWide,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum FieldContract {
    RetainedPointer {
        nullable: bool,
        optional: bool,
    },
    RetainedString {
        #[serde(deserialize_with = "string_enum")]
        encoding: Encoding,
        nullable: bool,
        optional: bool,
    },
    RetainedCountedBuffer {
        #[serde(rename = "lengthField")]
        length_field: String,
        nullable: bool,
        optional: bool,
    },
    NullPointer {},
    ZeroedPointerUnion {},
    InlineUtf16 {
        capacity: u32,
    },
    GuidInput {},
    U32UnionInput {
        member: String,
    },
    BorrowedHandle {
        #[serde(default)]
        required: bool,
    },
    NullHandle {},
    OwnedHandle {
        #[serde(deserialize_with = "string_enum")]
        cleanup: Cleanup,
    },
    OwnedBytesPointer {
        #[serde(rename = "lengthField")]
        length_field: String,
        #[serde(deserialize_with = "string_enum")]
        cleanup: Cleanup,
        #[serde(rename = "inputNullable")]
        input_nullable: bool,
        #[serde(rename = "inputOptional")]
        input_optional: bool,
    },
    BooleanInput {
        optional: bool,
    },
    U16Input {
        optional: bool,
    },
    U32Input {
        optional: bool,
        #[serde(
            default,
            rename = "allowedBits",
            skip_serializing_if = "Option::is_none"
        )]
        allowed_bits: Option<u32>,
    },
    I32Input {
        optional: bool,
    },
    OutputU32 {},
}

impl FieldContract {
    pub fn is_output(&self) -> bool {
        matches!(
            self,
            Self::OwnedHandle { .. } | Self::OwnedBytesPointer { .. } | Self::OutputU32 {}
        )
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FieldPolicy {
    pub name: String,
    pub contract: FieldContract,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum RecordKind {
    Struct,
    Union,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum RecipeType {
    Scalar {
        #[serde(deserialize_with = "string_enum")]
        scalar: RawScalar,
    },
    Named {
        namespace: String,
        name: String,
    },
    Record {
        layout: Box<LayoutRecipe>,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RecipeField {
    pub name: String,
    pub typ: RecipeType,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LayoutRecipe {
    pub name: String,
    #[serde(deserialize_with = "string_enum")]
    pub kind: RecordKind,
    pub fields: Vec<RecipeField>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AggregateContract {
    #[serde(deserialize_with = "optional_string_enum")]
    pub builder: Option<BuilderKind>,
    pub size_field: Option<String>,
    #[serde(default)]
    pub require_explicit_output_contract: bool,
    pub fields: Vec<FieldPolicy>,
    pub anonymous_layouts: Vec<LayoutRecipe>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum Citation {
    MicrosoftLearn { url: String },
    SdkHeader { file: String },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FunctionEntry {
    pub id: String,
    pub selector: FunctionSelector,
    pub contracts: Vec<FunctionEffect>,
    evidence: Vec<Citation>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum HandleCleanupPolicy {
    Authoritative {
        #[serde(deserialize_with = "string_enum")]
        cleanup: Cleanup,
    },
    InputOnly {
        #[serde(deserialize_with = "string_enum")]
        cleanup: Cleanup,
    },
}

impl HandleCleanupPolicy {
    pub const fn cleanup(self) -> Cleanup {
        match self {
            Self::Authoritative { cleanup } | Self::InputOnly { cleanup } => cleanup,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TypeEntry {
    pub id: String,
    pub selector: TypeSelector,
    pub meaning: Option<TypeMeaning>,
    #[serde(
        default,
        rename = "handleCleanup",
        skip_serializing_if = "Option::is_none"
    )]
    pub handle_cleanup: Option<HandleCleanupPolicy>,
    #[serde(deserialize_with = "optional_string_enum")]
    pub status: Option<StatusMeaning>,
    pub aggregate: Option<AggregateContract>,
    evidence: Vec<Citation>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(crate) enum DomainPolicy {
    Subsystem {
        namespace: String,
        #[serde(deserialize_with = "string_enum")]
        subsystem: Subsystem,
        default_dlls: Vec<String>,
        #[serde(default)]
        require_explicit_function_contract: bool,
        evidence: Vec<Citation>,
    },
    ProviderLifecycle {
        dll: String,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Group<T> {
    schema_version: u32,
    entries: Vec<T>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FilePin {
    file: String,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MetadataPin {
    package: String,
    version: String,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    metadata: MetadataPin,
    schema: FilePin,
    files: Vec<FilePin>,
}

const MANIFEST: &str = include_str!("../contracts/win32/manifest.json");
const SCHEMA: &str = include_str!("../contracts/win32/schema.json");
const CALL_CONTRACT_SCHEMA: &str = include_str!("../contracts/win32/call-contract.schema.json");
const FILES: &[(&str, &str)] = &[
    ("call-contract.schema.json", CALL_CONTRACT_SCHEMA),
    (
        "function-contracts.json",
        include_str!("../contracts/win32/function-contracts.json"),
    ),
    (
        "subsystem-policies.json",
        include_str!("../contracts/win32/subsystem-policies.json"),
    ),
    (
        "native-types.json",
        include_str!("../contracts/win32/native-types.json"),
    ),
    (
        "aggregate-layouts.json",
        include_str!("../contracts/win32/aggregate-layouts.json"),
    ),
    (
        "policy-domains.json",
        include_str!("../contracts/win32/policy-domains.json"),
    ),
];

pub(crate) struct Registry {
    functions: BTreeMap<(String, String, String), FunctionEntry>,
    types: BTreeMap<(String, String), TypeEntry>,
    domains: Vec<DomainPolicy>,
}

pub(crate) struct FunctionPolicy<'a> {
    pub entry: Option<&'a FunctionEntry>,
    pub subsystem: Option<Subsystem>,
    pub require_explicit_function_contract: bool,
}

impl FunctionPolicy<'_> {
    pub fn effects(&self) -> impl Iterator<Item = &FunctionEffect> {
        self.entry
            .into_iter()
            .flat_map(|entry| entry.contracts.iter())
    }

    pub fn owned_return(&self) -> Option<Cleanup> {
        self.effects()
            .find_map(|effect| match effect {
                FunctionEffect::OwnedReturn { cleanup } => Some(*cleanup),
                _ => None,
            })
            .or_else(|| self.result_cleanup(ResultTarget::Return {}))
    }

    pub fn borrowed_return(&self) -> bool {
        self.effects()
            .any(|effect| matches!(effect, FunctionEffect::BorrowedReturn {}))
            || self
                .result_contract(ResultTarget::Return {})
                .is_some_and(|result| {
                    result.policies().any(|policy| {
                        matches!(
                            policy,
                            ResultPolicy::Defined {
                                ownership: ResultOwnership::Borrowed {}
                                    | ResultOwnership::AliasInput { .. },
                                ..
                            }
                        )
                    }) && self.result_cleanup(ResultTarget::Return {}).is_none()
                })
    }

    pub fn output_cleanup(&self, index: usize) -> Option<Cleanup> {
        self.effects()
            .find_map(|effect| match effect {
                FunctionEffect::OwnedOutput { parameter, cleanup } if *parameter == index => {
                    Some(*cleanup)
                }
                _ => None,
            })
            .or_else(|| self.result_cleanup(ResultTarget::Parameter { index }))
    }

    pub fn com_factory(
        &self,
        raw: &RawFunction,
    ) -> Result<Option<dynwinrt_win32_contracts::ComFactory>, String> {
        use crate::win32_metadata::{
            RawBaseType, RawConstness, RawDirection, RawNamedKind, RawStatusSemantics,
        };
        let Some(parameter) = self.effects().find_map(|effect| match effect {
            FunctionEffect::FixedComIid { parameter } => Some(*parameter),
            _ => None,
        }) else {
            return Ok(None);
        };
        let factory = dynwinrt_win32_contracts::ComFactory::lookup(&raw.dll, &raw.entry_point)
            .ok_or("win32.contract-conflict: unaudited REFIID factory")?;
        let valid = parameter == factory.input
            && self.subsystem.is_none()
            && raw.return_status == RawStatusSemantics::SignedNonNegativeIsSuccess
            && raw.parameters.len() == factory.output + 1
            && raw.parameters.get(parameter).is_some_and(|p| {
                matches!(p.name.as_str(), "iid" | "riid")
                    && p.direction == RawDirection::In
                    && p.typ.pointer_depth == 1
                    && p.typ.constness == RawConstness::Const
                    && matches!(
                        p.typ.base,
                        RawBaseType::Named {
                            kind: RawNamedKind::Guid,
                            ..
                        }
                    )
                    && !p.nullable
                    && !p.reserved
                    && p.buffer.is_none()
                    && p.free_with.is_none()
            })
            && raw.parameters.get(factory.output).is_some_and(|p| {
                p.direction == RawDirection::Out
                    && p.typ.pointer_depth == 2
                    && p.typ.constness == RawConstness::Mutable
                    && p.typ.base == RawBaseType::Void
                    && !p.nullable
                    && !p.reserved
                    && p.buffer.is_none()
                    && p.free_with.is_none()
            })
            && self
                .result_contract(ResultTarget::Parameter {
                    index: factory.output,
                })
                .is_some_and(|r| {
                    r.on_success
                        == ResultPolicy::delivered(ResultOwnership::OwnedCom { iid: factory.iid })
                        && r.on_failure == (ResultPolicy::Undefined {})
                        && r.overrides.is_empty()
                });
        if !valid {
            return Err(
                "win32.contract-shape-conflict: fixed REFIID must match owned COM output".into(),
            );
        }
        Ok(Some(factory))
    }

    pub fn call_scoped_com_input(&self, index: usize) -> bool {
        self.effects().any(|effect| {
            matches!(effect, FunctionEffect::CallScopedComInput { parameter } if *parameter == index)
        })
    }

    pub fn raw_handle_input(&self, index: usize) -> bool {
        self.effects().any(|effect| {
            matches!(effect, FunctionEffect::RawHandleInput { parameter } if *parameter == index)
        })
    }

    pub fn consumed_input(&self, index: usize) -> Option<Cleanup> {
        self.effects().find_map(|effect| match effect {
            FunctionEffect::ConsumedInput { parameter, cleanup } if *parameter == index => {
                Some(*cleanup)
            }
            _ => None,
        })
    }

    pub fn borrowed_resource_input(&self, index: usize) -> Option<Cleanup> {
        self.effects().find_map(|effect| match effect {
            FunctionEffect::BorrowedResourceInput { parameter, cleanup } if *parameter == index => {
                Some(*cleanup)
            }
            _ => None,
        })
    }

    pub fn return_status(&self) -> Option<crate::win32_metadata::RawStatusSemantics> {
        use crate::win32_metadata::RawStatusSemantics;
        self.effects().find_map(|effect| match effect {
            FunctionEffect::ReturnStatus {
                status: StatusMeaning::Zero,
            } => Some(RawStatusSemantics::ZeroIsSuccess),
            FunctionEffect::ReturnStatus {
                status: StatusMeaning::SignedNonnegative,
            } => Some(RawStatusSemantics::SignedNonNegativeIsSuccess),
            _ => None,
        })
    }

    pub fn mutable_string(&self, index: usize) -> bool {
        self.effects().any(|effect|matches!(effect,FunctionEffect::MutableString { parameter } if *parameter == index))
    }

    pub fn null_pointer_only(&self, index: usize) -> bool {
        self.effects().any(|effect|matches!(effect,FunctionEffect::NullPointerOnly { parameter } if *parameter == index))
    }

    pub fn call_contract(&self) -> CallContract {
        self.effects()
            .find_map(|effect| match effect {
                FunctionEffect::CallContract { contract } => Some(contract.clone()),
                _ => None,
            })
            .unwrap_or_default()
    }

    pub fn result_contracts(&self) -> impl Iterator<Item = &ResultContract> {
        self.effects().filter_map(|effect| match effect {
            FunctionEffect::ResultContract { contract } => Some(contract),
            _ => None,
        })
    }

    fn result_contract(&self, target: ResultTarget) -> Option<&ResultContract> {
        self.result_contracts()
            .find(|contract| contract.target == target)
            .or_else(|| {
                self.effects().find_map(|effect| match effect {
                    FunctionEffect::CallContract { contract } => contract.result(target),
                    _ => None,
                })
            })
    }

    fn result_cleanup(&self, target: ResultTarget) -> Option<Cleanup> {
        self.result_contract(target)?
            .policies()
            .find_map(|policy| match policy {
                ResultPolicy::Defined {
                    ownership: ResultOwnership::Owned { cleanup },
                    ..
                } => Some(*cleanup),
                _ => None,
            })
    }

    pub fn apply_buffers(&self, raw: &RawFunction) -> Result<RawFunction, String> {
        use crate::win32_metadata::{RawBuffer, RawBufferSize, RawDirection, buffer_element};
        let mut result = raw.clone();
        for effect in self.effects() {
            match effect {
                FunctionEffect::CountedBuffer {
                    parameter,
                    count_parameter,
                    nullable,
                } => {
                    if parameter == count_parameter || *count_parameter >= result.parameters.len() {
                        return Err("win32.contract-conflict: invalid count parameter".into());
                    }
                    let buffer = result
                        .parameters
                        .get_mut(*parameter)
                        .ok_or("win32.contract-conflict: missing buffer parameter")?;
                    if buffer.direction != RawDirection::Out {
                        return Err(
                            "win32.contract-conflict: counted output is not writable".into()
                        );
                    }
                    if let Some(existing) = &buffer.buffer
                        && existing.size != RawBufferSize::ElementCountParam(*count_parameter)
                    {
                        return Err(
                            "win32.contract-conflict: metadata and evidence counts disagree".into(),
                        );
                    }
                    buffer.buffer = Some(RawBuffer {
                        element: buffer_element(&buffer.typ),
                        size: RawBufferSize::ElementCountParam(*count_parameter),
                    });
                    buffer.nullable = *nullable;
                }
                FunctionEffect::UnsupportedCountUnit { .. } => {
                    return Err(
                        "flag-dependent native buffer count units require a dedicated contract"
                            .into(),
                    );
                }
                FunctionEffect::ReservedZero { parameter } => {
                    let input = result
                        .parameters
                        .get_mut(*parameter)
                        .ok_or("win32.contract-conflict: missing reserved parameter")?;
                    input.reserved = true;
                }
                FunctionEffect::OwnedReturn { .. }
                | FunctionEffect::BorrowedReturn {}
                | FunctionEffect::OwnedOutput { .. }
                | FunctionEffect::RawHandleInput { .. }
                | FunctionEffect::CallScopedComInput { .. }
                | FunctionEffect::FixedComIid { .. }
                | FunctionEffect::ConsumedInput { .. }
                | FunctionEffect::BorrowedResourceInput { .. }
                | FunctionEffect::ReturnStatus { .. }
                | FunctionEffect::MutableString { .. }
                | FunctionEffect::NullPointerOnly { .. }
                | FunctionEffect::CallContract { .. }
                | FunctionEffect::ResultContract { .. }
                | FunctionEffect::SynchronousEnumeration { .. }
                | FunctionEffect::OverlappedIo { .. }
                | FunctionEffect::Subsystem { .. }
                | FunctionEffect::SubsystemExempt {}
                | FunctionEffect::ManagedLifecycle { .. }
                | FunctionEffect::ManagedResourceCleanup { .. } => {}
            }
        }
        Ok(result)
    }
}

fn group<T: serde::de::DeserializeOwned>(text: &str) -> Result<Vec<T>, String> {
    let group: Group<T> =
        serde_json::from_str(text).map_err(|e| format!("win32.contract-json: {e}"))?;
    if group.schema_version != 2 {
        return Err("win32.contract-schema-version".into());
    }
    Ok(group.entries)
}

fn valid_hash(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'A'..=b'F').contains(&c))
}

fn native_identifier(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .enumerate()
            .all(|(i, c)| c.is_ascii_alphabetic() || c == b'_' || (i > 0 && c.is_ascii_digit()))
}

fn native_namespace(name: &str) -> bool {
    name.starts_with("Windows.Win32.") && name.split('.').all(native_identifier)
}

fn identifier(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"_.-".contains(&c))
}

fn dll_name(dll: &str) -> bool {
    let lower = dll.to_ascii_lowercase();
    (lower.ends_with(".dll") || lower.ends_with(".drv"))
        && !dll.contains("..")
        && dll
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
}

fn raw_result_target(registry: &Registry, raw: &RawFunction, target: ResultTarget) -> bool {
    use crate::win32_metadata::{RawBaseType, RawDirection, RawNamedKind};
    match target {
        ResultTarget::Return {} => {
            raw.return_type.pointer_depth != 0 || !matches!(raw.return_type.base, RawBaseType::Void)
        }
        ResultTarget::Parameter { index } => raw.parameters.get(index).is_some_and(|parameter| {
            parameter.direction != RawDirection::In
                && parameter.typ.pointer_depth > 0
                && parameter.buffer.is_none()
        }),
        ResultTarget::AggregateField { parameter, field } => {
            raw.parameters.get(parameter).is_some_and(|parameter| {
                let RawBaseType::Named {
                    kind: RawNamedKind::NativeStruct { layout },
                    ..
                } = &parameter.typ.base
                else {
                    return false;
                };
                parameter.direction != RawDirection::In
                    && parameter.typ.pointer_depth == 1
                    && parameter.buffer.is_none()
                    && registry.layout_contract(layout).is_ok_and(|contract| {
                        contract.is_some_and(|contract| {
                            contract
                                .fields
                                .iter()
                                .filter(|field| field.contract.is_output())
                                .count()
                                > field
                        })
                    })
            })
        }
    }
}

fn validate_recipe(recipe: &LayoutRecipe, depth: usize) -> Result<(), String> {
    if depth > 16
        || !native_identifier(&recipe.name)
        || recipe.fields.is_empty()
        || recipe.fields.len() > 256
    {
        return Err("win32.contract-evidence: invalid anonymous layout recipe".into());
    }
    let mut names = BTreeSet::new();
    for field in &recipe.fields {
        if !native_identifier(&field.name) || !names.insert(&field.name) {
            return Err("win32.contract-conflict: anonymous layout field".into());
        }
        match &field.typ {
            RecipeType::Record { layout } => validate_recipe(layout, depth + 1)?,
            RecipeType::Named { namespace, name }
                if !native_namespace(namespace) || !native_identifier(name) =>
            {
                return Err("win32.contract-evidence: invalid native type reference".into());
            }
            RecipeType::Scalar { .. } | RecipeType::Named { .. } => {}
        }
    }
    Ok(())
}

fn citations(values: &[Citation]) -> bool {
    values.iter().any(|citation| matches!(citation, Citation::MicrosoftLearn { url }
        if url.starts_with("https://learn.microsoft.com/") && !url.bytes().any(|b|b.is_ascii_whitespace())))
        && values.iter().all(|citation| match citation {
            Citation::MicrosoftLearn { url } => url.starts_with("https://learn.microsoft.com/"),
            Citation::SdkHeader { file } => file.ends_with(".h") && !file.contains(['/', '\\', ':']),
        })
}

impl Registry {
    pub fn builtin() -> Result<&'static Self, String> {
        static REGISTRY: OnceLock<Result<Registry, String>> = OnceLock::new();
        REGISTRY
            .get_or_init(|| Self::load(MANIFEST, SCHEMA, FILES))
            .as_ref()
            .map_err(Clone::clone)
    }

    fn load(manifest: &str, schema: &str, files: &[(&str, &str)]) -> Result<Self, String> {
        let manifest: Manifest =
            serde_json::from_str(manifest).map_err(|e| format!("win32.manifest: {e}"))?;
        if manifest.schema_version != 2
            || manifest.metadata.package != "Microsoft.Windows.SDK.Win32Metadata"
            || manifest.metadata.version != "71.0.14-preview"
            || manifest.metadata.sha256 != METADATA_SHA256
            || manifest.schema.file != "schema.json"
            || manifest.schema.sha256 != text_sha256(schema)
            || manifest.files.len() != FILES.len()
            || files.len() != FILES.len()
        {
            return Err("win32.contract-integrity: schema or metadata pin mismatch".into());
        }
        let mut seen = BTreeSet::new();
        for file in &manifest.files {
            if !seen.insert(file.file.as_str()) || !valid_hash(&file.sha256) {
                return Err("win32.contract-integrity: duplicate file or invalid digest".into());
            }
            let Some((_, bytes)) = files.iter().find(|(name, _)| *name == file.file) else {
                return Err("win32.contract-integrity: unknown data file".into());
            };
            if text_sha256(bytes) != file.sha256 {
                return Err(format!("win32.contract-integrity: {}", file.file));
            }
        }
        let data = |name: &str| {
            files
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| *v)
                .ok_or_else(|| format!("win32.contract-integrity: missing {name}"))
        };
        let mut function_entries: Vec<FunctionEntry> = group(data("function-contracts.json")?)?;
        function_entries.extend(group::<FunctionEntry>(data("subsystem-policies.json")?)?);
        let mut type_entries: Vec<TypeEntry> = group(data("native-types.json")?)?;
        type_entries.extend(group::<TypeEntry>(data("aggregate-layouts.json")?)?);
        Self::validate(
            function_entries,
            type_entries,
            group(data("policy-domains.json")?)?,
        )
    }

    fn validate(
        function_entries: Vec<FunctionEntry>,
        type_entries: Vec<TypeEntry>,
        domains: Vec<DomainPolicy>,
    ) -> Result<Self, String> {
        let mut ids = BTreeSet::new();
        let mut functions = BTreeMap::new();
        let mut types = BTreeMap::new();
        for entry in function_entries {
            let selector = &entry.selector;
            if !identifier(&entry.id)
                || !ids.insert(entry.id.clone())
                || !citations(&entry.evidence)
                || entry.contracts.is_empty()
                || !native_namespace(&selector.namespace)
                || !dll_name(&selector.dll)
                || selector.entry_point.is_empty()
                || selector.entry_point.contains('\0')
                || !native_identifier(&selector.name)
                || !native_identifier(&selector.container)
                || !valid_hash(&selector.source_fingerprint)
                || selector.architectures & !7 != 0
                || !matches!(
                    selector.calling_convention.as_str(),
                    "system" | "cdecl" | "unsupported"
                )
            {
                return Err(format!(
                    "win32.contract-evidence: invalid function {}",
                    entry.id
                ));
            }
            let mut effects = BTreeSet::new();
            for effect in &entry.contracts {
                if !effects.insert(effect.key()) {
                    return Err(format!("win32.contract-conflict: {}", entry.id));
                }
                if let FunctionEffect::CallContract { contract } = effect {
                    contract
                        .validate_structure()
                        .map_err(|error| error.to_string())?;
                }
                if let FunctionEffect::ResultContract { contract } = effect {
                    CallContract::current(vec![contract.clone()], Vec::new())
                        .validate_structure()
                        .map_err(|error| error.to_string())?;
                }
                if matches!(
                    effect,
                    FunctionEffect::CallContract { .. } | FunctionEffect::ResultContract { .. }
                ) {
                    if entry
                        .contracts
                        .iter()
                        .any(|effect| matches!(effect, FunctionEffect::OverlappedIo { .. }))
                    {
                        return Err(format!(
                            "win32.contract-conflict: asynchronous adapter call rules {}",
                            entry.id
                        ));
                    }
                }
                let positions: Vec<usize> = match effect {
                    FunctionEffect::FixedComIid { parameter } => {
                        let factory = dynwinrt_win32_contracts::ComFactory::lookup(
                            &selector.dll,
                            &selector.entry_point,
                        )
                        .filter(|f| f.input == *parameter && selector.name == selector.entry_point)
                        .ok_or_else(|| {
                            format!(
                                "win32.contract-conflict: unaudited REFIID factory {}",
                                entry.id
                            )
                        })?;
                        vec![*parameter, factory.output]
                    }
                    FunctionEffect::CallScopedComInput { parameter } => {
                        if *parameter != 0
                            || selector.namespace != "Windows.Win32.System.Com"
                            || selector.container != "Apis"
                            || selector.name != "CoIsHandlerConnected"
                            || selector.dll != "OLE32.dll"
                            || selector.entry_point != "CoIsHandlerConnected"
                            || selector.calling_convention != "system"
                            || selector.architectures != 7
                            || selector.source_fingerprint
                                != "E7DC936C69E3F3825D92DA3D73E483F3B573F95379C31C9E56CEBDAC08FDD83B"
                        {
                            return Err(format!(
                                "win32.contract-conflict: unaudited call-scoped COM input {}",
                                entry.id
                            ));
                        }
                        vec![*parameter]
                    }
                    FunctionEffect::CountedBuffer {
                        parameter,
                        count_parameter,
                        ..
                    } => vec![*parameter, *count_parameter],
                    FunctionEffect::UnsupportedCountUnit { parameter }
                    | FunctionEffect::OwnedOutput { parameter, .. }
                    | FunctionEffect::RawHandleInput { parameter }
                    | FunctionEffect::ConsumedInput { parameter, .. }
                    | FunctionEffect::BorrowedResourceInput { parameter, .. }
                    | FunctionEffect::MutableString { parameter }
                    | FunctionEffect::ReservedZero { parameter }
                    | FunctionEffect::NullPointerOnly { parameter } => vec![*parameter],
                    FunctionEffect::SynchronousEnumeration {
                        operation,
                        callback,
                        context,
                    } => {
                        if entry.contracts.len() != 1
                            || !selector.dll.eq_ignore_ascii_case("user32.dll")
                            || selector.entry_point != operation.entry_point()
                            || selector.name != operation.entry_point()
                            || *callback != operation.callback_index()
                            || *context != operation.callback_index() + 1
                        {
                            return Err(format!(
                                "win32.contract-conflict: enumeration {}",
                                entry.id
                            ));
                        }
                        vec![*callback, *context]
                    }
                    FunctionEffect::OverlappedIo { operation, roles } => {
                        if roles != operation.roles()
                            || selector.entry_point != operation.entry_point()
                        {
                            return Err(format!(
                                "win32.contract-conflict: parameter roles {}",
                                entry.id
                            ));
                        }
                        Vec::new()
                    }
                    _ => Vec::new(),
                };
                if positions.iter().any(|p| *p > 1023)
                    || positions.iter().copied().collect::<BTreeSet<_>>().len() != positions.len()
                {
                    return Err(format!(
                        "win32.contract-conflict: parameter roles {}",
                        entry.id
                    ));
                }
                if matches!(
                    effect,
                    FunctionEffect::OwnedReturn {
                        cleanup: Cleanup::None
                    } | FunctionEffect::OwnedOutput {
                        cleanup: Cleanup::None,
                        ..
                    } | FunctionEffect::ConsumedInput {
                        cleanup: Cleanup::None,
                        ..
                    } | FunctionEffect::BorrowedResourceInput {
                        cleanup: Cleanup::None,
                        ..
                    } | FunctionEffect::ManagedResourceCleanup {
                        cleanup: Cleanup::None,
                    }
                ) {
                    return Err(format!(
                        "win32.contract-evidence: missing cleanup {}",
                        entry.id
                    ));
                }
            }
            let key = (
                selector.namespace.clone(),
                selector.container.clone(),
                selector.name.clone(),
            );
            if functions.insert(key, entry).is_some() {
                return Err("win32.contract-conflict: duplicate function selector".into());
            }
        }
        for entry in type_entries {
            if !identifier(&entry.id)
                || !ids.insert(entry.id.clone())
                || !citations(&entry.evidence)
                || !native_namespace(&entry.selector.namespace)
                || !valid_hash(&entry.selector.source_fingerprint)
                || (!native_identifier(&entry.selector.name))
                || (entry.meaning.is_none() && entry.status.is_none() && entry.aggregate.is_none())
            {
                return Err(format!(
                    "win32.contract-evidence: invalid type {}",
                    entry.id
                ));
            }
            if let Some(handle_cleanup) = entry.handle_cleanup {
                if !matches!(
                    entry.meaning,
                    Some(TypeMeaning::Handle {} | TypeMeaning::OpaquePointerHandle {})
                ) || !handle_cleanup.cleanup().owns_resource()
                {
                    return Err(format!(
                        "win32.contract-conflict: handle cleanup {}",
                        entry.id
                    ));
                }
            }
            if let Some(aggregate) = &entry.aggregate {
                if entry.meaning.is_some()
                    || entry.status.is_some()
                    || aggregate
                        .size_field
                        .as_deref()
                        .is_some_and(|s| !native_identifier(s))
                {
                    return Err(format!(
                        "win32.contract-conflict: aggregate meaning {}",
                        entry.id
                    ));
                }
                let mut fields = BTreeSet::new();
                for field in &aggregate.fields {
                    if !native_identifier(&field.name)
                        || !fields.insert(&field.name)
                        || matches!(
                            field.contract,
                            FieldContract::OwnedHandle {
                                cleanup: Cleanup::None
                            } | FieldContract::OwnedBytesPointer {
                                cleanup: Cleanup::None,
                                ..
                            }
                        )
                    {
                        return Err(format!(
                            "win32.contract-conflict: aggregate fields {}",
                            entry.id
                        ));
                    }
                    match &field.contract {
                        FieldContract::RetainedCountedBuffer { length_field, .. } => {
                            if !native_identifier(length_field) || length_field == &field.name {
                                return Err(format!(
                                    "win32.contract-conflict: counted buffer length field {}",
                                    entry.id
                                ));
                            }
                        }
                        FieldContract::OwnedBytesPointer { length_field, .. } => {
                            let has_output_u32 = aggregate.fields.iter().any(|candidate| {
                                candidate.name == *length_field
                                    && matches!(candidate.contract, FieldContract::OutputU32 {})
                            });
                            if !native_identifier(length_field)
                                || length_field == &field.name
                                || !has_output_u32
                            {
                                return Err(format!(
                                    "win32.contract-conflict: owned bytes length field {}",
                                    entry.id
                                ));
                            }
                        }
                        _ => {}
                    }
                }
                let mut names = BTreeSet::new();
                for recipe in &aggregate.anonymous_layouts {
                    validate_recipe(recipe, 0)?;
                    if !names.insert(&recipe.name) {
                        return Err(format!(
                            "win32.contract-conflict: duplicate layout {}",
                            entry.id
                        ));
                    }
                }
            }
            if types
                .insert(
                    (
                        entry.selector.namespace.clone(),
                        entry.selector.name.clone(),
                    ),
                    entry,
                )
                .is_some()
            {
                return Err("win32.contract-conflict: duplicate type selector".into());
            }
        }
        let mut seen = BTreeSet::new();
        let mut subsystem_domains = BTreeMap::<String, (Subsystem, BTreeSet<String>)>::new();
        let mut provider_lifecycle_dlls = BTreeSet::<String>::new();
        for domain in &domains {
            let key = match domain {
                DomainPolicy::Subsystem {
                    namespace,
                    subsystem,
                    default_dlls,
                    require_explicit_function_contract: _,
                    evidence,
                } if native_namespace(namespace)
                    && citations(evidence)
                    && !default_dlls.is_empty() =>
                {
                    let mut normalized_dlls = BTreeSet::new();
                    for dll in default_dlls {
                        if !dll_name(dll) {
                            return Err("win32.contract-evidence: invalid policy domain".into());
                        }
                        if !normalized_dlls.insert(dll.to_ascii_lowercase()) {
                            return Err(format!(
                                "win32.contract-conflict: duplicate default DLL {dll} in {namespace}"
                            ));
                        }
                    }
                    subsystem_domains.insert(namespace.clone(), (*subsystem, normalized_dlls));
                    format!("namespace:{namespace}")
                }
                DomainPolicy::ProviderLifecycle { dll } if dll_name(dll) => {
                    let normalized = dll.to_ascii_lowercase();
                    provider_lifecycle_dlls.insert(normalized.clone());
                    format!("dll:{normalized}")
                }
                _ => return Err("win32.contract-evidence: invalid policy domain".into()),
            };
            if !seen.insert(key) {
                return Err("win32.contract-conflict: duplicate policy domain".into());
            }
        }
        for (namespace, (_, default_dlls)) in &subsystem_domains {
            for dll in default_dlls {
                if provider_lifecycle_dlls.contains(dll) {
                    return Err(format!(
                        "win32.contract-conflict: subsystem domain {namespace} default DLL {dll} conflicts with provider-lifecycle"
                    ));
                }
            }
        }
        for entry in functions.values() {
            let dll_lower = entry.selector.dll.to_ascii_lowercase();
            let domain = subsystem_domains.get(&entry.selector.namespace);
            for effect in &entry.contracts {
                match effect {
                    FunctionEffect::Subsystem { subsystem } => {
                        if provider_lifecycle_dlls.contains(&dll_lower) {
                            return Err(format!(
                                "win32.contract-conflict: subsystem override {} conflicts with provider-lifecycle DLL {}",
                                entry.id, entry.selector.dll
                            ));
                        }
                        if let Some((domain_subsystem, default_dlls)) = domain {
                            if subsystem != domain_subsystem {
                                return Err(format!(
                                    "win32.contract-conflict: subsystem override {} contradicts domain subsystem for {}",
                                    entry.id, entry.selector.namespace
                                ));
                            }
                            if default_dlls.contains(&dll_lower) {
                                return Err(format!(
                                    "win32.contract-conflict: redundant subsystem override {} duplicates domain default for {} ({})",
                                    entry.id, entry.selector.namespace, entry.selector.dll
                                ));
                            }
                        }
                    }
                    FunctionEffect::SubsystemExempt {} => {
                        if provider_lifecycle_dlls.contains(&dll_lower) {
                            return Err(format!(
                                "win32.contract-conflict: subsystem-exempt override {} conflicts with provider-lifecycle DLL {}",
                                entry.id, entry.selector.dll
                            ));
                        }
                        if domain.is_none() {
                            return Err(format!(
                                "win32.contract-conflict: redundant subsystem-exempt override {} outside any subsystem domain",
                                entry.id
                            ));
                        }
                    }
                    FunctionEffect::ManagedLifecycle { subsystem } => {
                        if provider_lifecycle_dlls.contains(&dll_lower) {
                            return Err(format!(
                                "win32.contract-conflict: managed-lifecycle override {} conflicts with provider-lifecycle DLL {}",
                                entry.id, entry.selector.dll
                            ));
                        }
                        if let Some((domain_subsystem, _)) = domain
                            && subsystem != domain_subsystem
                        {
                            return Err(format!(
                                "win32.contract-conflict: managed-lifecycle override {} contradicts domain subsystem for {}",
                                entry.id, entry.selector.namespace
                            ));
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(Self {
            functions,
            types,
            domains,
        })
    }

    pub fn type_entry(&self, namespace: &str, name: &str) -> Option<&TypeEntry> {
        self.types.get(&(namespace.to_string(), name.to_string()))
    }

    pub fn handle_cleanup_policy(
        &self,
        namespace: &str,
        name: &str,
    ) -> Option<HandleCleanupPolicy> {
        self.type_entry(namespace, name)
            .and_then(|entry| entry.handle_cleanup)
    }

    pub fn function_entry(&self, raw: &RawFunction) -> Option<&FunctionEntry> {
        self.functions.get(&(
            raw.namespace.clone(),
            raw.container.clone(),
            raw.name.clone(),
        ))
    }

    pub fn function_policy(&self, raw: &RawFunction) -> Result<FunctionPolicy<'_>, String> {
        if let Some(evidence) = &raw.evidence
            && evidence.shape_fingerprint != crate::win32_metadata::function_shape_fingerprint(raw)
        {
            return Err("win32.signature-drift: raw facts changed after parsing".into());
        }
        let entry = self.function_entry(raw);
        if let Some(entry) = entry {
            let proof = raw.evidence.as_ref().ok_or("win32.missing-raw-evidence")?;
            if proof.metadata_sha256 != METADATA_SHA256 {
                return Err("win32.metadata-hash-mismatch".into());
            }
            if proof.selector != entry.selector {
                return Err(format!("win32.signature-drift: {}", entry.id));
            }
            use crate::win32_metadata::{RawBaseType, RawDirection, RawNamedKind};
            for effect in &entry.contracts {
                let valid = match effect {
                    FunctionEffect::FixedComIid { parameter } => *parameter < raw.parameters.len(),
                    FunctionEffect::OwnedReturn { .. } | FunctionEffect::BorrowedReturn {} => {
                        raw.return_type.pointer_depth == 0
                            && matches!(
                                raw.return_type.base,
                                RawBaseType::Named {
                                    kind: RawNamedKind::Handle { .. },
                                    ..
                                }
                            )
                    }
                    FunctionEffect::OwnedOutput { parameter, cleanup } => {
                        raw.parameters.get(*parameter).is_some_and(|p| {
                            let handle_out = p.direction == RawDirection::Out
                                && p.typ.pointer_depth == 1
                                && matches!(
                                    p.typ.base,
                                    RawBaseType::Named {
                                        kind: RawNamedKind::Handle { .. },
                                        ..
                                    }
                                );
                            let string_out = p.direction == RawDirection::Out
                                && p.typ.pointer_depth == 1
                                && p.buffer.is_none()
                                && matches!(cleanup, Cleanup::CoTaskMemFree | Cleanup::LocalFree)
                                && matches!(
                                    p.typ.base,
                                    RawBaseType::Named {
                                        kind: RawNamedKind::StringPointer { .. },
                                        ..
                                    }
                                );
                            let opaque_handle_out =
                                matches!(p.direction, RawDirection::Out | RawDirection::InOut)
                                    && p.typ.pointer_depth == 2
                                    && p.buffer.is_none()
                                    && matches!(
                                        p.typ.base,
                                        RawBaseType::Named {
                                            kind: RawNamedKind::OpaquePointerHandle,
                                            ..
                                        }
                                    );
                            handle_out || string_out || opaque_handle_out
                        })
                    }
                    FunctionEffect::CallScopedComInput { parameter } => {
                        raw.parameters.len() == 1
                            && raw.parameters.get(*parameter).is_some_and(|p| {
                                p.name == "pUnk"
                                    && p.direction == RawDirection::In
                                    && p.typ.pointer_depth == 0
                                    && !p.nullable
                                    && !p.reserved
                                    && p.buffer.is_none()
                                    && p.free_with.is_none()
                                    && matches!(
                                        &p.typ.base,
                                        RawBaseType::Named {
                                            namespace,
                                            name,
                                            kind: RawNamedKind::ComInterface { iid },
                                        } if namespace == "Windows.Win32.System.Com"
                                            && name == "IUnknown"
                                            && iid == "00000000-0000-0000-c000-000000000046"
                                    )
                            })
                    }
                    FunctionEffect::RawHandleInput { parameter } => {
                        raw.parameters.get(*parameter).is_some_and(|p| {
                            p.direction == RawDirection::In
                                && p.typ.pointer_depth == 0
                                && p.buffer.is_none()
                                && matches!(
                                    p.typ.base,
                                    RawBaseType::Named {
                                        kind: RawNamedKind::Handle { .. },
                                        ..
                                    }
                                )
                        })
                    }
                    FunctionEffect::ConsumedInput { parameter, .. }
                    | FunctionEffect::BorrowedResourceInput { parameter, .. } => {
                        raw.parameters.get(*parameter).is_some_and(|p| {
                            let direct_handle = p.direction != RawDirection::Out
                                && p.typ.pointer_depth == 0
                                && matches!(
                                    p.typ.base,
                                    RawBaseType::Named {
                                        kind: RawNamedKind::Handle { .. },
                                        ..
                                    }
                                );
                            let opaque_handle = p.direction != RawDirection::Out
                                && p.typ.pointer_depth == 1
                                && p.buffer.is_none()
                                && matches!(
                                    p.typ.base,
                                    RawBaseType::Named {
                                        kind: RawNamedKind::OpaquePointerHandle,
                                        ..
                                    }
                                );
                            direct_handle || opaque_handle
                        })
                    }
                    FunctionEffect::ReturnStatus { status } => {
                        use crate::win32_metadata::RawStatusSemantics;
                        raw.return_status == RawStatusSemantics::None
                            && raw.return_type.pointer_depth == 0
                            && match status {
                                StatusMeaning::Zero => matches!(
                                    raw.return_type.base,
                                    RawBaseType::Scalar(
                                        RawScalar::I8
                                            | RawScalar::U8
                                            | RawScalar::I16
                                            | RawScalar::U16
                                            | RawScalar::I32
                                            | RawScalar::U32
                                            | RawScalar::NativeIsize
                                            | RawScalar::NativeUsize
                                    )
                                ),
                                StatusMeaning::SignedNonnegative => matches!(
                                    raw.return_type.base,
                                    RawBaseType::Scalar(RawScalar::I32)
                                ),
                            }
                    }
                    FunctionEffect::MutableString { parameter } => {
                        raw.parameters.get(*parameter).is_some_and(|p| {
                            p.direction != RawDirection::Out
                                && p.typ.pointer_depth == 0
                                && matches!(
                                    p.typ.base,
                                    RawBaseType::Named {
                                        kind: RawNamedKind::StringPointer { .. },
                                        ..
                                    }
                                )
                        })
                    }
                    FunctionEffect::ReservedZero { parameter } => {
                        raw.parameters.get(*parameter).is_some_and(|p| {
                            p.direction == RawDirection::In
                                && p.typ.pointer_depth == 0
                                && p.typ.base == RawBaseType::Scalar(RawScalar::U32)
                                && !p.nullable
                                && p.buffer.is_none()
                                && p.free_with.is_none()
                        })
                    }
                    FunctionEffect::NullPointerOnly { parameter } => {
                        supports_null_only(raw, *parameter)
                    }
                    FunctionEffect::CountedBuffer {
                        parameter,
                        count_parameter,
                        ..
                    } => {
                        *parameter < raw.parameters.len() && *count_parameter < raw.parameters.len()
                    }
                    FunctionEffect::UnsupportedCountUnit { parameter } => {
                        *parameter < raw.parameters.len()
                    }
                    FunctionEffect::CallContract { contract } => {
                        contract
                            .validate_structure()
                            .map_err(|error| error.to_string())?;
                        contract.outputs.iter().all(|rule| {
                            raw.parameters.get(rule.parameter).is_some_and(|parameter| {
                                parameter.direction != RawDirection::In
                                    && parameter.typ.pointer_depth > 0
                                    && parameter.buffer.is_none()
                            })
                        }) && contract
                            .results
                            .iter()
                            .all(|result| raw_result_target(self, raw, result.target))
                    }
                    FunctionEffect::ResultContract { contract } => {
                        raw_result_target(self, raw, contract.target)
                    }
                    FunctionEffect::SynchronousEnumeration { context, .. } => {
                        raw.parameters.len() == context + 1
                    }
                    FunctionEffect::OverlappedIo { roles, .. } => {
                        roles.len() == raw.parameters.len()
                    }
                    FunctionEffect::Subsystem { .. }
                    | FunctionEffect::SubsystemExempt {}
                    | FunctionEffect::ManagedLifecycle { .. }
                    | FunctionEffect::ManagedResourceCleanup { .. } => true,
                };
                if !valid {
                    return Err(format!("win32.contract-shape-conflict: {}", entry.id));
                }
            }
        } else if self.functions.values().any(|entry| {
            entry.selector.dll.eq_ignore_ascii_case(&raw.dll)
                && entry.selector.entry_point == raw.entry_point
        }) {
            return Err(
                "win32.signature-drift: known export has a different metadata identity".into(),
            );
        }

        let mut subsystem = None;
        let mut exempt = false;
        for effect in entry.into_iter().flat_map(|entry| entry.contracts.iter()) {
            match effect {
                FunctionEffect::Subsystem { subsystem: value } => subsystem = Some(*value),
                FunctionEffect::SubsystemExempt {} => exempt = true,
                FunctionEffect::ManagedLifecycle { subsystem } => {
                    return Err(format!(
                        "{subsystem:?} lifecycle is managed by the generated initialization adapter"
                    ));
                }
                FunctionEffect::ManagedResourceCleanup { cleanup } => {
                    return Err(format!(
                        "{cleanup:?} cleanup is managed by DynWin32Resource.close() because direct flag-controlled closing is unsafe"
                    ));
                }
                _ => {}
            }
        }
        for domain in &self.domains {
            if let DomainPolicy::ProviderLifecycle { dll } = domain
                && dll.eq_ignore_ascii_case(&raw.dll)
            {
                return Err(
                    "MAPI exports require a separately classified provider lifecycle contract"
                        .into(),
                );
            }
        }
        let mut require_explicit_function_contract = false;
        for domain in &self.domains {
            if let DomainPolicy::Subsystem {
                namespace,
                subsystem: required,
                default_dlls,
                require_explicit_function_contract: domain_requires_explicit,
                ..
            } = domain
                && *namespace == raw.namespace
            {
                if *domain_requires_explicit {
                    require_explicit_function_contract = true;
                }
                if exempt {
                    continue;
                }
                if let Some(explicit) = subsystem {
                    if explicit != *required {
                        return Err("win32.contract-conflict: subsystem domain mismatch".into());
                    }
                    continue;
                }
                if default_dlls
                    .iter()
                    .any(|dll| dll.eq_ignore_ascii_case(&raw.dll))
                {
                    let proof = raw.evidence.as_ref().ok_or("win32.missing-raw-evidence")?;
                    if proof.metadata_sha256 != METADATA_SHA256 {
                        return Err("win32.metadata-hash-mismatch".into());
                    }
                    if proof.selector.namespace != raw.namespace
                        || proof.selector.container != raw.container
                        || proof.selector.name != raw.name
                        || proof.selector.dll != raw.dll
                        || proof.selector.entry_point != raw.entry_point
                    {
                        return Err(
                            "win32.signature-drift: domain policy evidence selector mismatch"
                                .into(),
                        );
                    }
                    subsystem = Some(*required);
                } else {
                    return Err("win32.missing-subsystem-evidence".into());
                }
            }
        }
        Ok(FunctionPolicy {
            entry,
            subsystem,
            require_explicit_function_contract,
        })
    }

    pub fn layout_contract<'a>(
        &'a self,
        raw: &crate::win32_metadata::RawNativeLayoutSet,
    ) -> Result<Option<&'a AggregateContract>, String> {
        let Some(proof) = &raw.evidence else {
            return Ok(None);
        };
        if proof.metadata_sha256 != METADATA_SHA256
            || proof.shape_fingerprint != crate::win32_metadata::layout_shape_fingerprint(raw)
        {
            return Err("win32.type-signature-drift: native layout facts changed".into());
        }
        let entry = self
            .type_entry(&proof.selector.namespace, &proof.selector.name)
            .ok_or("win32.missing-type-evidence")?;
        if entry.selector != proof.selector {
            return Err("win32.type-signature-drift".into());
        }
        Ok(entry.aggregate.as_ref())
    }
}

#[cfg(test)]
#[path = "codegen/win32/contract_tests.rs"]
mod tests;
