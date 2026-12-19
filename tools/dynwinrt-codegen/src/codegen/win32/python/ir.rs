// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Python projection IR for Flat Win32 bindings (`.py` + `.pyi`).

use std::collections::BTreeMap;

pub use super::super::shared::ir::{
    AbiType, AsyncIoKind, CallingConvention, Cleanup, Direction, EnumDefinition, EnumMember,
    EnumUnderlying, NativeAggregateKind, NativeBuilderFieldKind, NativeFieldType, NativeLayout,
    NativeOutputFieldKind, NativeScalar, OmittedFunction, PodFieldKey, PodFieldSemantics,
    RuntimePlan, Scalar, StringEncoding, Subsystem, SuccessRule, ValueType,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PySurfaceType {
    Bool,
    Int,
    Float,
    Enum(String),
    Handle(String),
    RawHandle(String),
    Buffer { writable: bool },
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
pub struct PyParameter {
    pub name: String,
    pub typ: PySurfaceType,
    pub nullable: bool,
    pub minimum_bytes: Option<usize>,
    pub alignment: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PyConversion {
    Bool8,
    Bool32,
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    U32Flags,
    I64,
    U64,
    Isize,
    Usize,
    F32,
    F64,
    Handle,
    DataPointer,
    WritableDataPointer,
    WideString,
    AnsiString,
    WideMultiString,
    AnsiMultiString,
    ResourceInput(Cleanup),
    ToInt,
    ToFloat,
    ToBool,
    ToResource,
    ToResourceOrHandle,
    ToOwnedString,
    ToOwnedCom,
    ToNativeAggregate,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PyInputExpression {
    Surface {
        parameter_index: usize,
        conversion: PyConversion,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PyOutputField {
    pub name: String,
    pub output_index: usize,
    pub typ: PySurfaceType,
    pub conversion: PyConversion,
    pub may_be_unavailable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PyReturnShape {
    Void,
    Direct {
        typ: PySurfaceType,
        conversion: PyConversion,
        may_be_unavailable: bool,
    },
    Structured {
        class_name: String,
        status: bool,
        return_value: Option<(PySurfaceType, PyConversion)>,
        return_may_be_unavailable: bool,
        outputs: Vec<PyOutputField>,
        last_error: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PyFunction {
    pub metadata_name: String,
    pub py_name: String,
    pub unicode_alias: Option<String>,
    pub parameters: Vec<PyParameter>,
    pub inputs: Vec<PyInputExpression>,
    pub runtime: RuntimePlan,
    pub return_shape: PyReturnShape,
    pub subsystem: Option<Subsystem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PyAsyncFunction {
    pub metadata_name: String,
    pub py_name: String,
    pub kind: AsyncIoKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PyConstantValue {
    Bool(bool),
    Int(i128),
    Float32Bits(u32),
    Float64Bits(u64),
    String(String),
    BrandedHandle { handle_name: String, value: i128 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PyConstant {
    pub name: String,
    pub value: PyConstantValue,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PyPodField {
    pub native_name: String,
    pub py_name: String,
    pub text_py_name: Option<String>,
    pub key: PodFieldKey,
    pub count: u32,
    pub typ: NativeFieldType,
    pub semantics: PodFieldSemantics,
    pub readonly: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PyPodStruct {
    pub symbol: String,
    pub factory_name: String,
    pub namespace: String,
    pub name: String,
    pub size_field: Option<String>,
    pub fields: Vec<PyPodField>,
    pub emit_size_const: bool,
    pub emit_alignment_const: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PyNativeBuilderField {
    pub native_name: String,
    pub py_name: String,
    pub kind: NativeBuilderFieldKind,
    pub optional: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PyNativeOutputField {
    pub native_name: String,
    pub py_name: String,
    pub extractor_name: String,
    pub kind: NativeOutputFieldKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PyNativeBuilder {
    pub layout_namespace: String,
    pub layout_name: String,
    pub canonical_name: String,
    pub factory_name: String,
    pub size_field: Option<String>,
    pub fields: Vec<PyNativeBuilderField>,
    pub outputs: Vec<PyNativeOutputField>,
    pub emit_size_const: bool,
    pub emit_alignment_const: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PyOpaqueLayout {
    pub symbol: String,
    pub factory_name: String,
    pub contains_pointers: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PyProjectedApis {
    pub namespace: String,
    pub class_name: String,
    pub functions: Vec<PyFunction>,
    pub enums: Vec<EnumDefinition>,
    pub constants: Vec<PyConstant>,
    pub native_layouts: BTreeMap<String, NativeLayout>,
    pub pod_structs: BTreeMap<String, PyPodStruct>,
    pub native_builders: Vec<PyNativeBuilder>,
    pub opaque_layouts: BTreeMap<String, PyOpaqueLayout>,
    pub enumerations: Vec<super::super::shared::ir::Enumeration>,
    pub async_functions: Vec<PyAsyncFunction>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PyProjectionResult {
    pub projected: PyProjectedApis,
    pub omitted: Vec<OmittedFunction>,
}

impl PyProjectionResult {
    pub fn complete_count(&self) -> usize {
        self.projected.functions.len()
            + self.projected.async_functions.len()
            + self.projected.enumerations.len()
    }
}
