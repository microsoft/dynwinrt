// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! JavaScript / TypeScript projection IR for Flat Win32 bindings.

use std::collections::BTreeMap;

pub use super::super::shared::ir::{
    AbiType, AsyncIoKind, BufferContract, CallContract, CallingConvention, Cleanup, Condition,
    Constness, Delivery, Direction, EnumDefinition, EnumMember, EnumUnderlying, FunctionContract,
    InputPredicate, NativeAggregateKind, NativeArchitectureLayout, NativeBuilderFieldKind,
    NativeField, NativeFieldType, NativeLayout, NativeOutputFieldKind, NativeScalar,
    OmittedFunction, OutputAction, OutputRule, ParameterContract, PodFieldKey, PodFieldSemantics,
    ResourceEffect, ResultContract, ResultOverride, ResultOwnership, ResultPolicy, ResultTarget,
    RuntimeParameter, RuntimePlan, Scalar, StringEncoding, Subsystem, SuccessRule, ValueType,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SurfaceType {
    Boolean,
    Number,
    BigInt,
    Enum(String),
    Handle(String),
    RawHandle(String),
    Buffer,
    String(StringEncoding),
    OwnedString { nullable: bool },
    MultiString(StringEncoding),
    ManagedResource(Option<String>),
    Resource(Option<String>),
    ResourceOrHandle(Option<String>),
    NativeStruct(String),
    NativeUnion(String),
    ComInterface(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceParameter {
    pub name: String,
    pub typ: SurfaceType,
    pub nullable: bool,
    pub minimum_bytes: Option<usize>,
    pub alignment: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputExpression {
    Surface {
        parameter_index: usize,
        conversion: Conversion,
    },
    BufferLength {
        parameter_index: usize,
        divisor: usize,
        abi: AbiType,
    },
    NullPointer,
    FixedIid([u8; 16]),
    Zero(AbiType),
    NativeAggregate {
        parameter_index: usize,
        layout: NativeLayout,
        nullable: bool,
        by_value: bool,
    },
    ScalarPointer {
        parameter_index: usize,
        scalar: Scalar,
        nullable: bool,
    },
    ComInterface {
        parameter_index: usize,
        iid: String,
        call_scoped: bool,
    },
    StringPointerPointer {
        parameter_index: usize,
        encoding: StringEncoding,
        nullable: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Conversion {
    Boolean8,
    Boolean,
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    U32Flags,
    I64,
    U64,
    F32,
    F64,
    Handle,
    DataPointer,
    WideString,
    AnsiString,
    WideMultiString,
    AnsiMultiString,
    ResourceInput(Cleanup),
    Number,
    BigInt,
    Resource,
    ResourceOrHandle,
    OwnedString,
    OwnedCom,
    NativeAggregate,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectedOutput {
    pub name: String,
    pub output_index: usize,
    pub typ: SurfaceType,
    pub conversion: Conversion,
    pub may_be_unavailable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReturnShape {
    Void,
    Direct {
        typ: SurfaceType,
        conversion: Conversion,
        may_be_unavailable: bool,
    },
    Object {
        status: bool,
        return_value: Option<(SurfaceType, Conversion)>,
        return_may_be_unavailable: bool,
        outputs: Vec<ProjectedOutput>,
        last_error: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectedFunction {
    pub metadata_name: String,
    pub js_name: String,
    pub unicode_alias: Option<String>,
    pub parameters: Vec<SurfaceParameter>,
    pub inputs: Vec<InputExpression>,
    pub runtime: RuntimePlan,
    pub return_shape: ReturnShape,
    pub subsystem: Option<Subsystem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectedConstantValue {
    Boolean(bool),
    Integer(i128),
    Float32Bits(u32),
    Float64Bits(u64),
    SignedBigInt(i64),
    UnsignedBigInt(u64),
    String(String),
    BrandedHandle {
        handle_name: String,
        signed: Option<i64>,
        unsigned: Option<u64>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectedConstant {
    pub name: String,
    pub value: ProjectedConstantValue,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectedPodField {
    pub native_name: String,
    pub js_name: String,
    pub text_js_name: Option<String>,
    pub key: PodFieldKey,
    pub count: u32,
    pub typ: NativeFieldType,
    pub semantics: PodFieldSemantics,
    pub readonly: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectedPodStruct {
    pub symbol: String,
    pub namespace: String,
    pub name: String,
    pub size_field: Option<String>,
    pub fields: Vec<ProjectedPodField>,
    pub emit_size_const: bool,
    pub emit_alignment_const: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectedAsyncFunction {
    pub metadata_name: String,
    pub js_name: String,
    pub kind: AsyncIoKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectedNativeBuilderField {
    pub native_name: String,
    pub surface_name: String,
    pub kind: NativeBuilderFieldKind,
    pub optional: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectedNativeOutputField {
    pub native_name: String,
    pub surface_name: String,
    pub kind: NativeOutputFieldKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectedNativeBuilder {
    pub layout_namespace: String,
    pub layout_name: String,
    pub js_name: String,
    pub size_field: Option<String>,
    pub fields: Vec<ProjectedNativeBuilderField>,
    pub outputs: Vec<ProjectedNativeOutputField>,
    pub emit_size_const: bool,
    pub emit_alignment_const: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectedApis {
    pub namespace: String,
    pub class_name: String,
    pub functions: Vec<ProjectedFunction>,
    pub enums: Vec<EnumDefinition>,
    pub constants: Vec<ProjectedConstant>,
    pub native_layouts: BTreeMap<String, NativeLayout>,
    pub pod_structs: BTreeMap<String, ProjectedPodStruct>,
    pub native_builders: Vec<ProjectedNativeBuilder>,
    pub enumerations: Vec<super::super::shared::ir::Enumeration>,
    pub async_functions: Vec<ProjectedAsyncFunction>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionResult {
    pub projected: ProjectedApis,
    pub omitted: Vec<OmittedFunction>,
}

impl ProjectionResult {
    pub fn complete_count(&self) -> usize {
        self.projected.functions.len()
            + self.projected.async_functions.len()
            + self.projected.enumerations.len()
    }
}
