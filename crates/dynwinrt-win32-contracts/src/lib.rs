// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Win32-only wire contracts. This crate has no Windows, libffi or language binding dependency.

mod legacy;
mod shape;
mod validation;

pub use legacy::{OutputAction, OutputRule};
use serde::{Deserialize, Serialize};
pub use shape::{
    Direction, NativeType, ParameterShape, ResultFieldShape, SignatureShape, SuccessRule,
};
pub use validation::validate_condition_structure;

pub const CURRENT_VERSION: u32 = 3;
/// Only descriptors with a parent edge require the newer runtime.
pub const RETENTION_VERSION: u32 = 4;
pub const SLOT_VERSION: u32 = 2;
pub const LEGACY_VERSION: u32 = 1;
pub const MAX_CONTRACT_BYTES: usize = 1024 * 1024;
pub const MAX_PARAMETERS: usize = 1024;
pub type Result<T> = std::result::Result<T, ContractError>;

/// Audited REFIID inputs and their paired, otherwise untyped, +1 outputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComFactory {
    pub input: usize,
    pub output: usize,
    pub interface: &'static str,
    pub iid: [u8; 16],
}

impl ComFactory {
    pub fn lookup(dll: &str, entry_point: &str) -> Option<Self> {
        let (module, input, output, interface, iid) = match entry_point {
            "SHCreateItemFromParsingName" => (
                "shell32.dll",
                2,
                3,
                "IShellItem",
                0x43826d1e_e718_42ee_bc55_a1e261c37bfe_u128,
            ),
            "D2D1CreateFactory" => (
                "d2d1.dll",
                1,
                3,
                "ID2D1Factory",
                0x06152247_6f50_465a_9245_118bfd3b6007,
            ),
            "DWriteCreateFactory" => (
                "dwrite.dll",
                1,
                2,
                "IDWriteFactory",
                0xb859ee5a_d838_4b5b_a2e8_1adc7d93db48,
            ),
            _ => return None,
        };
        dll.eq_ignore_ascii_case(module).then_some(Self {
            input,
            output,
            interface,
            iid: iid.to_be_bytes(),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContractError(String);

impl ContractError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl std::fmt::Display for ContractError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for ContractError {}

const fn legacy_version() -> u32 {
    LEGACY_VERSION
}

fn string_enum<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(serde::de::value::StringDeserializer::<D::Error>::new(
        String::deserialize(deserializer)?,
    ))
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CallContract {
    #[serde(default = "legacy_version")]
    pub version: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<OutputRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub results: Vec<ResultContract>,
    #[serde(default)]
    pub resource_effects: Vec<ResourceEffect>,
}

impl Default for CallContract {
    fn default() -> Self {
        Self {
            version: LEGACY_VERSION,
            outputs: Vec::new(),
            results: Vec::new(),
            resource_effects: Vec::new(),
        }
    }
}

impl CallContract {
    pub fn decode(json: &str) -> Result<Self> {
        if json.len() > MAX_CONTRACT_BYTES {
            return Err(ContractError::new(
                "Win32 call contract exceeds the descriptor size limit",
            ));
        }
        let contract: Self = serde_json::from_str(json)
            .map_err(|error| ContractError::new(format!("Invalid Win32 call contract: {error}")))?;
        contract.validate_structure()?;
        Ok(contract)
    }

    pub fn is_empty(&self) -> bool {
        self.outputs.is_empty() && self.results.is_empty() && self.resource_effects.is_empty()
    }

    pub fn current(results: Vec<ResultContract>, resource_effects: Vec<ResourceEffect>) -> Self {
        Self {
            version: if resource_effects
                .iter()
                .any(|effect| matches!(effect, ResourceEffect::RetainParent { .. }))
            {
                RETENTION_VERSION
            } else {
                CURRENT_VERSION
            },
            outputs: Vec::new(),
            results,
            resource_effects,
        }
    }

    pub fn result(&self, target: ResultTarget) -> Option<&ResultContract> {
        self.results.iter().find(|result| result.target == target)
    }

    /// For non-aggregate returns without cleanup, all outcomes must deliver
    /// the same plain value or borrowed handle, including conditional overrides.
    pub fn guarantees_scalar_return(&self, typ: NativeType) -> bool {
        let ownership = match typ {
            NativeType::I32
            | NativeType::U32
            | NativeType::Bool32
            | NativeType::I64
            | NativeType::U64 => ResultOwnership::Value {},
            NativeType::Handle => ResultOwnership::Borrowed {},
            _ => return false,
        };
        // Legacy descriptors only specify output parameters. Their direct
        // returns use the signature defaults on both success and failure.
        self.version == LEGACY_VERSION
            || self.result(ResultTarget::Return {}).is_some_and(|result| {
                result
                    .policies()
                    .all(|policy| *policy == ResultPolicy::delivered(ownership))
            })
    }

    pub fn changes_resource(&self, parameter: usize) -> bool {
        self.resource_effects.iter().any(|effect| matches!(
            effect, ResourceEffect::AddFileCompletionModes { handle_parameter, .. } if *handle_parameter == parameter
        ))
    }

    pub fn retained_parent(&self, output: usize) -> Option<usize> {
        self.resource_effects
            .iter()
            .find_map(|effect| match *effect {
                ResourceEffect::RetainParent {
                    output_parameter,
                    parent_parameter,
                } if output == output_parameter => Some(parent_parameter),
                _ => None,
            })
    }

    pub fn retains_input(&self, index: usize) -> bool {
        self.resource_effects.iter().any(|effect| {
            matches!(effect,
            ResourceEffect::RetainParent { parent_parameter, .. } if *parent_parameter == index)
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum ResultTarget {
    Return {},
    Parameter { index: usize },
    AggregateField { parameter: usize, field: usize },
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResultContract {
    pub target: ResultTarget,
    pub on_success: ResultPolicy,
    pub on_failure: ResultPolicy,
    #[serde(default)]
    pub overrides: Vec<ResultOverride>,
}

impl ResultContract {
    pub fn policies(&self) -> impl Iterator<Item = &ResultPolicy> {
        [&self.on_success, &self.on_failure]
            .into_iter()
            .chain(self.overrides.iter().map(|rule| &rule.policy))
    }

    pub fn may_be_unavailable(&self) -> bool {
        self.policies().any(|policy| !policy.is_delivered())
    }

    pub fn may_alias(&self) -> bool {
        self.policies().any(|policy| {
            matches!(
                policy,
                ResultPolicy::Defined {
                    ownership: ResultOwnership::AliasInput { .. },
                    ..
                }
            )
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResultOverride {
    pub when: Condition,
    pub policy: ResultPolicy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum ResultPolicy {
    Undefined {},
    Defined {
        ownership: ResultOwnership,
        #[serde(deserialize_with = "string_enum")]
        delivery: Delivery,
    },
}

impl ResultPolicy {
    pub const fn delivered(ownership: ResultOwnership) -> Self {
        Self::Defined {
            ownership,
            delivery: Delivery::Deliver,
        }
    }

    pub const fn discarded(ownership: ResultOwnership) -> Self {
        Self::Defined {
            ownership,
            delivery: Delivery::Discard,
        }
    }

    pub const fn is_delivered(self) -> bool {
        matches!(
            self,
            Self::Defined {
                delivery: Delivery::Deliver,
                ..
            }
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[serde(rename_all = "kebab-case")]
pub enum Delivery {
    Deliver,
    Discard,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum ResultOwnership {
    Value {},
    Borrowed {},
    /// Fixed interface IID in canonical GUID (network byte) order. The
    /// distinct wire tag makes older decoders reject this ownership mode.
    OwnedCom {
        iid: [u8; 16],
    },
    Owned {
        #[serde(deserialize_with = "string_enum")]
        cleanup: Cleanup,
    },
    AliasInput {
        parameter: usize,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[serde(rename_all = "kebab-case")]
pub enum Cleanup {
    None,
    CloseHandle,
    RegCloseKey,
    LocalFree,
    GlobalFree,
    FreeLibrary,
    CloseServiceHandle,
    CoTaskMemFree,
    CredFree,
    CloseSocket,
    FindClose,
    DestroyWindow,
    DestroyIcon,
    DestroyMenu,
    DeleteObject,
    #[serde(rename = "delete-dc")]
    DeleteDC,
    CertCloseStore,
    UnmapViewOfFile,
    NetApiBufferFree,
    GdipDeleteGraphics,
    GdipDisposeImage,
    GdipDeletePen,
    GdipDeleteBrush,
    GdipDeletePath,
    GdipDeletePathIter,
    GdipDeleteMatrix,
    GdipDeleteRegion,
    GdipDeleteFont,
    GdipDeleteFontFamily,
    GdipDeleteStringFormat,
    GdipDisposeImageAttributes,
    GdipDeleteCustomLineCap,
    GdipDeleteCachedBitmap,
    GdipDeleteEffect,
}

impl Cleanup {
    pub const fn owns_resource(self) -> bool {
        !matches!(self, Self::None)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Condition {
    #[serde(default)]
    pub inputs: Vec<InputPredicate>,
    #[serde(default)]
    pub return_value: Option<u64>,
    #[serde(default)]
    pub succeeded: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum InputPredicate {
    BitsIn {
        parameter: usize,
        mask: u64,
        values: Vec<u64>,
    },
    HandleIn {
        parameter: usize,
        values: Vec<i64>,
    },
    NullOrEmpty {
        parameter: usize,
        element_width: u8,
    },
}

impl InputPredicate {
    pub const fn parameter(&self) -> usize {
        match self {
            Self::BitsIn { parameter, .. }
            | Self::HandleIn { parameter, .. }
            | Self::NullOrEmpty { parameter, .. } => *parameter,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ResourceEffect {
    AddFileCompletionModes {
        handle_parameter: usize,
        flags_parameter: usize,
    },
    RetainParent {
        output_parameter: usize,
        parent_parameter: usize,
    },
}

#[cfg(any(test, feature = "schema"))]
pub fn schema() -> serde_json::Value {
    serde_json::to_value(schemars::schema_for!(CallContract))
        .expect("Win32 contract schema is serializable")
}

#[cfg(test)]
mod tests;
