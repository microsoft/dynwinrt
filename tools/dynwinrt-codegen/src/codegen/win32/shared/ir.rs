// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Language-neutral Flat Win32 semantic ABI, call-contract, aggregate-layout,
//! POD-struct, builder, and lowered-function IR shared by JavaScript and Python
//! projections.

pub use dynwinrt_win32_contracts::{
    CallContract, Cleanup, Condition, Delivery, Direction, InputPredicate, OutputAction,
    OutputRule, ResourceEffect, ResultContract, ResultOverride, ResultOwnership, ResultPolicy,
    ResultTarget, SuccessRule,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbiType {
    Bool32,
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
    Pointer,
    FunctionPointer,
    Handle,
    OwnedWideString,
    OwnedAnsiString,
}

impl AbiType {
    pub fn native_type(self) -> dynwinrt_win32_contracts::NativeType {
        use dynwinrt_win32_contracts::NativeType;
        match self {
            Self::Bool32 => NativeType::Bool32,
            Self::I8 => NativeType::I8,
            Self::U8 => NativeType::U8,
            Self::I16 => NativeType::I16,
            Self::U16 => NativeType::U16,
            Self::I32 => NativeType::I32,
            Self::U32 => NativeType::U32,
            Self::I64 => NativeType::I64,
            Self::U64 => NativeType::U64,
            Self::F32 => NativeType::F32,
            Self::F64 => NativeType::F64,
            Self::Pointer | Self::OwnedWideString | Self::OwnedAnsiString => NativeType::Pointer,
            Self::FunctionPointer => NativeType::FunctionPointer,
            Self::Handle => NativeType::Handle,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Constness {
    Const,
    Mutable,
    Unspecified,
    Mixed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallingConvention {
    System,
    Cdecl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Subsystem {
    Winsock,
    GdiPlus,
    MediaFoundation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StringEncoding {
    Wide,
    Ansi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scalar {
    Bool8,
    Bool32,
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
    NativeIsize,
    NativeUsize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnumUnderlying {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumMember {
    pub name: String,
    pub value: i128,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumDefinition {
    pub namespace: String,
    pub name: String,
    pub underlying: EnumUnderlying,
    pub members: Vec<EnumMember>,
    pub is_flags: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeScalar {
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
    NativeIsize,
    NativeUsize,
}

impl NativeScalar {
    fn native_type(self, pointer_width: u8) -> dynwinrt_win32_contracts::NativeType {
        use dynwinrt_win32_contracts::NativeType;
        match self {
            Self::I8 => NativeType::I8,
            Self::U8 => NativeType::U8,
            Self::I16 => NativeType::I16,
            Self::U16 => NativeType::U16,
            Self::I32 => NativeType::I32,
            Self::U32 => NativeType::U32,
            Self::I64 => NativeType::I64,
            Self::U64 => NativeType::U64,
            Self::F32 => NativeType::F32,
            Self::F64 => NativeType::F64,
            Self::NativeIsize if pointer_width == 32 => NativeType::I32,
            Self::NativeIsize => NativeType::I64,
            Self::NativeUsize if pointer_width == 32 => NativeType::U32,
            Self::NativeUsize => NativeType::U64,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeAggregateKind {
    Struct,
    Union,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeFieldType {
    Scalar(NativeScalar),
    Guid,
    Pointer {
        cleanup: Cleanup,
    },
    Handle {
        cleanup: Cleanup,
    },
    Struct {
        name: String,
        layout: Box<NativeArchitectureLayout>,
        by_value_compatible: bool,
    },
    Union {
        name: String,
        layout: Box<NativeArchitectureLayout>,
        by_value_compatible: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeField {
    pub name: String,
    pub offset: usize,
    pub count: u32,
    pub typ: NativeFieldType,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeArchitectureLayout {
    pub size: usize,
    pub alignment: usize,
    pub fields: Vec<NativeField>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeLayout {
    pub namespace: String,
    pub name: String,
    pub kind: NativeAggregateKind,
    pub by_value_compatible: bool,
    pub require_explicit_output_contract: bool,
    pub output_fields: Vec<String>,
    pub x86: NativeArchitectureLayout,
    pub x64: NativeArchitectureLayout,
    pub arm64: NativeArchitectureLayout,
}

impl NativeLayout {
    pub(crate) fn result_fields(
        &self,
        pointer_width: u8,
    ) -> Vec<dynwinrt_win32_contracts::ResultFieldShape> {
        use dynwinrt_win32_contracts::{NativeType, ResultFieldShape};
        let layout = if pointer_width == 32 {
            &self.x86
        } else {
            &self.x64
        };
        self.output_fields
            .iter()
            .map(|name| {
                let field = layout
                    .fields
                    .iter()
                    .find(|field| field.name == *name)
                    .expect("validated native result field");
                let (typ, cleanup) = match field.typ {
                    NativeFieldType::Handle { cleanup } => (NativeType::Handle, cleanup),
                    NativeFieldType::Pointer { cleanup } => (NativeType::Pointer, cleanup),
                    NativeFieldType::Scalar(scalar) => {
                        (scalar.native_type(pointer_width), Cleanup::None)
                    }
                    NativeFieldType::Guid
                    | NativeFieldType::Struct { .. }
                    | NativeFieldType::Union { .. } => {
                        unreachable!("validated native result field type")
                    }
                };
                ResultFieldShape { typ, cleanup }
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValueType {
    Scalar(Scalar),
    Enum {
        namespace: String,
        name: String,
        underlying: EnumUnderlying,
    },
    Handle {
        namespace: String,
        name: String,
    },
    DataPointer,
    StringPointer(StringEncoding),
    FunctionPointer,
    NativeStructPointer {
        layout: NativeLayout,
    },
    NativeUnionPointer {
        layout: NativeLayout,
    },
    NativeStruct {
        layout: NativeLayout,
    },
    ScalarPointer {
        scalar: Scalar,
    },
    GuidPointer,
    NullPointer,
    ComInterface {
        name: String,
        iid: String,
    },
    StringPointerPointer(StringEncoding),
    OwnedStringOut(StringEncoding),
}

impl ValueType {
    pub fn com_output_name(&self) -> Option<&str> {
        let Self::ComInterface { name, .. } = self else {
            return None;
        };
        match name.as_str() {
            "ID2D1Factory" | "IDWriteFactory" => Some("Factory"),
            _ => name.strip_prefix("IMF").or_else(|| name.strip_prefix('I')),
        }
    }

    pub fn handle_name(&self) -> Option<String> {
        match self {
            Self::Handle { name, .. } => Some(name.clone()),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParameterContract {
    pub name: String,
    pub native_name: Option<(String, String)>,
    pub typ: ValueType,
    pub abi: AbiType,
    pub pointer_depth: u8,
    pub constness: Constness,
    pub direction: Direction,
    pub nullable: bool,
    pub reserved: bool,
    pub null_null_terminated: bool,
    pub cleanup: Cleanup,
    pub raw_handle_input: bool,
    pub call_scoped_com_input: bool,
    pub fixed_iid: Option<[u8; 16]>,
    pub consumes_resource: bool,
    pub resource_cleanup: Cleanup,
    pub buffer: Option<BufferContract>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BufferContract {
    pub count_parameter: Option<usize>,
    pub constant_count: Option<usize>,
    pub count_is_bytes: bool,
    pub element_size: usize,
    pub element_alignment: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionContract {
    pub namespace: String,
    pub container: String,
    pub name: String,
    pub dll: String,
    pub entry_point: String,
    pub parameters: Vec<ParameterContract>,
    pub return_type: Option<ValueType>,
    pub return_abi: Option<AbiType>,
    pub return_aggregate: Option<NativeLayout>,
    pub return_native_name: Option<(String, String)>,
    pub return_pointer_depth: u8,
    pub return_constness: Constness,
    pub return_cleanup: Cleanup,
    pub return_is_status: bool,
    pub success_rule: SuccessRule,
    pub capture_last_error: bool,
    pub calling_convention: CallingConvention,
    pub subsystem: Option<Subsystem>,
    pub enums: Vec<EnumDefinition>,
    pub call_contract: CallContract,
    pub result_contracts: Vec<ResultContract>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeParameter {
    pub abi: AbiType,
    pub direction: Direction,
    pub nullable: bool,
    pub cleanup: Cleanup,
    pub consumes_resource: bool,
    pub resource_cleanup: Cleanup,
    pub aggregate: Option<NativeLayout>,
    pub pointee_aggregate: Option<NativeLayout>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimePlan {
    pub dll: String,
    pub entry_point: String,
    pub parameters: Vec<RuntimeParameter>,
    pub return_abi: Option<AbiType>,
    pub return_aggregate: Option<NativeLayout>,
    pub return_cleanup: Cleanup,
    pub success_rule: SuccessRule,
    pub capture_last_error: bool,
    pub calling_convention: CallingConvention,
    pub call_contract: CallContract,
}

impl RuntimePlan {
    pub fn signature_shape(&self, pointer_width: u8) -> dynwinrt_win32_contracts::SignatureShape {
        use dynwinrt_win32_contracts::{NativeType, ParameterShape, SignatureShape};
        SignatureShape {
            pointer_width,
            parameters: self
                .parameters
                .iter()
                .map(|parameter| ParameterShape {
                    typ: parameter
                        .aggregate
                        .as_ref()
                        .map_or_else(|| parameter.abi.native_type(), |_| NativeType::Aggregate),
                    direction: parameter.direction,
                    cleanup: parameter.cleanup,
                    resource_cleanup: parameter.resource_cleanup,
                    consumes_resource: parameter.consumes_resource,
                    result_fields: parameter
                        .pointee_aggregate
                        .as_ref()
                        .map_or_else(Vec::new, |layout| layout.result_fields(pointer_width)),
                })
                .collect(),
            return_type: if self.return_aggregate.is_some() {
                Some(NativeType::Aggregate)
            } else {
                self.return_abi.map(AbiType::native_type)
            },
            return_cleanup: self.return_cleanup,
            success_rule: self.success_rule,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum EnumerationKind {
    Windows,
    ChildWindows,
    ThreadWindows,
    DisplayMonitors,
}

impl EnumerationKind {
    pub fn entry_point(self) -> &'static str {
        match self {
            Self::Windows => "EnumWindows",
            Self::ChildWindows => "EnumChildWindows",
            Self::ThreadWindows => "EnumThreadWindows",
            Self::DisplayMonitors => "EnumDisplayMonitors",
        }
    }

    pub fn callback_index(self) -> usize {
        match self {
            Self::Windows => 0,
            Self::ChildWindows | Self::ThreadWindows => 1,
            Self::DisplayMonitors => 2,
        }
    }

    pub fn handles(self) -> &'static [&'static str] {
        match self {
            Self::DisplayMonitors => &["HDC", "HMONITOR"],
            _ => &["HWND"],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Enumeration {
    pub name: String,
    pub kind: EnumerationKind,
    pub rect: Option<NativeLayout>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AsyncIoKind {
    Read,
    Write,
    ConnectNamedPipe,
    ReadDirectoryChanges,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AsyncIoRole {
    File,
    Pipe,
    Directory,
    Buffer,
    Count,
    Subtree,
    Filter,
    Transferred,
    Overlapped,
    NullCompletionRoutine,
}

impl AsyncIoKind {
    pub fn entry_point(self) -> &'static str {
        match self {
            Self::Read => "ReadFile",
            Self::Write => "WriteFile",
            Self::ConnectNamedPipe => "ConnectNamedPipe",
            Self::ReadDirectoryChanges => "ReadDirectoryChangesW",
        }
    }

    pub fn roles(self) -> &'static [AsyncIoRole] {
        use AsyncIoRole::*;
        match self {
            Self::Read | Self::Write => &[File, Buffer, Count, Transferred, Overlapped],
            Self::ConnectNamedPipe => &[Pipe, Overlapped],
            Self::ReadDirectoryChanges => &[
                Directory,
                Buffer,
                Count,
                Subtree,
                Filter,
                Transferred,
                Overlapped,
                NullCompletionRoutine,
            ],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoweredAsyncFunction {
    pub metadata_name: String,
    pub kind: AsyncIoKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PodFieldKey {
    Index(usize),
    Name(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PodFieldSemantics {
    Scalar,
    Bool8,
    Bool32,
    Char16,
    Enum {
        name: String,
        is_flags: bool,
        is_64bit: bool,
    },
    Handle {
        name: String,
    },
    Guid,
    NestedStruct {
        symbol: String,
    },
    AnonymousNestedAggregate,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoweredPodField {
    pub native_name: String,
    pub key: PodFieldKey,
    pub count: u32,
    pub typ: NativeFieldType,
    pub semantics: PodFieldSemantics,
    pub readonly: bool,
    pub has_utf16_text: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeBuilderFieldKind {
    InlineUtf16,
    Guid,
    Boolean,
    U16 {
        enum_name: Option<String>,
    },
    I32 {
        enum_name: Option<String>,
    },
    U32 {
        enum_name: Option<String>,
        allowed_bits: Option<u32>,
    },
    DataPointer {
        nullable: bool,
    },
    String {
        encoding: StringEncoding,
        nullable: bool,
    },
    CountedBuffer {
        length_field: String,
        nullable: bool,
    },
    BorrowedHandle {
        handle_name: Option<String>,
        cleanup: Cleanup,
        nullable: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeOutputFieldKind {
    U32,
    Resource {
        cleanup: Cleanup,
        handle_name: Option<String>,
    },
    OwnedBytes {
        length_field: String,
        cleanup: Cleanup,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoweredNativeBuilderField {
    pub native_name: String,
    pub stripped_name: String,
    pub kind: NativeBuilderFieldKind,
    pub optional: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoweredNativeOutputField {
    pub native_name: String,
    pub stripped_name: String,
    pub kind: NativeOutputFieldKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoweredNativeBuilder {
    pub layout_namespace: String,
    pub layout_name: String,
    pub canonical_name: String,
    pub size_field: Option<String>,
    pub fields: Vec<LoweredNativeBuilderField>,
    pub outputs: Vec<LoweredNativeOutputField>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoweredParameter {
    pub native_parameter_index: usize,
    pub raw_name: String,
    pub typ: ValueType,
    pub direction: Direction,
    pub constness: Constness,
    pub nullable: bool,
    pub raw_handle_input: bool,
    pub requires_managed_resource: bool,
    pub resource_cleanup: Cleanup,
    pub null_null_terminated: bool,
    pub minimum_bytes: Option<usize>,
    pub alignment: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoweredInput {
    FixedIid([u8; 16]),
    Surface {
        surface_index: usize,
        native_parameter_index: usize,
    },
    BufferLength {
        surface_index: usize,
        divisor: usize,
        abi: AbiType,
    },
    NullPointer,
    Zero(AbiType),
    NativeAggregate {
        surface_index: usize,
        layout: NativeLayout,
        nullable: bool,
        by_value: bool,
    },
    ScalarPointer {
        surface_index: usize,
        scalar: Scalar,
        nullable: bool,
    },
    ComInterface {
        surface_index: usize,
        iid: String,
        call_scoped: bool,
    },
    StringPointerPointer {
        surface_index: usize,
        encoding: StringEncoding,
        nullable: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoweredResultDelivery {
    Value,
    OwnedCom,
    Resource { handle_name: Option<String> },
    ResourceOrHandle { handle_name: Option<String> },
    OwnedString { nullable: bool },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoweredOutput {
    pub native_parameter_index: usize,
    pub raw_name: String,
    pub typ: ValueType,
    pub nullable: bool,
    pub output_index: usize,
    pub delivery: LoweredResultDelivery,
    pub may_be_unavailable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoweredReturn {
    pub typ: ValueType,
    pub delivery: LoweredResultDelivery,
    pub may_be_unavailable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoweredFunction {
    pub contract: FunctionContract,
    pub parameters: Vec<LoweredParameter>,
    pub inputs: Vec<LoweredInput>,
    pub runtime: RuntimePlan,
    pub outputs: Vec<LoweredOutput>,
    pub return_value: Option<LoweredReturn>,
    pub return_may_be_unavailable: bool,
}

impl LoweredFunction {
    pub fn native_layouts(&self) -> Vec<&NativeLayout> {
        let mut layouts = Vec::new();
        for input in &self.inputs {
            if let LoweredInput::NativeAggregate { layout, .. } = input {
                layouts.push(layout);
            }
        }
        for parameter in &self.runtime.parameters {
            if let Some(layout) = &parameter.aggregate {
                layouts.push(layout);
            }
            if let Some(layout) = &parameter.pointee_aggregate {
                layouts.push(layout);
            }
        }
        if let Some(layout) = &self.runtime.return_aggregate {
            layouts.push(layout);
        }
        layouts
    }
}

/// First failed check, independent of the diagnostic text and host language.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OmissionCode {
    AggregateField,
    AggregateOutput,
    AggregatePointerDepth,
    ArchitecturePolicy,
    Bitfield,
    BufferContract,
    ByValueAggregate,
    Callback,
    CallingConvention,
    Cleanup,
    ComInterfaceParam,
    ContractValidation,
    DataPointerDepth,
    DoubleNulString,
    EnumAbi,
    EnumCollision,
    EnumPointerDepth,
    ExplicitFunctionContract,
    FlexibleArray,
    FunctionPointerDepth,
    FunctionPolicy,
    GuidShape,
    HandlePointerDepth,
    LayoutCollision,
    MetadataCollision,
    MissingHandleOutOwnership,
    MissingHandleReturnOwnership,
    MissingStringOutOwnership,
    ModulePolicy,
    PointerAggregate,
    PointerReturn,
    ReservedParameter,
    ScalarPointerDepth,
    StringPointerDepth,
    UnboundedWritablePointer,
    UnknownNativeType,
    Variadic,
    VoidPointer,
    WritableHandleArray,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OmittedFunction {
    pub identity: String,
    pub code: OmissionCode,
    pub reason: String,
}

impl OmittedFunction {
    pub(crate) fn layout_collision(identity: String) -> Self {
        Self {
            identity,
            code: OmissionCode::LayoutCollision,
            reason: "referenced native aggregate layout identifier is ambiguous across namespaces"
                .into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoweredApis {
    pub namespace: String,
    pub class_name: String,
    pub functions: Vec<LoweredFunction>,
    pub enumerations: Vec<Enumeration>,
    pub async_functions: Vec<LoweredAsyncFunction>,
    pub omitted: Vec<OmittedFunction>,
}
