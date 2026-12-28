// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Private native call planning and execution shared by WinRT and Classic COM.

use libffi::middle::Cif;
use std::sync::Arc;
use windows::core::{GUID, IInspectable, Interface};

use crate::{
    abi::{AbiType, AbiValue},
    call,
    call::ArgumentList,
    metadata_table::{MetadataTable, TypeHandle, TypeKind},
    value::WinRTValue,
};

pub(crate) fn system_cif(types: Vec<libffi::middle::Type>, result: libffi::middle::Type) -> Cif {
    #[cfg(all(windows, target_arch = "x86"))]
    {
        Cif::new_with_abi(types.into_iter(), result, libffi_sys::ffi_abi_FFI_STDCALL)
    }
    #[cfg(not(all(windows, target_arch = "x86")))]
    {
        Cif::new(types.into_iter(), result)
    }
}

#[derive(Debug)]
pub(crate) enum NativeCallValue {
    WinRt(WinRTValue),
    NativeStruct(crate::com::NativeStructValue),
    NativeUnion(crate::com::NativeUnionValue),
    Variant(crate::com::VariantValue),
    SafeArray(crate::com::SafeArrayValue),
    PropVariant(crate::com::PropVariantValue),
    ExcepInfo(crate::com::ExcepInfoValue),
    StatStg(crate::com::StatStgValue),
    FormatEtc(crate::com::FormatEtcValue),
    StgMedium(crate::com::StgMediumValue),
    AudioFormat(crate::com::AudioFormatValue),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CapturedHResultPlan {
    pub(crate) result_output_index: usize,
    pub(crate) excep_info_output_index: usize,
    pub(crate) arg_err_output_index: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ParameterType {
    WinRT(TypeHandle),
    Pointer,
    CoTaskMemWideString,
    Bstr {
        nullable: bool,
    },
    NativeStruct(Arc<crate::com::NativeStructLayout>),
    NativeStructPointer {
        layout: Arc<crate::com::NativeStructLayout>,
        nullable: bool,
    },
    NativeUnion(Arc<crate::com::NativeUnionLayout>),
    NativeUnionPointer {
        layout: Arc<crate::com::NativeUnionLayout>,
        nullable: bool,
    },
    Variant,
    VariantByValue,
    SafeArray {
        element: Option<crate::com::SafeArrayElementType>,
        interface_iid: Option<GUID>,
        nullable: bool,
    },
    PropVariant,
    DispatchParams,
    ExcepInfo,
    StatStg,
    FormatEtc,
    StgMedium,
    AudioFormat {
        nullable_input: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputCleanup {
    None,
    ComRelease,
    HStringDelete,
    CoTaskMemFree,
    BstrFree,
    VariantClear,
    SafeArrayDestroy,
    PropVariantClear,
    OwnedHandle(crate::com::OwnedHandleCleanup),
}

#[cfg(test)]
thread_local! {
    static CO_TASK_MEM_TEST_FREES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_co_task_mem_test_frees() {
    CO_TASK_MEM_TEST_FREES.set(0);
}

#[cfg(test)]
pub(crate) fn co_task_mem_test_frees() -> usize {
    CO_TASK_MEM_TEST_FREES.get()
}

impl OutputCleanup {
    pub(crate) unsafe fn cleanup(self, ptr: *mut std::ffi::c_void) {
        if ptr.is_null() {
            return;
        }
        match self {
            Self::None => {}
            Self::ComRelease => drop(unsafe { windows_core::IUnknown::from_raw(ptr) }),
            Self::HStringDelete => {
                let value: windows_core::HSTRING = unsafe { core::mem::transmute(ptr) };
                drop(value);
            }
            Self::CoTaskMemFree => unsafe {
                #[cfg(test)]
                CO_TASK_MEM_TEST_FREES.set(CO_TASK_MEM_TEST_FREES.get() + 1);
                windows::Win32::System::Com::CoTaskMemFree(Some(ptr));
            },
            Self::BstrFree => drop(unsafe { windows_core::BSTR::from_raw(ptr.cast()) }),
            Self::VariantClear => crate::com::automation::cleanup_variant(ptr),
            Self::SafeArrayDestroy => crate::com::automation::cleanup_safearray(ptr),
            Self::PropVariantClear => crate::com::automation::cleanup_propvariant(ptr),
            Self::OwnedHandle(handle_cleanup) => unsafe {
                handle_cleanup.cleanup_prepared_ptr(ptr);
            },
        }
    }
}

impl ParameterType {
    pub(crate) fn winrt(typ: TypeHandle) -> Self {
        Self::WinRT(typ)
    }

    pub(crate) fn pointer() -> Self {
        Self::Pointer
    }

    pub(crate) fn co_task_mem_wide_string() -> Self {
        Self::CoTaskMemWideString
    }

    pub(crate) fn bstr(nullable: bool) -> Self {
        Self::Bstr { nullable }
    }

    pub(crate) fn native_struct(layout: Arc<crate::com::NativeStructLayout>) -> Self {
        Self::NativeStruct(layout)
    }

    pub(crate) fn native_struct_pointer(
        layout: Arc<crate::com::NativeStructLayout>,
        nullable: bool,
    ) -> Self {
        Self::NativeStructPointer { layout, nullable }
    }

    pub(crate) fn native_union_pointer(
        layout: Arc<crate::com::NativeUnionLayout>,
        nullable: bool,
    ) -> Self {
        Self::NativeUnionPointer { layout, nullable }
    }

    pub(crate) fn native_union(layout: Arc<crate::com::NativeUnionLayout>) -> Self {
        Self::NativeUnion(layout)
    }

    pub(crate) fn variant() -> Self {
        Self::Variant
    }

    pub(crate) fn variant_by_value() -> Self {
        Self::VariantByValue
    }

    pub(crate) fn safe_array(element: Option<crate::com::SafeArrayElementType>) -> Self {
        Self::SafeArray {
            element,
            interface_iid: None,
            nullable: false,
        }
    }

    pub(crate) fn interface_safe_array(iid: GUID) -> Self {
        Self::SafeArray {
            element: Some(crate::com::SafeArrayElementType::Unknown),
            interface_iid: Some(iid),
            nullable: false,
        }
    }

    pub(crate) fn nullable_safe_array(
        element: crate::com::SafeArrayElementType,
        interface_iid: Option<GUID>,
    ) -> Self {
        Self::SafeArray {
            element: Some(element),
            interface_iid,
            nullable: true,
        }
    }

    pub(crate) fn prop_variant() -> Self {
        Self::PropVariant
    }

    pub(crate) fn dispatch_params() -> Self {
        Self::DispatchParams
    }

    pub(crate) fn excep_info() -> Self {
        Self::ExcepInfo
    }

    pub(crate) fn stat_stg() -> Self {
        Self::StatStg
    }

    pub(crate) fn format_etc() -> Self {
        Self::FormatEtc
    }

    pub(crate) fn stg_medium() -> Self {
        Self::StgMedium
    }

    pub(crate) fn audio_format(nullable_input: bool) -> Self {
        Self::AudioFormat { nullable_input }
    }

    pub(crate) fn as_winrt(&self) -> Option<&TypeHandle> {
        match self {
            Self::WinRT(typ) => Some(typ),
            Self::Pointer
            | Self::CoTaskMemWideString
            | Self::Bstr { .. }
            | Self::NativeStruct(_)
            | Self::NativeStructPointer { .. }
            | Self::NativeUnion(_)
            | Self::NativeUnionPointer { .. }
            | Self::Variant
            | Self::VariantByValue
            | Self::SafeArray { .. }
            | Self::PropVariant
            | Self::DispatchParams
            | Self::ExcepInfo
            | Self::StatStg
            | Self::FormatEtc
            | Self::StgMedium
            | Self::AudioFormat { .. } => None,
        }
    }

    pub(crate) fn native_struct_layout(&self) -> Option<&Arc<crate::com::NativeStructLayout>> {
        match self {
            Self::NativeStruct(layout) | Self::NativeStructPointer { layout, .. } => Some(layout),
            Self::WinRT(_)
            | Self::Pointer
            | Self::CoTaskMemWideString
            | Self::Bstr { .. }
            | Self::NativeUnion(_)
            | Self::NativeUnionPointer { .. }
            | Self::Variant
            | Self::VariantByValue
            | Self::SafeArray { .. }
            | Self::PropVariant
            | Self::DispatchParams
            | Self::ExcepInfo
            | Self::StatStg
            | Self::FormatEtc
            | Self::StgMedium
            | Self::AudioFormat { .. } => None,
        }
    }

    pub(crate) fn native_union_layout(&self) -> Option<&Arc<crate::com::NativeUnionLayout>> {
        match self {
            Self::NativeUnion(layout) | Self::NativeUnionPointer { layout, .. } => Some(layout),
            _ => None,
        }
    }

    pub(crate) fn is_native_union(&self) -> bool {
        matches!(self, Self::NativeUnion(_))
    }

    pub(crate) fn is_native_struct(&self) -> bool {
        matches!(self, Self::NativeStruct(_))
    }

    pub(crate) fn is_native_struct_pointer(&self) -> bool {
        matches!(self, Self::NativeStructPointer { .. })
    }

    pub(crate) fn is_nullable_native_struct_pointer(&self) -> bool {
        matches!(self, Self::NativeStructPointer { nullable: true, .. })
    }

    pub(crate) fn is_nullable_native_union_pointer(&self) -> bool {
        matches!(self, Self::NativeUnionPointer { nullable: true, .. })
    }

    pub(crate) fn is_variant(&self) -> bool {
        matches!(self, Self::Variant)
    }

    pub(crate) fn is_bstr(&self) -> bool {
        matches!(self, Self::Bstr { .. })
    }

    pub(crate) fn is_nullable_bstr(&self) -> bool {
        matches!(self, Self::Bstr { nullable: true })
    }

    pub(crate) fn is_variant_by_value(&self) -> bool {
        matches!(self, Self::VariantByValue)
    }

    pub(crate) fn is_safe_array(&self) -> bool {
        matches!(self, Self::SafeArray { .. })
    }

    pub(crate) fn safe_array_element(&self) -> Option<crate::com::SafeArrayElementType> {
        match self {
            Self::SafeArray { element, .. } => *element,
            _ => None,
        }
    }

    pub(crate) fn safe_array_interface_iid(&self) -> Option<GUID> {
        match self {
            Self::SafeArray { interface_iid, .. } => *interface_iid,
            _ => None,
        }
    }

    pub(crate) fn is_nullable_safe_array(&self) -> bool {
        matches!(self, Self::SafeArray { nullable: true, .. })
    }

    pub(crate) fn is_prop_variant(&self) -> bool {
        matches!(self, Self::PropVariant)
    }

    pub(crate) fn is_dispatch_params(&self) -> bool {
        matches!(self, Self::DispatchParams)
    }

    pub(crate) fn is_excep_info(&self) -> bool {
        matches!(self, Self::ExcepInfo)
    }

    pub(crate) fn is_stat_stg(&self) -> bool {
        matches!(self, Self::StatStg)
    }

    pub(crate) fn is_format_etc(&self) -> bool {
        matches!(self, Self::FormatEtc)
    }

    pub(crate) fn is_stg_medium(&self) -> bool {
        matches!(self, Self::StgMedium)
    }

    pub(crate) fn is_audio_format(&self) -> bool {
        matches!(self, Self::AudioFormat { .. })
    }

    pub(crate) fn is_nullable_audio_format_input(&self) -> bool {
        matches!(
            self,
            Self::AudioFormat {
                nullable_input: true
            }
        )
    }

    pub(crate) fn is_array(&self) -> bool {
        self.as_winrt().is_some_and(TypeHandle::is_array)
    }

    pub(crate) fn is_struct(&self) -> bool {
        matches!(self, Self::WinRT(typ) if matches!(typ.kind(), TypeKind::Struct(_)))
    }

    pub(crate) fn is_u32(&self) -> bool {
        matches!(self, Self::WinRT(typ) if matches!(typ.kind(), TypeKind::U32))
    }

    pub(crate) fn is_guid(&self) -> bool {
        matches!(self, Self::WinRT(typ) if matches!(typ.kind(), TypeKind::Guid))
    }

    pub(crate) fn supports_in_out(&self) -> bool {
        matches!(
            self,
            Self::Pointer
                | Self::Bstr { .. }
                | Self::NativeStruct(_)
                | Self::NativeStructPointer { .. }
                | Self::NativeUnion(_)
                | Self::StgMedium
        ) || self.is_in_out_scalar()
            || self.is_struct()
    }

    pub(crate) fn is_in_out_scalar(&self) -> bool {
        matches!(
            self,
            Self::WinRT(typ)
                if matches!(
                    typ.kind(),
                    TypeKind::Bool
                        | TypeKind::I8
                        | TypeKind::U8
                        | TypeKind::I16
                        | TypeKind::U16
                        | TypeKind::Char16
                        | TypeKind::I32
                        | TypeKind::U32
                        | TypeKind::I64
                        | TypeKind::U64
                        | TypeKind::F32
                        | TypeKind::F64
                        | TypeKind::HResult
                        | TypeKind::Enum(_)
                        | TypeKind::Guid
                )
        )
    }

    pub(crate) fn abi_type(&self) -> AbiType {
        match self {
            Self::WinRT(typ) => typ.abi_type(),
            Self::Pointer
            | Self::CoTaskMemWideString
            | Self::Bstr { .. }
            | Self::NativeStructPointer { .. }
            | Self::NativeUnionPointer { .. }
            | Self::Variant
            | Self::SafeArray { .. }
            | Self::PropVariant
            | Self::DispatchParams
            | Self::ExcepInfo
            | Self::StatStg
            | Self::FormatEtc
            | Self::StgMedium
            | Self::AudioFormat { .. } => AbiType::Ptr,
            Self::NativeStruct(_) | Self::NativeUnion(_) | Self::VariantByValue => {
                panic!("aggregate values do not have a scalar AbiType")
            }
        }
    }

    pub(crate) fn libffi_type(&self) -> libffi::middle::Type {
        match self {
            Self::WinRT(typ) => typ.libffi_type(),
            Self::Pointer
            | Self::CoTaskMemWideString
            | Self::Bstr { .. }
            | Self::NativeStructPointer { .. }
            | Self::NativeUnionPointer { .. }
            | Self::Variant
            | Self::SafeArray { .. }
            | Self::PropVariant
            | Self::DispatchParams
            | Self::ExcepInfo
            | Self::StatStg
            | Self::FormatEtc
            | Self::StgMedium
            | Self::AudioFormat { .. } => libffi::middle::Type::pointer(),
            Self::NativeStruct(layout) => layout.libffi_type(),
            Self::NativeUnion(layout) => layout.libffi_type(),
            Self::VariantByValue => variant_by_value_libffi_type(),
        }
    }

    pub(crate) fn array_element_type(&self) -> TypeHandle {
        self.as_winrt()
            .expect("native pointer is not an array")
            .array_element_type()
    }

    pub(crate) fn default_struct_value(&self) -> crate::metadata_table::ValueTypeData {
        crate::metadata_table::ValueTypeData::new(
            self.as_winrt().expect("native pointer is not a struct"),
        )
    }

    pub(crate) fn default_value(&self) -> WinRTValue {
        match self {
            Self::WinRT(typ) => typ.default_winrt_value(),
            Self::Pointer => WinRTValue::RawPtr(std::ptr::null_mut()),
            Self::CoTaskMemWideString => WinRTValue::RawPtr(std::ptr::null_mut()),
            Self::Bstr { .. } => panic!("BSTR storage is allocated by the dynamic executor"),
            Self::NativeStruct(_)
            | Self::NativeStructPointer { .. }
            | Self::NativeUnion(_)
            | Self::NativeUnionPointer { .. }
            | Self::Variant
            | Self::VariantByValue
            | Self::SafeArray { .. }
            | Self::PropVariant
            | Self::DispatchParams
            | Self::ExcepInfo
            | Self::StatStg
            | Self::FormatEtc
            | Self::StgMedium
            | Self::AudioFormat { .. } => {
                panic!("native POD storage is allocated by the dynamic executor")
            }
        }
    }

    pub(crate) fn from_out(&self, ptr: *mut std::ffi::c_void) -> crate::result::Result<WinRTValue> {
        match self {
            Self::WinRT(typ) => typ.from_out(ptr),
            Self::Pointer
            | Self::CoTaskMemWideString
            | Self::Bstr { .. }
            | Self::NativeStructPointer { .. }
            | Self::NativeUnionPointer { .. } => Ok(WinRTValue::RawPtr(ptr)),
            Self::NativeStruct(_)
            | Self::NativeUnion(_)
            | Self::Variant
            | Self::VariantByValue
            | Self::SafeArray { .. }
            | Self::PropVariant
            | Self::DispatchParams
            | Self::ExcepInfo
            | Self::StatStg
            | Self::FormatEtc
            | Self::StgMedium
            | Self::AudioFormat { .. } => {
                unreachable!("native POD output conversion uses NativeStructValue")
            }
        }
    }

    pub(crate) fn from_out_value(&self, value: &AbiValue) -> crate::result::Result<WinRTValue> {
        match (self, value) {
            (Self::WinRT(typ), value) => typ.from_out_value(value),
            (
                Self::Pointer
                | Self::CoTaskMemWideString
                | Self::Bstr { .. }
                | Self::NativeStructPointer { .. }
                | Self::NativeUnionPointer { .. },
                AbiValue::Pointer(ptr),
            ) => Ok(WinRTValue::RawPtr(*ptr)),
            (
                Self::Pointer
                | Self::CoTaskMemWideString
                | Self::Bstr { .. }
                | Self::NativeStructPointer { .. }
                | Self::NativeUnionPointer { .. },
                value,
            ) => Err(crate::result::Error::InvalidTypeAbiToWinRT(
                TypeKind::Object,
                value.abi_type(),
            )),
            (
                Self::NativeStruct(_)
                | Self::NativeUnion(_)
                | Self::Variant
                | Self::VariantByValue
                | Self::SafeArray { .. }
                | Self::PropVariant
                | Self::DispatchParams
                | Self::ExcepInfo
                | Self::StatStg
                | Self::FormatEtc
                | Self::StgMedium
                | Self::AudioFormat { .. },
                _,
            ) => {
                unreachable!("native POD output conversion uses NativeStructValue")
            }
        }
    }

    pub(crate) fn default_output_cleanup(&self) -> OutputCleanup {
        match self {
            Self::WinRT(typ) if typ.kind().is_com_pointer() => OutputCleanup::ComRelease,
            Self::WinRT(typ) if matches!(typ.kind(), TypeKind::HString) => {
                OutputCleanup::HStringDelete
            }
            Self::Variant => OutputCleanup::VariantClear,
            Self::SafeArray { .. } => OutputCleanup::SafeArrayDestroy,
            Self::PropVariant => OutputCleanup::PropVariantClear,
            Self::ExcepInfo => OutputCleanup::None,
            Self::StatStg => OutputCleanup::None,
            Self::FormatEtc => OutputCleanup::None,
            Self::StgMedium => OutputCleanup::None,
            Self::AudioFormat { .. } => OutputCleanup::None,
            Self::Bstr { .. } => OutputCleanup::BstrFree,
            Self::CoTaskMemWideString => OutputCleanup::CoTaskMemFree,
            Self::WinRT(_)
            | Self::Pointer
            | Self::NativeStruct(_)
            | Self::NativeStructPointer { .. }
            | Self::NativeUnion(_)
            | Self::NativeUnionPointer { .. }
            | Self::VariantByValue
            | Self::DispatchParams => OutputCleanup::None,
        }
    }
}

fn variant_by_value_libffi_type() -> libffi::middle::Type {
    use libffi::middle::Type;

    let mut fields = vec![Type::u16(), Type::u16(), Type::u16(), Type::u16()];
    #[cfg(target_pointer_width = "64")]
    fields.extend([Type::u64(), Type::u64()]);
    #[cfg(target_pointer_width = "32")]
    fields.push(Type::u64());
    Type::structure(fields)
}

/// How a parameter is passed at the ABI level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamKind {
    In,
    Out,
    /// Optional output pointer. The logical input is a Boolean request flag;
    /// the native ABI receives either stable output storage or null.
    OptionalOut,
    InOut {
        nullable: bool,
    },
    /// FillArray: caller allocates buffer, callee fills it.
    /// ABI expands to 2 params: (u32 capacity, T* items).
    OutFillArray,
}

#[derive(Debug, Clone)]
pub struct Parameter {
    pub(crate) typ: ParameterType,
    pub(crate) fill_count_output: Option<usize>,
    pub(crate) expected_iid: Option<GUID>,
    pub(crate) output_cleanup: OutputCleanup,
    pub(crate) canonical_format_input: Option<usize>,
    /// Index in the method result vector for out and FillArray parameters.
    pub value_index: usize,
    /// Index in the caller-provided argument slice. FillArray parameters have
    /// both an input index (capacity buffer) and an output index (filled data).
    pub input_index: Option<usize>,
    pub kind: ParamKind,
}

impl Parameter {
    pub fn is_input(&self) -> bool {
        matches!(
            self.kind,
            ParamKind::In | ParamKind::OptionalOut | ParamKind::InOut { .. }
        )
    }

    pub fn is_out(&self) -> bool {
        matches!(
            self.kind,
            ParamKind::Out
                | ParamKind::OptionalOut
                | ParamKind::InOut { .. }
                | ParamKind::OutFillArray
        )
    }

    pub fn is_in_out(&self) -> bool {
        matches!(self.kind, ParamKind::InOut { .. })
    }

    pub(crate) fn is_nullable_in_out(&self) -> bool {
        matches!(self.kind, ParamKind::InOut { nullable: true })
    }

    pub fn is_optional_out(&self) -> bool {
        self.kind == ParamKind::OptionalOut
    }

    pub fn is_fill_array(&self) -> bool {
        self.kind == ParamKind::OutFillArray
    }

    pub(crate) unsafe fn cleanup_failed_pointer(&self, ptr: *mut std::ffi::c_void) {
        unsafe { self.output_cleanup.cleanup(ptr) };
    }
}

#[derive(Debug, Clone)]
pub(crate) struct AbiMethodSignature {
    uncounted_fill: bool,
    out_count: usize,
    input_count: usize,
    parameters: Vec<Parameter>,
    return_kind: MethodReturn,
    #[allow(dead_code)]
    is_opaque: bool,
    #[allow(dead_code)]
    table: Arc<MetadataTable>,
}

#[derive(Debug, Clone)]
pub(crate) enum MethodReturn {
    HResult,
    SemanticHResult,
    OutputsOnSuccess {
        empty_status: i32,
    },
    PreservedHResult,
    CapturedHResult(CapturedHResultPlan),
    Void,
    Value {
        typ: ParameterType,
        cleanup: OutputCleanup,
    },
}

impl MethodReturn {
    fn libffi_type(&self) -> libffi::middle::Type {
        match self {
            Self::HResult
            | Self::SemanticHResult
            | Self::OutputsOnSuccess { .. }
            | Self::PreservedHResult
            | Self::CapturedHResult(_) => libffi::middle::Type::i32(),
            Self::Void => libffi::middle::Type::void(),
            Self::Value { typ, .. } => typ.libffi_type(),
        }
    }
}

impl AbiMethodSignature {
    pub(crate) fn parameters(&self) -> &[Parameter] {
        &self.parameters
    }

    pub(crate) fn new(table: &Arc<MetadataTable>) -> Self {
        AbiMethodSignature {
            uncounted_fill: false,
            out_count: 0,
            input_count: 0,
            parameters: Vec::new(),
            return_kind: MethodReturn::HResult,
            is_opaque: false,
            table: Arc::clone(table),
        }
    }

    pub(crate) fn add_in_type(mut self, typ: ParameterType) -> Self {
        let input_index = self.input_count;
        self.input_count += 1;
        let expected_iid = typ.as_winrt().and_then(try_expected_object_iid);
        self.parameters.push(Parameter {
            kind: ParamKind::In,
            fill_count_output: None,
            typ,
            expected_iid,
            output_cleanup: OutputCleanup::None,
            canonical_format_input: None,
            value_index: input_index,
            input_index: Some(input_index),
        });
        self
    }

    pub(crate) fn add_out_type(mut self, typ: ParameterType) -> Self {
        let cleanup = typ.default_output_cleanup();
        self = self.add_out_type_with_cleanup(typ, cleanup);
        self
    }

    pub(crate) fn add_out_type_with_cleanup(
        mut self,
        typ: ParameterType,
        output_cleanup: OutputCleanup,
    ) -> Self {
        self.parameters.push(Parameter {
            kind: ParamKind::Out,
            fill_count_output: None,
            typ,
            expected_iid: None,
            output_cleanup,
            canonical_format_input: None,
            value_index: self.out_count,
            input_index: None,
        });
        self.out_count += 1;
        self
    }

    pub(crate) fn add_optional_out_type_with_cleanup(
        mut self,
        typ: ParameterType,
        output_cleanup: OutputCleanup,
    ) -> Self {
        let input_index = self.input_count;
        self.input_count += 1;
        self.parameters.push(Parameter {
            kind: ParamKind::OptionalOut,
            fill_count_output: None,
            typ,
            expected_iid: None,
            output_cleanup,
            canonical_format_input: None,
            value_index: self.out_count,
            input_index: Some(input_index),
        });
        self.out_count += 1;
        self
    }

    #[cfg(test)]
    pub(crate) fn add_in_out_type(self, typ: ParameterType) -> Self {
        let cleanup = typ.default_output_cleanup();
        self.add_in_out_type_with_cleanup(typ, cleanup, false)
    }

    pub(crate) fn add_in_out_type_with_cleanup(
        mut self,
        typ: ParameterType,
        output_cleanup: OutputCleanup,
        nullable: bool,
    ) -> Self {
        assert!(
            typ.supports_in_out(),
            "in/out currently supports native scalars, pointers, enums, and structs"
        );
        let input_index = self.input_count;
        self.input_count += 1;
        let expected_iid = typ.as_winrt().and_then(try_expected_object_iid);
        self.parameters.push(Parameter {
            kind: ParamKind::InOut { nullable },
            fill_count_output: None,
            typ,
            expected_iid,
            output_cleanup,
            canonical_format_input: None,
            value_index: self.out_count,
            input_index: Some(input_index),
        });
        self.out_count += 1;
        self
    }

    pub(crate) fn add_out_fill_type(mut self, typ: ParameterType) -> Self {
        let input_index = self.input_count;
        self.input_count += 1;
        self.parameters.push(Parameter {
            kind: ParamKind::OutFillArray,
            fill_count_output: None,
            typ,
            expected_iid: None,
            output_cleanup: OutputCleanup::None,
            canonical_format_input: None,
            value_index: self.out_count,
            input_index: Some(input_index),
        });
        self.out_count += 1;
        self
    }

    pub(crate) fn without_fill_count(mut self) -> Self {
        self.uncounted_fill = true;
        self
    }

    fn plan_fill_count(&mut self) {
        // Legacy GetMany signatures encode the count as a trailing UInt32 out.
        // Only the projection knows whether that slot is actually ordinary data.
        if !self.uncounted_fill
            && let Some(last) = self.parameters.last()
            && last.kind == ParamKind::Out
            && last.typ.is_u32()
        {
            let index = last.value_index;
            for fill in self.parameters.iter_mut().filter(|p| p.is_fill_array()) {
                fill.fill_count_output = Some(index);
            }
        }
    }

    fn compute_call_strategy(&self) -> CallStrategy {
        use libffi::middle::Type;
        let mut types: Vec<Type> = Vec::with_capacity(self.parameters.len() + 1);
        types.push(Type::pointer()); // com object's this pointer
        for param in &self.parameters {
            if param.is_fill_array() {
                // FillArray: UINT32 capacity, T* items
                types.push(Type::u32());
                types.push(Type::pointer());
            } else if param.typ.is_array() {
                if param.is_out() {
                    // ReceiveArray: UINT32* out_length, T** out_data
                    types.push(Type::pointer());
                    types.push(Type::pointer());
                } else {
                    // PassArray: UINT32 length, T* data
                    types.push(Type::u32());
                    types.push(Type::pointer());
                }
            } else if param.is_out() {
                types.push(Type::pointer());
            } else {
                types.push(param.typ.libffi_type());
            }
        }
        let in_count = self.parameters.iter().filter(|p| p.is_input()).count();
        let has_complex_param = self.parameters.iter().any(|p| {
            p.typ.is_array()
                || p.is_fill_array()
                || p.is_in_out()
                || p.is_optional_out()
                || p.typ.is_struct()
                || p.typ.native_struct_layout().is_some()
                || p.typ.native_union_layout().is_some()
                || p.typ.is_variant()
                || p.typ.is_bstr()
                || p.typ.is_variant_by_value()
                || p.typ.is_safe_array()
                || p.typ.is_prop_variant()
                || p.typ.is_dispatch_params()
                || p.typ.is_excep_info()
                || p.typ.is_stat_stg()
                || p.typ.is_format_etc()
                || p.typ.is_stg_medium()
                || p.typ.is_audio_format()
        });

        let is_direct_multi_in_param = |typ: &ParameterType| match typ {
            ParameterType::Pointer => true,
            ParameterType::WinRT(handle) => match handle.kind() {
                TypeKind::Bool
                | TypeKind::I8
                | TypeKind::U8
                | TypeKind::I16
                | TypeKind::U16
                | TypeKind::Char16
                | TypeKind::I32
                | TypeKind::U32
                | TypeKind::F32
                | TypeKind::F64
                | TypeKind::HString
                | TypeKind::HResult
                | TypeKind::Enum(_)
                | TypeKind::Object
                | TypeKind::Interface(_)
                | TypeKind::Delegate(_)
                | TypeKind::RuntimeClass(_)
                | TypeKind::Parameterized(_)
                | TypeKind::IAsyncAction
                | TypeKind::IAsyncActionWithProgress(_)
                | TypeKind::IAsyncOperation(_)
                | TypeKind::IAsyncOperationWithProgress(_) => true,
                TypeKind::I64 | TypeKind::U64 => cfg!(target_pointer_width = "64"),
                _ => false,
            },
            _ => false,
        };
        let is_direct_word_param = |typ: &ParameterType| {
            is_direct_multi_in_param(typ)
                && !matches!(
                    typ,
                    ParameterType::WinRT(handle)
                        if matches!(handle.kind(), TypeKind::F32 | TypeKind::F64)
                )
        };

        #[derive(Clone, Copy, PartialEq, Eq)]
        enum DirectReturnSupport {
            AnyDirect,
            ScalarValue,
            LibffiOnly,
        }
        let return_support = match &self.return_kind {
            MethodReturn::HResult
            | MethodReturn::SemanticHResult
            | MethodReturn::PreservedHResult
            | MethodReturn::Void => DirectReturnSupport::AnyDirect,
            MethodReturn::Value { typ, .. }
                if !typ.is_struct()
                    && typ.native_struct_layout().is_none()
                    && typ.native_union_layout().is_none()
                    && !typ.is_variant_by_value()
                    && !typ.is_bstr()
                    && !typ.is_variant()
                    && !typ.is_safe_array()
                    && !typ.is_prop_variant()
                    && !typ.is_dispatch_params()
                    && !typ.is_excep_info()
                    && !typ.is_stat_stg()
                    && !typ.is_format_etc()
                    && !typ.is_stg_medium()
                    && !typ.is_audio_format()
                    && typ.abi_type() != AbiType::Guid =>
            {
                DirectReturnSupport::ScalarValue
            }
            MethodReturn::CapturedHResult(_)
            | MethodReturn::OutputsOnSuccess { .. }
            | MethodReturn::Value { .. } => DirectReturnSupport::LibffiOnly,
        };

        let out_is_last = self.out_count == 0
            || (self.out_count == 1 && self.parameters.last().is_some_and(Parameter::is_out));

        // Classify array parameters
        let array_in_count = self
            .parameters
            .iter()
            .filter(|p| p.is_input() && p.typ.is_array())
            .count();
        let fill_out_count = self.parameters.iter().filter(|p| p.is_fill_array()).count();
        let array_out_count = self
            .parameters
            .iter()
            .filter(|p| p.is_out() && p.typ.is_array() && !p.is_fill_array())
            .count();
        let scalar_in_count = in_count - array_in_count;
        let scalar_out_count = self.out_count - fill_out_count - array_out_count;

        let returns_hresult = matches!(self.return_kind, MethodReturn::HResult);
        if return_support != DirectReturnSupport::LibffiOnly
            && !has_complex_param
            && out_is_last
            && self.out_count <= 1
        {
            match (in_count, self.out_count) {
                (0, 0) => return CallStrategy::Direct0In0Out,
                (0, 1) => return CallStrategy::Direct0In1Out,
                (1, 0) => {
                    let in_param = self.parameters.iter().find(|p| p.is_input()).unwrap();
                    if return_support == DirectReturnSupport::AnyDirect
                        || is_direct_multi_in_param(&in_param.typ)
                    {
                        return CallStrategy::Direct1In0Out;
                    }
                }
                (1, 1) => {
                    let in_param = self.parameters.iter().find(|p| p.is_input()).unwrap();
                    if return_support == DirectReturnSupport::AnyDirect
                        || is_direct_multi_in_param(&in_param.typ)
                    {
                        return CallStrategy::Direct1In1Out;
                    }
                }
                (2, 0) => {
                    let ok = if return_support == DirectReturnSupport::AnyDirect {
                        self.parameters
                            .iter()
                            .filter(|p| p.is_input())
                            .all(|p| is_direct_multi_in_param(&p.typ))
                    } else {
                        self.parameters
                            .iter()
                            .filter(|p| p.is_input())
                            .all(|p| is_direct_word_param(&p.typ))
                    };
                    if ok {
                        return CallStrategy::Direct2In0Out;
                    }
                }
                (2, 1) => {
                    let ok = if return_support == DirectReturnSupport::AnyDirect {
                        self.parameters
                            .iter()
                            .filter(|p| p.is_input())
                            .all(|p| is_direct_multi_in_param(&p.typ))
                    } else {
                        self.parameters
                            .iter()
                            .filter(|p| p.is_input())
                            .all(|p| is_direct_word_param(&p.typ))
                    };
                    if ok {
                        return CallStrategy::Direct2In1Out;
                    }
                }
                (3, 0) if return_support == DirectReturnSupport::AnyDirect => {
                    if self
                        .parameters
                        .iter()
                        .filter(|p| p.is_input())
                        .all(|p| is_direct_multi_in_param(&p.typ))
                    {
                        return CallStrategy::Direct3In0Out;
                    }
                }
                (3, 1) if return_support == DirectReturnSupport::AnyDirect => {
                    if self
                        .parameters
                        .iter()
                        .filter(|p| p.is_input())
                        .all(|p| is_direct_multi_in_param(&p.typ))
                    {
                        return CallStrategy::Direct3In1Out;
                    }
                }
                _ => {}
            }
        }

        // ReceiveArray only: fn(this, *mut u32, *mut *mut c_void) -> HRESULT
        if returns_hresult
            && scalar_in_count == 0
            && array_in_count == 0
            && array_out_count == 1
            && fill_out_count == 0
            && scalar_out_count == 0
        {
            CallStrategy::DirectReceiveArray
        // PassArray + 0 out: fn(this, u32, *const u8) -> HRESULT
        } else if returns_hresult
            && self.parameters.len() == 1
            && scalar_in_count == 0
            && array_in_count == 1
            && array_out_count == 0
            && fill_out_count == 0
            && scalar_out_count == 0
        {
            CallStrategy::DirectPassArray0Out
        // PassArray + 1 out: fn(this, u32, *const u8, out) -> HRESULT
        } else if returns_hresult
            && out_is_last
            && scalar_in_count == 0
            && array_in_count == 1
            && array_out_count == 0
            && fill_out_count == 0
            && scalar_out_count == 1
        {
            CallStrategy::DirectPassArray1Out
        // FillArray only: fn(this, u32, *mut u8) -> HRESULT
        } else if returns_hresult
            && scalar_in_count == 0
            && array_in_count == 0
            && fill_out_count == 1
            && array_out_count == 0
            && scalar_out_count == 0
        {
            CallStrategy::DirectFillArray
        // 1 scalar/HSTRING in + FillArray: fn(this, val, u32, *mut u8) -> HRESULT
        } else if returns_hresult
            && out_is_last
            && scalar_in_count == 1
            && array_in_count == 0
            && fill_out_count == 1
            && array_out_count == 0
            && scalar_out_count == 0
        {
            let in_param = self
                .parameters
                .iter()
                .find(|p| p.is_input() && !p.typ.is_array())
                .unwrap();
            if !in_param.typ.is_struct() {
                CallStrategy::Direct1InFillArray
            } else {
                CallStrategy::Libffi(system_cif(types, self.return_kind.libffi_type()))
            }
        } else {
            CallStrategy::Libffi(system_cif(types, self.return_kind.libffi_type()))
        }
    }

    pub(crate) fn build(mut self, index: usize) -> Method {
        self.plan_fill_count();
        let strategy = self.compute_call_strategy();
        Method::from_parts(
            MethodInfo {
                index,
                parameters: self.parameters,
                input_count: self.input_count,
                out_count: self.out_count,
                return_kind: self.return_kind,
            },
            Arc::new(PreparedCall(strategy)),
        )
    }

    /// Build a table-free, immutable `Arc<PreparedMethod>` for WinRT `MethodHandle`s.
    ///
    /// Retains zero `Arc<MetadataTable>` references so storing it inside `MetadataTable`
    /// never creates reference cycles.
    pub(crate) fn build_prepared(mut self, index: usize) -> Arc<PreparedMethod> {
        self.plan_fill_count();
        debug_assert!(matches!(self.return_kind, MethodReturn::HResult));
        let strategy = self.compute_call_strategy();
        let parameters = self
            .parameters
            .into_iter()
            .map(|parameter| {
                debug_assert!(matches!(
                    parameter.kind,
                    ParamKind::In | ParamKind::Out | ParamKind::OutFillArray
                ));
                debug_assert!(parameter.canonical_format_input.is_none());
                let typ = parameter.typ.as_winrt().expect("WinRT signature parameter");
                let array_element = typ.is_array().then(|| typ.array_element_type());
                PreparedParameter {
                    fill_count_output: parameter.fill_count_output,
                    typ: typ.kind(),
                    underlying_kind: typ.underlying_kind(),
                    expected_iid: parameter.expected_iid,
                    array_element_kind: array_element.as_ref().map(TypeHandle::kind),
                    array_element_expected_iid: array_element
                        .as_ref()
                        .and_then(try_expected_object_iid),
                    kind: parameter.kind,
                    output_cleanup: parameter.output_cleanup,
                    value_index: parameter.value_index,
                    input_index: parameter.input_index,
                }
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Arc::new(PreparedMethod {
            index,
            parameters,
            input_count: self.input_count,
            out_count: self.out_count,
            strategy: Arc::new(PreparedCall(strategy)),
        })
    }
}

pub(crate) fn lower_completed_method(
    table: &Arc<MetadataTable>,
    index: usize,
    parameters: Vec<(ParamKind, ParameterType, OutputCleanup)>,
    return_kind: MethodReturn,
    canonical_format_etc: Option<(usize, usize)>,
) -> Method {
    let mut signature = AbiMethodSignature::new(table);
    for (kind, typ, cleanup) in parameters {
        signature = match kind {
            ParamKind::In => {
                assert_eq!(cleanup, OutputCleanup::None);
                signature.add_in_type(typ)
            }
            ParamKind::Out => signature.add_out_type_with_cleanup(typ, cleanup),
            ParamKind::OptionalOut => signature.add_optional_out_type_with_cleanup(typ, cleanup),
            ParamKind::InOut { nullable } => {
                signature.add_in_out_type_with_cleanup(typ, cleanup, nullable)
            }
            ParamKind::OutFillArray => {
                assert_eq!(cleanup, OutputCleanup::None);
                signature.add_out_fill_type(typ)
            }
        };
    }
    signature.return_kind = return_kind;
    if let Some((input, output)) = canonical_format_etc {
        signature.parameters[output].canonical_format_input = Some(
            signature.parameters[input]
                .input_index
                .expect("validated canonical FORMATETC input parameter"),
        );
    }
    let mut method = signature.build(index);
    method.com_error_info = true;
    method
}

#[derive(Debug)]
pub struct MethodInfo {
    pub index: usize,
    pub parameters: Vec<Parameter>,
    pub input_count: usize,
    pub out_count: usize,
    pub(crate) return_kind: MethodReturn,
}

/// How a Method should be invoked — decided once at build time.
#[derive(Debug)]
enum CallStrategy {
    /// 0 in + 0 out.
    Direct0In0Out,
    /// 0 in + 1 out (getter).
    Direct0In1Out,
    /// 1 in + 0 out (setter / command, including HSTRING).
    Direct1In0Out,
    /// 1 in + 1 out (factory / query, including HSTRING).
    Direct1In1Out,
    /// 2 in + 0 out (scalar/pointer/HSTRING).
    Direct2In0Out,
    /// 2 in + 1 out (scalar/pointer/HSTRING).
    Direct2In1Out,
    /// 3 in + 0 out (scalar/pointer/HSTRING).
    Direct3In0Out,
    /// 3 in + 1 out (scalar/pointer/HSTRING).
    Direct3In1Out,
    /// ReceiveArray: fn(this, *mut u32, *mut *mut c_void) -> HRESULT.
    DirectReceiveArray,
    /// PassArray + 0 out: fn(this, u32, *const u8) -> HRESULT.
    DirectPassArray0Out,
    /// PassArray + 1 out: fn(this, u32, *const u8, out) -> HRESULT.
    DirectPassArray1Out,
    /// FillArray only: fn(this, u32, *mut u8) -> HRESULT.
    DirectFillArray,
    /// 1 scalar/HSTRING in + FillArray: fn(this, val, u32, *mut u8) -> HRESULT.
    Direct1InFillArray,
    /// General case → libffi via cached Cif.
    Libffi(Cif),
}

/// Owns only the completed ABI strategy, never metadata owners or call storage.
#[derive(Debug)]
pub(crate) struct PreparedCall(CallStrategy);

// Prepared CIFs own their type graphs and are immutable after construction.
// ffi_call only reads them; argument and output storage is invocation-local.
unsafe impl Send for PreparedCall {}
unsafe impl Sync for PreparedCall {}

/// Immutable, table-free WinRT parameter descriptor stored inside `PreparedMethod`.
#[derive(Debug)]
pub(crate) struct PreparedParameter {
    fill_count_output: Option<usize>,
    pub(crate) typ: TypeKind,
    pub(crate) underlying_kind: TypeKind,
    pub(crate) expected_iid: Option<GUID>,
    pub(crate) array_element_kind: Option<TypeKind>,
    pub(crate) array_element_expected_iid: Option<GUID>,
    pub(crate) kind: ParamKind,
    pub(crate) output_cleanup: OutputCleanup,
    pub(crate) value_index: usize,
    pub(crate) input_index: Option<usize>,
}

impl PreparedParameter {
    #[inline]
    fn is_input(&self) -> bool {
        matches!(self.kind, ParamKind::In)
    }

    #[inline]
    fn is_out(&self) -> bool {
        matches!(self.kind, ParamKind::Out | ParamKind::OutFillArray)
    }

    #[inline]
    fn is_fill_array(&self) -> bool {
        self.kind == ParamKind::OutFillArray
    }

    fn bind(&self, table: &Arc<MetadataTable>) -> Parameter {
        Parameter {
            fill_count_output: self.fill_count_output,
            typ: ParameterType::winrt(table.make(self.typ)),
            expected_iid: self.expected_iid,
            output_cleanup: self.output_cleanup,
            canonical_format_input: None,
            value_index: self.value_index,
            input_index: self.input_index,
            kind: self.kind,
        }
    }
}

/// Immutable, table-free prepared WinRT method shared across `MethodHandle`s.
///
/// Holds zero `Arc<MetadataTable>` references so storing `Arc<PreparedMethod>`
/// inside `MetadataTable` cannot create reference cycles.
#[derive(Debug)]
pub(crate) struct PreparedMethod {
    pub(crate) index: usize,
    pub(crate) parameters: Box<[PreparedParameter]>,
    pub(crate) input_count: usize,
    pub(crate) out_count: usize,
    pub(crate) strategy: Arc<PreparedCall>,
}

#[derive(Debug)]
pub struct Method {
    info: MethodInfo,
    strategy: Arc<PreparedCall>,
    required_handle_helpers: u8,
    com_error_info: bool,
}

fn try_expected_object_iid(typ: &TypeHandle) -> Option<GUID> {
    match typ.kind() {
        TypeKind::Object => Some(IInspectable::IID),
        TypeKind::Interface(iid) | TypeKind::Delegate(iid) => {
            (iid != GUID::zeroed()).then_some(iid)
        }
        TypeKind::IAsyncAction => Some(crate::metadata_table::IASYNC_ACTION),
        TypeKind::RuntimeClass(_)
        | TypeKind::Parameterized(_)
        | TypeKind::IAsyncActionWithProgress(_)
        | TypeKind::IAsyncOperation(_)
        | TypeKind::IAsyncOperationWithProgress(_) => typ.table().try_iid_kind_pure(typ.kind()),
        _ => None,
    }
}

enum ResolvedInputObject {
    Null,
    /// Provenance already matches the target IID; borrow the caller's pointer
    /// directly with zero `QueryInterface`, `AddRef`, `Release`, or replacement.
    Borrowed(*mut std::ffi::c_void),
    /// `QueryInterface` returned a fresh `+1` pointer for the target IID.
    Owned(windows_core::IUnknown),
}

#[inline]
fn resolve_input_object_for_iid(
    iid: &GUID,
    expected_sig: impl FnOnce() -> String,
    value: &WinRTValue,
) -> windows_core::Result<ResolvedInputObject> {
    // Null objects are always allowed (`WinRTValue::Null` projects as a null pointer).
    if value.is_null_object() {
        return Ok(ResolvedInputObject::Null);
    }
    // Raw pointers never satisfy a WinRT object parameter. Otherwise arbitrary
    // pointer bits could reach a typed COM slot without QueryInterface validation.
    if matches!(value, WinRTValue::RawPtr(_)) {
        return Err(windows_core::Error::new(
            windows_core::HRESULT(0x80070057u32 as i32),
            format!(
                "Refusing to pass a raw pointer as a typed COM parameter ({}). \
                 Use a Pointer signature for native pointers and handles; for \
                 COM parameters pass a real object (or one obtained via `.cast(IID)`).",
                expected_sig(),
            ),
        ));
    }

    let mut queried = std::ptr::null_mut();
    let hr = match value {
        WinRTValue::Object(object) if !object.as_raw().is_null() => {
            if object.matches_iid(iid) {
                return Ok(ResolvedInputObject::Borrowed(object.as_raw()));
            }
            unsafe { object.query(iid, &mut queried) }
        }
        WinRTValue::Async(async_info) if !async_info.info.as_raw().is_null() => unsafe {
            async_info.info.query(iid, &mut queried)
        },
        _ => {
            return Err(windows_core::Error::new(
                windows_core::HRESULT(0x80070057u32 as i32),
                format!(
                    "Expected object argument for {}, found {:?}",
                    expected_sig(),
                    value.get_type_kind()
                ),
            ));
        }
    };
    if let Err(error) = hr.ok() {
        if !queried.is_null() {
            unsafe { drop(windows_core::IUnknown::from_raw(queried)) };
        }
        return Err(error);
    }
    if queried.is_null() {
        return Err(windows_core::Error::from_hresult(windows_core::HRESULT(
            0x80004002u32 as i32,
        )));
    }
    Ok(ResolvedInputObject::Owned(unsafe {
        windows_core::IUnknown::from_raw(queried)
    }))
}

#[inline]
fn coerce_input_object_with_iid(
    iid: &GUID,
    expected_sig: impl FnOnce() -> String,
    value: &WinRTValue,
) -> windows_core::Result<Option<WinRTValue>> {
    match resolve_input_object_for_iid(iid, expected_sig, value)? {
        ResolvedInputObject::Null | ResolvedInputObject::Borrowed(_) => Ok(None),
        ResolvedInputObject::Owned(queried) => Ok(Some(unsafe {
            // Safety: `resolve_input_object_for_iid` obtained `queried` via a
            // successful `QueryInterface(iid)`.
            WinRTValue::object_from_verified_abi(queried, *iid, *iid == IInspectable::IID)
        })),
    }
}

pub(crate) fn coerce_input_object(
    expected: &TypeHandle,
    value: &WinRTValue,
) -> windows_core::Result<Option<WinRTValue>> {
    if !expected.kind().is_com_pointer() {
        return Ok(None);
    }
    let iid = try_expected_object_iid(expected).ok_or_else(|| {
        invalid_argument(&format!(
            "COM parameter {} has no valid WinRT interface IID",
            expected.display_name()
        ))
    })?;
    coerce_input_object_with_iid(&iid, || expected.display_name(), value)
}

pub(crate) fn array_element_types_match(expected: &TypeHandle, actual: &TypeHandle) -> bool {
    match (expected.kind(), actual.kind()) {
        (TypeKind::Struct(_), TypeKind::Struct(_)) | (TypeKind::Enum(_), TypeKind::Enum(_)) => {
            expected == actual
        }
        (TypeKind::Enum(_), actual) => expected.underlying_kind() == actual,
        (TypeKind::Char16, TypeKind::U16) | (TypeKind::U16, TypeKind::Char16) => true,
        (expected, actual) => expected == actual,
    }
}

pub(crate) fn validate_array_element_type(
    elem_type: &TypeHandle,
    role: &str,
) -> windows_core::Result<usize> {
    let elem_size = elem_type.try_element_size().ok_or_else(|| {
        invalid_argument(&format!(
            "Unsupported WinRT {role} element type {}",
            elem_type.display_name()
        ))
    })?;
    if elem_type.kind().is_com_pointer() && try_expected_object_iid(elem_type).is_none() {
        return Err(invalid_argument(&format!(
            "{role} element COM type {} has no valid WinRT interface IID",
            elem_type.display_name()
        )));
    }
    if !elem_type
        .table()
        .is_valid_closed_winrt_type_kind(elem_type.kind(), 0)
    {
        return Err(invalid_argument(&format!(
            "Unsupported WinRT {role} element type {}",
            elem_type.display_name()
        )));
    }
    Ok(elem_size)
}

fn validate_fill_array_input(
    expected: &TypeHandle,
    value: &WinRTValue,
) -> windows_core::Result<()> {
    if !expected.is_array() {
        return Err(invalid_argument(&format!(
            "FillArray parameter requires a WinRT array type, found {}",
            expected.display_name()
        )));
    }
    let element_type = expected.array_element_type();
    validate_array_element_type(&element_type, "FillArray")?;
    let array = value.as_array().ok_or_else(|| {
        invalid_argument(&format!(
            "Expected array argument for FillArray parameter {}, found {:?}",
            expected.display_name(),
            value.get_type_kind()
        ))
    })?;
    validate_array_element_type(&array.element_type, "FillArray")?;
    let element_type_matches = if element_type.kind().is_com_pointer() {
        array.element_type.kind().is_com_pointer()
    } else {
        array_element_types_match(&element_type, &array.element_type)
    };
    if !element_type_matches {
        return Err(invalid_argument(&format!(
            "FillArray element type mismatch: expected {}, received {}",
            element_type.display_name(),
            array.element_type.display_name(),
        )));
    }
    Ok(())
}

fn coerce_input_array(
    expected: &TypeHandle,
    value: &WinRTValue,
) -> windows_core::Result<Option<WinRTValue>> {
    coerce_input_array_with_element_iid(expected, None, value)
}

fn coerce_input_array_with_element_iid(
    expected: &TypeHandle,
    precomputed_element_iid: Option<GUID>,
    value: &WinRTValue,
) -> windows_core::Result<Option<WinRTValue>> {
    if !expected.is_array() {
        return Ok(None);
    }

    let element_type = expected.array_element_type();
    validate_array_element_type(&element_type, "PassArray")?;
    let array = value.as_array().ok_or_else(|| {
        windows_core::Error::new(
            windows_core::HRESULT(0x80070057u32 as i32),
            &format!(
                "Expected array argument for {}, found {:?}",
                expected.display_name(),
                value.get_type_kind()
            ),
        )
    })?;
    validate_array_element_type(&array.element_type, "PassArray")?;
    let object_iid = if element_type.kind().is_com_pointer() {
        Some(
            precomputed_element_iid
                .or_else(|| try_expected_object_iid(&element_type))
                .ok_or_else(|| {
                    invalid_argument(&format!(
                        "PassArray element COM type {} has no valid WinRT interface IID",
                        element_type.display_name()
                    ))
                })?,
        )
    } else {
        None
    };
    let is_object_array = object_iid.is_some();
    let element_type_matches = array_element_types_match(&element_type, &array.element_type);
    if !is_object_array && !element_type_matches {
        return Err(windows_core::Error::new(
            windows_core::HRESULT(0x80070057u32 as i32),
            &format!(
                "Array element type mismatch: expected {}, received {}",
                element_type.display_name(),
                array.element_type.display_name(),
            ),
        ));
    }

    let Some(element_iid) = object_iid else {
        // Raw and CoTaskMem arrays are already ABI-formatted for their
        // validated element_type, so matching element types need no per-element scan.
        if array.is_raw_or_cotaskmem() {
            return Ok(None);
        }
        // Values arrays may contain mismatched WinRTValues; validate in place
        // without allocating a discarded Vec<WinRTValue>.
        for index in 0..array.len() {
            let value = array.get(index);
            validate_array_element(&element_type, &value, index)?;
        }
        return Ok(None);
    };

    let mut values = Vec::with_capacity(array.len());
    let mut changed = false;
    for index in 0..array.len() {
        let value = array.get(index);
        if let Some(coerced) =
            coerce_input_object_with_iid(&element_iid, || element_type.display_name(), &value)?
        {
            values.push(coerced);
            changed = true;
        } else {
            values.push(value);
        }
    }

    Ok(changed
        .then(|| WinRTValue::Array(crate::array::ArrayData::from_values(element_type, &values))))
}

fn validate_input_struct(expected: &TypeHandle, value: &WinRTValue) -> windows_core::Result<()> {
    if !matches!(expected.kind(), TypeKind::Struct(_)) {
        return Ok(());
    }

    let actual = value.as_struct().ok_or_else(|| {
        windows_core::Error::new(
            windows_core::HRESULT(0x80070057u32 as i32),
            &format!(
                "Expected struct argument for {}, found {:?}",
                expected.display_name(),
                value.get_type_kind()
            ),
        )
    })?;
    if actual.type_handle() != expected {
        return Err(windows_core::Error::new(
            windows_core::HRESULT(0x80070057u32 as i32),
            &format!(
                "Struct type mismatch: expected {} ({} bytes, align {}), \
                 received {} ({} bytes, align {})",
                expected.display_name(),
                expected.size_of(),
                expected.align_of(),
                actual.type_handle().display_name(),
                actual.type_handle().size_of(),
                actual.type_handle().align_of(),
            ),
        ));
    }

    Ok(())
}

pub(crate) fn coerce_scalar_input(
    expected: &TypeHandle,
    value: &WinRTValue,
) -> windows_core::Result<Option<WinRTValue>> {
    let projected_alias = match (expected.kind(), value) {
        (TypeKind::I8, WinRTValue::I32(value)) => {
            Some(WinRTValue::I8(i8::try_from(*value).map_err(|_| {
                invalid_argument("I32 projection value does not fit the expected i8 ABI")
            })?))
        }
        (TypeKind::U8, WinRTValue::I32(value)) => {
            Some(WinRTValue::U8(u8::try_from(*value).map_err(|_| {
                invalid_argument("I32 projection value does not fit the expected u8 ABI")
            })?))
        }
        (TypeKind::Char16, WinRTValue::I32(value)) => {
            Some(WinRTValue::U16(u16::try_from(*value).map_err(|_| {
                invalid_argument("I32 projection value does not fit the expected char16 ABI")
            })?))
        }
        (TypeKind::Enum(_), WinRTValue::Enum { value, type_handle })
            if type_handle == expected && expected.underlying_kind() == TypeKind::U32 =>
        {
            Some(WinRTValue::U32(*value as u32))
        }
        _ => None,
    };
    if projected_alias.is_some() {
        return Ok(projected_alias);
    }

    let matches = match expected.kind() {
        TypeKind::Bool => matches!(value, WinRTValue::Bool(_)),
        TypeKind::I8 => matches!(value, WinRTValue::I8(_)),
        TypeKind::U8 => matches!(value, WinRTValue::U8(_)),
        TypeKind::I16 => matches!(value, WinRTValue::I16(_)),
        TypeKind::U16 | TypeKind::Char16 => matches!(value, WinRTValue::U16(_)),
        TypeKind::I32 => matches!(value, WinRTValue::I32(_)),
        TypeKind::U32 => matches!(value, WinRTValue::U32(_)),
        TypeKind::I64 => matches!(value, WinRTValue::I64(_)),
        TypeKind::U64 => matches!(value, WinRTValue::U64(_)),
        TypeKind::F32 => matches!(value, WinRTValue::F32(_)),
        TypeKind::F64 => matches!(value, WinRTValue::F64(_)),
        TypeKind::Guid => matches!(value, WinRTValue::Guid(_)),
        TypeKind::HString => matches!(value, WinRTValue::HString(_)),
        TypeKind::HResult => matches!(value, WinRTValue::HResult(_) | WinRTValue::I32(_)),
        TypeKind::Enum(_) => {
            value.get_type_kind() == expected.underlying_kind()
                || matches!(
                    value,
                    WinRTValue::Enum { type_handle, .. } if type_handle == expected
                )
        }
        TypeKind::Struct(_) => {
            validate_input_struct(expected, value)?;
            true
        }
        TypeKind::Array(_) => {
            return Err(invalid_argument(
                "array input reached scalar COM/WinRT validation",
            ));
        }
        kind if kind.is_com_pointer() => {
            return Err(invalid_argument(
                "COM object input reached scalar COM/WinRT validation",
            ));
        }
        _ => false,
    };

    if matches {
        Ok(None)
    } else {
        Err(invalid_argument(&format!(
            "Argument type mismatch: expected {}, found {:?}",
            expected.display_name(),
            value.get_type_kind()
        )))
    }
}

fn validate_pointer_input(value: &WinRTValue) -> windows_core::Result<()> {
    if matches!(value, WinRTValue::RawPtr(_) | WinRTValue::Null) {
        Ok(())
    } else {
        Err(invalid_argument(&format!(
            "Argument type mismatch: expected a native pointer, found {:?}",
            value.get_type_kind()
        )))
    }
}

fn invalid_argument(message: &str) -> windows_core::Error {
    windows_core::Error::new(windows_core::HRESULT(0x80070057u32 as i32), message)
}

pub(crate) fn output_error(error: crate::Error) -> windows_core::Error {
    match error {
        crate::Error::WindowsError(error) => error,
        other => invalid_argument(&other.message()),
    }
}

fn validate_output_kind(kind: TypeKind) -> windows_core::Result<()> {
    match kind {
        TypeKind::OutValue(_) | TypeKind::ArrayOfIUnknown | TypeKind::Generic { .. } => Err(
            invalid_argument(&format!("Unsupported WinRT output type: {kind:?}")),
        ),
        _ => Ok(()),
    }
}

pub(crate) fn validate_array_element(
    expected: &TypeHandle,
    value: &WinRTValue,
    index: usize,
) -> windows_core::Result<()> {
    if expected.kind().is_com_pointer() {
        try_expected_object_iid(expected).ok_or_else(|| {
            invalid_argument(&format!(
                "Array element {index}: COM type {} has no valid WinRT interface IID",
                expected.display_name()
            ))
        })?;
        return Ok(());
    }
    if matches!(expected.kind(), TypeKind::Struct(_)) {
        return validate_input_struct(expected, value).map_err(|error| {
            windows_core::Error::new(
                error.code(),
                &format!("Array element {index}: {}", error.message()),
            )
        });
    }
    if let TypeKind::Enum(_) = expected.kind() {
        let matches = value.get_type_kind() == expected.underlying_kind()
            || matches!(
                value,
                WinRTValue::Enum { type_handle, .. } if type_handle == expected
            );
        if !matches {
            return Err(windows_core::Error::new(
                windows_core::HRESULT(0x80070057u32 as i32),
                &format!(
                    "Array element {index} type mismatch: expected {}, found {:?}",
                    expected.display_name(),
                    value.get_type_kind()
                ),
            ));
        }
        return Ok(());
    }
    if matches!(expected.kind(), TypeKind::Char16) && matches!(value, WinRTValue::U16(_)) {
        return Ok(());
    }
    if matches!(expected.kind(), TypeKind::HResult) && matches!(value, WinRTValue::I32(_)) {
        return Ok(());
    }
    if value.get_type_kind() != expected.kind() {
        return Err(windows_core::Error::new(
            windows_core::HRESULT(0x80070057u32 as i32),
            &format!(
                "Array element {index} type mismatch: expected {}, found {:?}",
                expected.display_name(),
                value.get_type_kind()
            ),
        ));
    }

    Ok(())
}

const INLINE_ARG_REPLACEMENTS: usize = 4;

enum ReplacementSlots {
    None,
    Inline([Option<WinRTValue>; INLINE_ARG_REPLACEMENTS]),
    Heap(Vec<Option<WinRTValue>>),
}

impl ReplacementSlots {
    #[inline]
    fn replace(&mut self, index: usize, total_len: usize, value: WinRTValue) {
        if matches!(self, Self::None) {
            if total_len <= INLINE_ARG_REPLACEMENTS {
                *self = Self::Inline([const { None }; INLINE_ARG_REPLACEMENTS]);
            } else {
                *self = Self::Heap(std::iter::repeat_with(|| None).take(total_len).collect());
            }
        }
        match self {
            Self::Inline(slots) => slots[index] = Some(value),
            Self::Heap(slots) => slots[index] = Some(value),
            Self::None => unreachable!(),
        }
    }

    #[inline]
    fn get(&self, index: usize) -> Option<&WinRTValue> {
        match self {
            Self::None => None,
            Self::Inline(slots) => slots[index].as_ref(),
            Self::Heap(slots) => slots[index].as_ref(),
        }
    }
}

struct InvocationArgs<'a> {
    original: &'a [WinRTValue],
    replacements: ReplacementSlots,
}

impl<'a> InvocationArgs<'a> {
    #[inline]
    fn new(original: &'a [WinRTValue]) -> Self {
        Self {
            original,
            replacements: ReplacementSlots::None,
        }
    }

    #[inline]
    fn replace(&mut self, index: usize, value: WinRTValue) {
        self.replacements.replace(index, self.original.len(), value);
    }
}

impl call::ArgumentList for InvocationArgs<'_> {
    #[inline]
    fn get_value(&self, index: usize) -> &WinRTValue {
        self.replacements
            .get(index)
            .unwrap_or(&self.original[index])
    }
}

struct ComInvocationArgs<'a> {
    original: &'a [crate::com::Value],
    replacements: ReplacementSlots,
}

impl<'a> ComInvocationArgs<'a> {
    #[inline]
    fn new(original: &'a [crate::com::Value]) -> Self {
        Self {
            original,
            replacements: ReplacementSlots::None,
        }
    }

    #[inline]
    fn replace(&mut self, index: usize, value: WinRTValue) {
        self.replacements.replace(index, self.original.len(), value);
    }
}

impl call::ArgumentList for ComInvocationArgs<'_> {
    #[inline]
    fn get_value(&self, index: usize) -> &WinRTValue {
        if let Some(value) = self.replacements.get(index) {
            return value;
        }
        match &self.original[index] {
            crate::com::Value::WinRt(value) => value,
            crate::com::Value::Bstr(_) => {
                panic!("BSTR argument requested as a WinRT value")
            }
            crate::com::Value::NativeStruct(_) => {
                panic!("native struct argument requested as a WinRT value")
            }
            crate::com::Value::NativeUnion(_)
            | crate::com::Value::Variant(_)
            | crate::com::Value::SafeArray(_)
            | crate::com::Value::PropVariant(_)
            | crate::com::Value::DispatchParams(_)
            | crate::com::Value::ExcepInfo(_)
            | crate::com::Value::StatStg(_)
            | crate::com::Value::FormatEtc(_)
            | crate::com::Value::StgMedium(_)
            | crate::com::Value::AudioFormat(_) => {
                panic!("COM-local argument requested as a WinRT value")
            }
            crate::com::Value::Buffer(_) => {
                panic!("COM buffer reached the private native-call backend")
            }
        }
    }

    fn get_native_struct(&self, index: usize) -> Option<&crate::com::NativeStructValue> {
        match &self.original[index] {
            crate::com::Value::NativeStruct(value) => Some(value),
            _ => None,
        }
    }

    fn get_bstr(&self, index: usize) -> Option<&crate::com::BstrValue> {
        match &self.original[index] {
            crate::com::Value::Bstr(value) => Some(value),
            _ => None,
        }
    }

    fn get_native_union(&self, index: usize) -> Option<&crate::com::NativeUnionValue> {
        match &self.original[index] {
            crate::com::Value::NativeUnion(value) => Some(value),
            _ => None,
        }
    }

    fn get_variant(&self, index: usize) -> Option<&crate::com::VariantValue> {
        match &self.original[index] {
            crate::com::Value::Variant(value) => Some(value),
            _ => None,
        }
    }

    fn get_safe_array(&self, index: usize) -> Option<&crate::com::SafeArrayValue> {
        match &self.original[index] {
            crate::com::Value::SafeArray(value) => Some(value),
            _ => None,
        }
    }

    fn get_prop_variant(&self, index: usize) -> Option<&crate::com::PropVariantValue> {
        match &self.original[index] {
            crate::com::Value::PropVariant(value) => Some(value),
            _ => None,
        }
    }

    fn get_dispatch_params(&self, index: usize) -> Option<&crate::com::DispatchParamsValue> {
        match &self.original[index] {
            crate::com::Value::DispatchParams(value) => Some(value),
            _ => None,
        }
    }

    fn get_format_etc(&self, index: usize) -> Option<&crate::com::FormatEtcValue> {
        match &self.original[index] {
            crate::com::Value::FormatEtc(value) => Some(value),
            _ => None,
        }
    }

    fn get_stg_medium(&self, index: usize) -> Option<&crate::com::StgMediumValue> {
        match &self.original[index] {
            crate::com::Value::StgMedium(value) => Some(value),
            _ => None,
        }
    }

    fn get_audio_format(&self, index: usize) -> Option<&crate::com::AudioFormatValue> {
        match &self.original[index] {
            crate::com::Value::AudioFormat(value) => Some(value),
            _ => None,
        }
    }
}

#[inline]
fn check_native_hresult(
    hr: windows_core::HRESULT,
    com_error_info: bool,
) -> windows_core::Result<()> {
    if hr.is_ok() {
        Ok(())
    } else if com_error_info {
        Err(crate::com::com_error_from_hresult(hr))
    } else {
        hr.ok()
    }
}

#[inline]
fn call_raw_getter_scalar<T: Default>(
    index: usize,
    obj: *mut std::ffi::c_void,
    com_error_info: bool,
) -> windows_core::Result<T> {
    let mut out = T::default();
    let hr = call::call_winrt_method_1(index, obj, &mut out as *mut T as *mut std::ffi::c_void);
    check_native_hresult(hr, com_error_info)?;
    Ok(out)
}

#[inline]
fn call_raw_getter_hstring(
    index: usize,
    obj: *mut std::ffi::c_void,
    com_error_info: bool,
) -> windows_core::Result<windows_core::HSTRING> {
    let mut out = windows_core::HSTRING::new();
    let hr = call::call_winrt_method_1(
        index,
        obj,
        &mut out as *mut windows_core::HSTRING as *mut std::ffi::c_void,
    );
    check_native_hresult(hr, com_error_info)?;
    Ok(out)
}

#[inline]
fn call_raw_getter_object(
    index: usize,
    obj: *mut std::ffi::c_void,
    com_error_info: bool,
    typ: &TypeHandle,
) -> windows_core::Result<WinRTValue> {
    let mut out: *mut std::ffi::c_void = std::ptr::null_mut();
    let hr = call::call_winrt_method_1(index, obj, &mut out as *mut _ as *mut std::ffi::c_void);
    if let Err(error) = check_native_hresult(hr, com_error_info) {
        if !out.is_null() {
            drop(unsafe { windows_core::IUnknown::from_raw(out) });
        }
        return Err(error);
    }
    typ.from_out(out).map_err(output_error)
}

#[inline]
fn call_raw_setter_object(
    index: usize,
    obj: *mut std::ffi::c_void,
    iid: &GUID,
    expected_sig: impl FnOnce() -> String,
    value: &WinRTValue,
    com_error_info: bool,
) -> windows_core::Result<()> {
    match resolve_input_object_for_iid(iid, expected_sig, value)? {
        ResolvedInputObject::Null => check_native_hresult(
            call::call_winrt_method_1(index, obj, std::ptr::null_mut::<std::ffi::c_void>()),
            com_error_info,
        ),
        ResolvedInputObject::Borrowed(raw) => {
            check_native_hresult(call::call_winrt_method_1(index, obj, raw), com_error_info)
        }
        ResolvedInputObject::Owned(queried) => check_native_hresult(
            call::call_winrt_method_1(index, obj, queried.as_raw()),
            com_error_info,
        ),
    }
}

fn call_direct_receive_array<F>(
    index: usize,
    obj: *mut std::ffi::c_void,
    elem_type: TypeHandle,
    com_error_info: bool,
    mark_dispatched: F,
) -> windows_core::Result<WinRTValue>
where
    F: FnOnce() -> windows_core::Result<()>,
{
    validate_array_element_type(&elem_type, "ReceiveArray")?;
    let mut length: u32 = 0;
    let mut data_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
    let fptr = call::get_vtable_function_ptr(obj, index);
    mark_dispatched()?;
    let hr: windows_core::HRESULT = unsafe {
        let method: unsafe extern "system" fn(
            *mut std::ffi::c_void,
            *mut u32,
            *mut *mut std::ffi::c_void,
        ) -> windows_core::HRESULT = std::mem::transmute(fptr);
        method(obj, &mut length, &mut data_ptr)
    };
    if let Err(error) = check_native_hresult(hr, com_error_info) {
        if !data_ptr.is_null() {
            unsafe {
                crate::array::free_cotaskmem_buffer(&elem_type, data_ptr, length as usize);
            }
        }
        return Err(error);
    }
    let array = if data_ptr.is_null() || length == 0 {
        if !data_ptr.is_null() {
            unsafe {
                windows::Win32::System::Com::CoTaskMemFree(Some(data_ptr));
            }
        }
        crate::array::ArrayData::empty(elem_type)
    } else {
        crate::array::ArrayData::from_cotaskmem(elem_type, data_ptr, length as usize)
    };
    Ok(WinRTValue::Array(array))
}

fn call_direct_pass_array_0out<F>(
    index: usize,
    obj: *mut std::ffi::c_void,
    array_data: &crate::array::ArrayData,
    com_error_info: bool,
    mark_dispatched: F,
) -> windows_core::Result<()>
where
    F: FnOnce() -> windows_core::Result<()>,
{
    validate_array_element_type(&array_data.element_type, "PassArray")?;
    let length = u32::try_from(array_data.len())
        .map_err(|_| invalid_argument("WinRT array length exceeds UINT32_MAX"))?;
    let buffer = array_data.as_abi_bytes();
    let fptr = call::get_vtable_function_ptr(obj, index);
    mark_dispatched()?;
    let hr: windows_core::HRESULT = unsafe {
        let method: unsafe extern "system" fn(
            *mut std::ffi::c_void,
            u32,
            *const u8,
        ) -> windows_core::HRESULT = std::mem::transmute(fptr);
        method(obj, length, buffer.as_ptr())
    };
    check_native_hresult(hr, com_error_info)
}

#[allow(clippy::too_many_arguments)]
fn call_direct_pass_array_1out<F, O>(
    index: usize,
    obj: *mut std::ffi::c_void,
    array_data: &crate::array::ArrayData,
    mut out: WinRTValue,
    cleanup: OutputCleanup,
    from_out: O,
    com_error_info: bool,
    mark_dispatched: F,
) -> windows_core::Result<WinRTValue>
where
    F: FnOnce() -> windows_core::Result<()>,
    O: FnOnce(*mut std::ffi::c_void) -> windows_core::Result<WinRTValue>,
{
    validate_array_element_type(&array_data.element_type, "PassArray")?;
    let length = u32::try_from(array_data.len())
        .map_err(|_| invalid_argument("WinRT array length exceeds UINT32_MAX"))?;
    let buffer = array_data.as_abi_bytes();
    let fptr = call::get_vtable_function_ptr(obj, index);
    mark_dispatched()?;
    let hr: windows_core::HRESULT = unsafe {
        let method: unsafe extern "system" fn(
            *mut std::ffi::c_void,
            u32,
            *const u8,
            *mut std::ffi::c_void,
        ) -> windows_core::HRESULT = std::mem::transmute(fptr);
        method(obj, length, buffer.as_ptr(), out.out_ptr())
    };
    if let Err(error) = check_native_hresult(hr, com_error_info) {
        if let WinRTValue::RawPtr(ptr) = &mut out {
            unsafe { cleanup.cleanup(*ptr) };
            *ptr = std::ptr::null_mut();
        }
        return Err(error);
    }
    if let WinRTValue::RawPtr(raw_ptr) = out {
        out = from_out(raw_ptr)?;
    }
    out.sanitize_null_object();
    Ok(out)
}

fn alloc_fill_array_guard(
    elem_type: TypeHandle,
    len: usize,
) -> windows_core::Result<(u32, *mut u8, crate::array::CoTaskMemAllocGuard)> {
    let elem_size = validate_array_element_type(&elem_type, "FillArray")?;
    let capacity =
        u32::try_from(len).map_err(|_| invalid_argument("FillArray length exceeds UINT32_MAX"))?;
    let total_bytes = (capacity as usize)
        .checked_mul(elem_size)
        .ok_or_else(|| invalid_argument("FillArray byte length overflows usize"))?;
    if total_bytes > isize::MAX as usize {
        return Err(windows_core::Error::from_hresult(
            crate::com_helpers::E_OUTOFMEMORY,
        ));
    }
    let buffer_ptr = unsafe { windows::Win32::System::Com::CoTaskMemAlloc(total_bytes) as *mut u8 };
    if total_bytes > 0 {
        if buffer_ptr.is_null() {
            return Err(windows_core::Error::from_hresult(
                crate::com_helpers::E_OUTOFMEMORY,
            ));
        }
        unsafe { std::ptr::write_bytes(buffer_ptr, 0, total_bytes) };
    }
    let guard =
        crate::array::CoTaskMemAllocGuard::new(elem_type, buffer_ptr as _, capacity as usize);
    Ok((capacity, buffer_ptr, guard))
}

fn call_direct_fill_array<F>(
    index: usize,
    obj: *mut std::ffi::c_void,
    elem_type: TypeHandle,
    len: usize,
    com_error_info: bool,
    mark_dispatched: F,
) -> windows_core::Result<WinRTValue>
where
    F: FnOnce() -> windows_core::Result<()>,
{
    let fptr = call::get_vtable_function_ptr(obj, index);
    let (capacity, buffer_ptr, guard) = alloc_fill_array_guard(elem_type, len)?;
    mark_dispatched()?;
    let hr: windows_core::HRESULT = unsafe {
        let method: unsafe extern "system" fn(
            *mut std::ffi::c_void,
            u32,
            *mut u8,
        ) -> windows_core::HRESULT = std::mem::transmute(fptr);
        method(obj, capacity, buffer_ptr)
    };
    check_native_hresult(hr, com_error_info)?;
    Ok(WinRTValue::Array(guard.into_array_data()))
}

fn call_direct_1in_fill_array<F>(
    index: usize,
    obj: *mut std::ffi::c_void,
    elem_type: TypeHandle,
    in_value: &WinRTValue,
    len: usize,
    com_error_info: bool,
    mark_dispatched: F,
) -> windows_core::Result<WinRTValue>
where
    F: FnOnce() -> windows_core::Result<()>,
{
    let (capacity, buffer_ptr, guard) = alloc_fill_array_guard(elem_type, len)?;
    let fptr = call::get_vtable_function_ptr(obj, index);
    mark_dispatched()?;
    let hr = call::call_fill_array_1in(fptr, obj, in_value, capacity, buffer_ptr);
    check_native_hresult(hr, com_error_info)?;
    Ok(WinRTValue::Array(guard.into_array_data()))
}

fn unwrap_winrt_call_values(values: Vec<NativeCallValue>) -> windows_core::Result<Vec<WinRTValue>> {
    values
        .into_iter()
        .map(|value| match value {
            NativeCallValue::WinRt(value) => Ok(value),
            NativeCallValue::NativeStruct(_) | NativeCallValue::NativeUnion(_) => Err(
                invalid_argument("native POD result reached the WinRT invocation path"),
            ),
            _ => Err(invalid_argument(
                "COM-local result reached the WinRT invocation path",
            )),
        })
        .collect()
}

fn unwrap_single_native_call_value(
    value: Option<NativeCallValue>,
) -> windows_core::Result<Option<WinRTValue>> {
    match value {
        None => Ok(None),
        Some(NativeCallValue::WinRt(value)) => Ok(Some(value)),
        Some(NativeCallValue::NativeStruct(_) | NativeCallValue::NativeUnion(_)) => Err(
            invalid_argument("native POD result reached the WinRT invocation path"),
        ),
        Some(_) => Err(invalid_argument(
            "COM-local result reached the WinRT invocation path",
        )),
    }
}

enum DirectResult {
    Zero,
    One(WinRTValue),
    Two(WinRTValue, WinRTValue),
}

impl DirectResult {
    #[inline]
    fn into_vec(self) -> Vec<WinRTValue> {
        match self {
            Self::Zero => Vec::new(),
            Self::One(v) => vec![v],
            Self::Two(v0, v1) => vec![v0, v1],
        }
    }

    #[inline]
    fn into_single(self) -> windows_core::Result<Option<WinRTValue>> {
        match self {
            Self::Zero => Ok(None),
            Self::One(v) => Ok(Some(v)),
            Self::Two(_, _) => Err(invalid_argument(
                "invoke_single requires a method with at most one output parameter",
            )),
        }
    }
}

const INLINE_BOUND_PARAMS: usize = 8;

enum InlineBoundParams {
    Inline {
        data: [std::mem::MaybeUninit<Parameter>; INLINE_BOUND_PARAMS],
        len: usize,
    },
    Heap(Vec<Parameter>),
}

impl InlineBoundParams {
    #[inline]
    fn from_prepared(parameters: &[PreparedParameter], table: &Arc<MetadataTable>) -> Self {
        if parameters.len() <= INLINE_BOUND_PARAMS {
            let mut data = [const { std::mem::MaybeUninit::uninit() }; INLINE_BOUND_PARAMS];
            for (dst, param) in data.iter_mut().zip(parameters.iter()) {
                dst.write(param.bind(table));
            }
            Self::Inline {
                data,
                len: parameters.len(),
            }
        } else {
            Self::Heap(parameters.iter().map(|p| p.bind(table)).collect())
        }
    }

    #[inline]
    fn as_slice(&self) -> &[Parameter] {
        match self {
            Self::Inline { data, len } => unsafe {
                std::slice::from_raw_parts(data.as_ptr().cast::<Parameter>(), *len)
            },
            Self::Heap(vec) => vec.as_slice(),
        }
    }
}

impl Drop for InlineBoundParams {
    fn drop(&mut self) {
        if let Self::Inline { data, len } = self {
            for slot in &mut data[..*len] {
                unsafe { slot.assume_init_drop() };
            }
        }
    }
}

const HANDLE_HELPER_DELETE_OBJECT: u8 = 1 << 0;
const HANDLE_HELPER_DESTROY_ICON: u8 = 1 << 1;
const HANDLE_HELPER_DESTROY_MENU: u8 = 1 << 2;
const HANDLE_HELPER_DELETE_DC: u8 = 1 << 3;

fn handle_helper_bit(cleanup: OutputCleanup) -> u8 {
    use crate::com::OwnedHandleCleanup;
    match cleanup {
        OutputCleanup::OwnedHandle(OwnedHandleCleanup::DeleteObject) => HANDLE_HELPER_DELETE_OBJECT,
        OutputCleanup::OwnedHandle(OwnedHandleCleanup::DestroyIcon) => HANDLE_HELPER_DESTROY_ICON,
        OutputCleanup::OwnedHandle(OwnedHandleCleanup::DestroyMenu) => HANDLE_HELPER_DESTROY_MENU,
        OutputCleanup::OwnedHandle(OwnedHandleCleanup::DeleteDC) => HANDLE_HELPER_DELETE_DC,
        _ => 0,
    }
}

impl Method {
    fn prepare_output_cleanup(&self) -> windows_core::Result<()> {
        use crate::com::OwnedHandleCleanup;
        let bits = self.required_handle_helpers;
        if bits == 0 {
            return Ok(());
        }
        if bits & HANDLE_HELPER_DELETE_OBJECT != 0 {
            OwnedHandleCleanup::DeleteObject.resolve_helper()?;
        }
        if bits & HANDLE_HELPER_DESTROY_ICON != 0 {
            OwnedHandleCleanup::DestroyIcon.resolve_helper()?;
        }
        if bits & HANDLE_HELPER_DESTROY_MENU != 0 {
            OwnedHandleCleanup::DestroyMenu.resolve_helper()?;
        }
        if bits & HANDLE_HELPER_DELETE_DC != 0 {
            OwnedHandleCleanup::DeleteDC.resolve_helper()?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn prepared_call(&self) -> &Arc<PreparedCall> {
        &self.strategy
    }

    #[cfg(test)]
    pub(crate) fn into_parts(self) -> (MethodInfo, Arc<PreparedCall>) {
        (self.info, self.strategy)
    }

    /// Rebind metadata without changing the completed method's ABI shape.
    pub(crate) fn from_parts(info: MethodInfo, strategy: Arc<PreparedCall>) -> Self {
        let mut required_handle_helpers = info.parameters.iter().fold(0u8, |mask, parameter| {
            mask | handle_helper_bit(parameter.output_cleanup)
        });
        if let MethodReturn::Value { cleanup, .. } = info.return_kind {
            required_handle_helpers |= handle_helper_bit(cleanup);
        }
        Self {
            info,
            strategy,
            required_handle_helpers,
            com_error_info: false,
        }
    }

    fn check_hresult(&self, hr: windows_core::HRESULT) -> windows_core::Result<()> {
        check_native_hresult(hr, self.com_error_info)
    }

    pub(crate) fn parameter_type(&self, parameter_index: usize) -> &ParameterType {
        &self.info.parameters[parameter_index].typ
    }

    pub(crate) fn output_cleanup(&self, parameter_index: usize) -> OutputCleanup {
        self.info.parameters[parameter_index].output_cleanup
    }

    pub(crate) fn direct_return_type(&self) -> Option<&ParameterType> {
        match &self.info.return_kind {
            MethodReturn::Value { typ, .. } => Some(typ),
            MethodReturn::HResult
            | MethodReturn::SemanticHResult
            | MethodReturn::OutputsOnSuccess { .. }
            | MethodReturn::PreservedHResult
            | MethodReturn::CapturedHResult(_)
            | MethodReturn::Void => None,
        }
    }

    pub(crate) fn uses_com_value_path(&self) -> bool {
        self.info.parameters.iter().any(|parameter| {
            parameter.is_optional_out()
                || parameter.typ.native_struct_layout().is_some()
                || parameter.typ.native_union_layout().is_some()
                || parameter.typ.is_variant()
                || parameter.typ.is_bstr()
                || parameter.typ.is_variant_by_value()
                || parameter.typ.is_safe_array()
                || parameter.typ.is_prop_variant()
                || parameter.typ.is_dispatch_params()
                || parameter.typ.is_excep_info()
                || parameter.typ.is_stat_stg()
                || parameter.typ.is_format_etc()
                || parameter.typ.is_stg_medium()
                || parameter.typ.is_audio_format()
        }) || self.direct_return_type().is_some_and(|typ| {
            typ.native_struct_layout().is_some()
                || typ.native_union_layout().is_some()
                || typ.is_variant()
                || typ.is_bstr()
                || typ.is_variant_by_value()
                || typ.is_safe_array()
                || typ.is_prop_variant()
                || typ.is_dispatch_params()
                || typ.is_excep_info()
                || typ.is_stat_stg()
                || typ.is_format_etc()
                || typ.is_stg_medium()
                || typ.is_audio_format()
        })
    }

    // --- Fast getter paths: zero Vec/WinRTValue allocation ---

    fn validate_fast_getter(
        &self,
        label: &str,
        accepts: impl FnOnce(&TypeKind) -> bool,
    ) -> windows_core::Result<()> {
        let valid = self.info.input_count == 0
            && self.info.out_count == 1
            && self.info.parameters.len() == 1
            && self.info.parameters[0].kind == ParamKind::Out
            && matches!(self.info.return_kind, MethodReturn::HResult)
            && matches!(
                &self.info.parameters[0].typ,
                ParameterType::WinRT(typ) if accepts(&typ.underlying_kind())
            );
        if valid {
            Ok(())
        } else {
            Err(invalid_argument(&format!(
                "{label} requires a zero-input, one-output WinRT getter with the expected ABI type",
            )))
        }
    }

    fn validate_fast_setter(
        &self,
        label: &str,
        accepts: impl FnOnce(&TypeKind) -> bool,
    ) -> windows_core::Result<()> {
        let valid = self.info.input_count == 1
            && self.info.out_count == 0
            && self.info.parameters.len() == 1
            && self.info.parameters[0].kind == ParamKind::In
            && matches!(self.info.return_kind, MethodReturn::HResult)
            && matches!(
                &self.info.parameters[0].typ,
                ParameterType::WinRT(typ) if accepts(&typ.underlying_kind())
            );
        if valid {
            Ok(())
        } else {
            Err(invalid_argument(&format!(
                "{label} requires a one-input, zero-output WinRT setter with the expected ABI type",
            )))
        }
    }

    /// Getter → i32 (0 in, 1 out). Writes directly to stack i32.
    pub fn call_getter_i32(&self, obj: *mut std::ffi::c_void) -> windows_core::Result<i32> {
        self.validate_fast_getter("get_i32", |kind| matches!(kind, TypeKind::I32))?;
        call_raw_getter_scalar(self.info.index, obj, self.com_error_info)
    }

    /// Getter → u32 (0 in, 1 out). Writes directly to stack u32.
    pub fn call_getter_u32(&self, obj: *mut std::ffi::c_void) -> windows_core::Result<u32> {
        self.validate_fast_getter("get_u32", |kind| matches!(kind, TypeKind::U32))?;
        call_raw_getter_scalar(self.info.index, obj, self.com_error_info)
    }

    /// Getter → i64 (0 in, 1 out). Writes directly to stack i64.
    pub fn call_getter_i64(&self, obj: *mut std::ffi::c_void) -> windows_core::Result<i64> {
        self.validate_fast_getter("get_i64", |kind| matches!(kind, TypeKind::I64))?;
        call_raw_getter_scalar(self.info.index, obj, self.com_error_info)
    }

    /// Getter → u64 (0 in, 1 out). Writes directly to stack u64.
    pub fn call_getter_u64(&self, obj: *mut std::ffi::c_void) -> windows_core::Result<u64> {
        self.validate_fast_getter("get_u64", |kind| matches!(kind, TypeKind::U64))?;
        call_raw_getter_scalar(self.info.index, obj, self.com_error_info)
    }

    /// Getter → f32 (0 in, 1 out). Writes directly to stack f32.
    pub fn call_getter_f32(&self, obj: *mut std::ffi::c_void) -> windows_core::Result<f32> {
        self.validate_fast_getter("get_f32", |kind| matches!(kind, TypeKind::F32))?;
        call_raw_getter_scalar(self.info.index, obj, self.com_error_info)
    }

    /// Getter → f64 (0 in, 1 out). Writes directly to stack f64.
    pub fn call_getter_f64(&self, obj: *mut std::ffi::c_void) -> windows_core::Result<f64> {
        self.validate_fast_getter("get_f64", |kind| matches!(kind, TypeKind::F64))?;
        call_raw_getter_scalar(self.info.index, obj, self.com_error_info)
    }

    /// Getter → bool (0 in, 1 out). Writes directly to stack bool.
    pub fn call_getter_bool(&self, obj: *mut std::ffi::c_void) -> windows_core::Result<bool> {
        self.validate_fast_getter("get_bool", |kind| matches!(kind, TypeKind::Bool))?;
        call_raw_getter_scalar::<u8>(self.info.index, obj, self.com_error_info).map(|out| out != 0)
    }

    /// Getter → HSTRING (0 in, 1 out). Writes directly to stack HSTRING ptr.
    pub fn call_getter_hstring(
        &self,
        obj: *mut std::ffi::c_void,
    ) -> windows_core::Result<windows_core::HSTRING> {
        self.validate_fast_getter("get_hstring", |kind| matches!(kind, TypeKind::HString))?;
        call_raw_getter_hstring(self.info.index, obj, self.com_error_info)
    }

    /// Getter → COM object (0 in, 1 out). Writes directly to stack pointer.
    pub fn call_getter_object(
        &self,
        obj: *mut std::ffi::c_void,
    ) -> windows_core::Result<WinRTValue> {
        self.validate_fast_getter("get_object", |kind| kind.is_com_pointer())?;
        let typ = self.info.parameters[0]
            .typ
            .as_winrt()
            .expect("validated WinRT getter");
        call_raw_getter_object(self.info.index, obj, self.com_error_info, typ)
    }

    // --- Fast setter paths: zero Vec/WinRTValue allocation ---

    pub fn call_setter_hstring(
        &self,
        obj: *mut std::ffi::c_void,
        value: &windows_core::HSTRING,
    ) -> windows_core::Result<()> {
        self.validate_fast_setter("set_hstring", |kind| matches!(kind, TypeKind::HString))?;
        let raw: *mut std::ffi::c_void = unsafe { std::mem::transmute_copy(value) };
        self.check_hresult(call::call_winrt_method_1(self.info.index, obj, raw))
    }

    pub fn call_setter_bool(
        &self,
        obj: *mut std::ffi::c_void,
        value: bool,
    ) -> windows_core::Result<()> {
        self.validate_fast_setter("set_bool", |kind| matches!(kind, TypeKind::Bool))?;
        self.check_hresult(call::call_winrt_method_1(
            self.info.index,
            obj,
            u8::from(value),
        ))
    }

    pub fn call_setter_i32(
        &self,
        obj: *mut std::ffi::c_void,
        value: i32,
    ) -> windows_core::Result<()> {
        self.validate_fast_setter("set_i32", |kind| matches!(kind, TypeKind::I32))?;
        self.check_hresult(call::call_winrt_method_1(self.info.index, obj, value))
    }

    pub fn call_setter_u32(
        &self,
        obj: *mut std::ffi::c_void,
        value: u32,
    ) -> windows_core::Result<()> {
        self.validate_fast_setter("set_u32", |kind| matches!(kind, TypeKind::U32))?;
        self.check_hresult(call::call_winrt_method_1(self.info.index, obj, value))
    }

    pub fn call_setter_i64(
        &self,
        obj: *mut std::ffi::c_void,
        value: i64,
    ) -> windows_core::Result<()> {
        self.validate_fast_setter("set_i64", |kind| matches!(kind, TypeKind::I64))?;
        self.check_hresult(call::call_winrt_method_1(self.info.index, obj, value))
    }

    pub fn call_setter_u64(
        &self,
        obj: *mut std::ffi::c_void,
        value: u64,
    ) -> windows_core::Result<()> {
        self.validate_fast_setter("set_u64", |kind| matches!(kind, TypeKind::U64))?;
        self.check_hresult(call::call_winrt_method_1(self.info.index, obj, value))
    }

    pub fn call_setter_f32(
        &self,
        obj: *mut std::ffi::c_void,
        value: f32,
    ) -> windows_core::Result<()> {
        self.validate_fast_setter("set_f32", |kind| matches!(kind, TypeKind::F32))?;
        self.check_hresult(call::call_winrt_method_1(self.info.index, obj, value))
    }

    pub fn call_setter_f64(
        &self,
        obj: *mut std::ffi::c_void,
        value: f64,
    ) -> windows_core::Result<()> {
        self.validate_fast_setter("set_f64", |kind| matches!(kind, TypeKind::F64))?;
        self.check_hresult(call::call_winrt_method_1(self.info.index, obj, value))
    }

    pub fn call_setter_object(
        &self,
        obj: *mut std::ffi::c_void,
        value: &WinRTValue,
    ) -> windows_core::Result<()> {
        self.validate_fast_setter("set_object", |kind| kind.is_com_pointer())?;
        let parameter = &self.info.parameters[0];
        let typ = parameter.typ.as_winrt().expect("validated WinRT setter");
        let iid = parameter
            .expected_iid
            .or_else(|| try_expected_object_iid(typ))
            .ok_or_else(|| {
                invalid_argument("set_object requires a COM interface parameter with a valid IID")
            })?;
        call_raw_setter_object(
            self.info.index,
            obj,
            &iid,
            || typ.display_name(),
            value,
            self.com_error_info,
        )
    }

    pub fn call_dynamic(
        &self,
        obj: *mut std::ffi::c_void,
        args: &[WinRTValue],
    ) -> windows_core::Result<Vec<WinRTValue>> {
        self.call_dynamic_tracked(obj, args, || Ok(()))
    }

    /// Invoke a 0-output or 1-output method without allocating a `Vec<WinRTValue>` on direct paths.
    pub fn call_dynamic_single(
        &self,
        obj: *mut std::ffi::c_void,
        args: &[WinRTValue],
    ) -> windows_core::Result<Option<WinRTValue>> {
        let total_outputs = match &self.info.return_kind {
            MethodReturn::HResult | MethodReturn::Void => self.info.out_count,
            MethodReturn::SemanticHResult
            | MethodReturn::OutputsOnSuccess { .. }
            | MethodReturn::PreservedHResult
            | MethodReturn::Value { .. } => self.info.out_count + 1,
            MethodReturn::CapturedHResult(_) => {
                return Err(invalid_argument(
                    "invoke_single does not support captured HRESULT methods",
                ));
            }
        };
        if total_outputs > 1 {
            return Err(invalid_argument(
                "invoke_single requires a method with at most one output parameter",
            ));
        }
        self.call_dynamic_single_tracked(obj, args, || Ok(()))
    }

    fn prepare_winrt_invocation_args<'a>(
        &self,
        args: &'a [WinRTValue],
    ) -> windows_core::Result<InvocationArgs<'a>> {
        if args.len() != self.info.input_count {
            return Err(invalid_argument(&format!(
                "Argument count mismatch: expected {}, received {}",
                self.info.input_count,
                args.len()
            )));
        }

        let mut args = InvocationArgs::new(args);
        for parameter in &self.info.parameters {
            if parameter.is_out()
                && let Some(typ) = parameter.typ.as_winrt()
            {
                validate_output_kind(typ.kind())?;
            }
            if parameter.is_fill_array() {
                let input_index = parameter.input_index.ok_or_else(|| {
                    invalid_argument("FillArray parameter is missing an input index")
                })?;
                let typ = parameter.typ.as_winrt().ok_or_else(|| {
                    invalid_argument("FillArray parameter requires a WinRT array type")
                })?;
                validate_fill_array_input(typ, args.get_value(input_index))?;
                continue;
            }
            if !parameter.is_input() {
                continue;
            }
            let input_index = parameter.input_index.expect("input parameter index");
            let value = args.get_value(input_index);
            if parameter.is_nullable_in_out() && matches!(value, WinRTValue::Null) {
                continue;
            }
            let coerced = if let Some(typ) = parameter.typ.as_winrt() {
                if typ.is_array() {
                    coerce_input_array(typ, value)?
                } else if let Some(iid) = parameter.expected_iid {
                    coerce_input_object_with_iid(&iid, || typ.display_name(), value)?
                } else if typ.kind().is_com_pointer() {
                    coerce_input_object(typ, value)?
                } else {
                    coerce_scalar_input(typ, value)?
                }
            } else {
                validate_pointer_input(value)?;
                None
            };
            if let Some(value) = coerced {
                args.replace(input_index, value);
            }
        }
        Ok(args)
    }

    fn finalize_direct_hresult_0out(
        &self,
        hr: windows_core::HRESULT,
    ) -> windows_core::Result<DirectResult> {
        match &self.info.return_kind {
            MethodReturn::HResult => {
                self.check_hresult(hr)?;
                Ok(DirectResult::Zero)
            }
            MethodReturn::SemanticHResult => {
                self.check_hresult(hr)?;
                Ok(DirectResult::One(WinRTValue::HResult(hr)))
            }
            MethodReturn::PreservedHResult => Ok(DirectResult::One(WinRTValue::HResult(hr))),
            _ => unreachable!("non-HRESULT return reached HRESULT finalizer"),
        }
    }

    fn finalize_direct_hresult_1out(
        &self,
        hr: windows_core::HRESULT,
        out_param: &Parameter,
        mut out: WinRTValue,
    ) -> windows_core::Result<DirectResult> {
        let check_err = matches!(
            self.info.return_kind,
            MethodReturn::HResult | MethodReturn::SemanticHResult
        );
        if check_err && let Err(error) = self.check_hresult(hr) {
            if let WinRTValue::RawPtr(ptr) = &mut out {
                unsafe { out_param.cleanup_failed_pointer(*ptr) };
                *ptr = std::ptr::null_mut();
            }
            return Err(error);
        }
        if let WinRTValue::RawPtr(raw_ptr) = out {
            out = out_param.typ.from_out(raw_ptr).map_err(output_error)?;
        }
        out.sanitize_null_object();
        match &self.info.return_kind {
            MethodReturn::HResult => Ok(DirectResult::One(out)),
            MethodReturn::SemanticHResult | MethodReturn::PreservedHResult => {
                Ok(DirectResult::Two(WinRTValue::HResult(hr), out))
            }
            _ => unreachable!("non-HRESULT return reached HRESULT finalizer"),
        }
    }

    fn finalize_direct_void_1out(
        out_param: &Parameter,
        mut out: WinRTValue,
    ) -> windows_core::Result<DirectResult> {
        if let WinRTValue::RawPtr(raw_ptr) = out {
            out = out_param.typ.from_out(raw_ptr).map_err(output_error)?;
        }
        out.sanitize_null_object();
        Ok(DirectResult::One(out))
    }

    fn finalize_direct_value_0out(
        &self,
        typ: &ParameterType,
        raw_ret: AbiValue,
    ) -> windows_core::Result<DirectResult> {
        let mut ret = typ.from_out_value(&raw_ret).map_err(output_error)?;
        ret.sanitize_null_object();
        Ok(DirectResult::One(ret))
    }

    fn finalize_direct_value_1out(
        &self,
        typ: &ParameterType,
        cleanup: OutputCleanup,
        raw_ret: AbiValue,
        out_param: &Parameter,
        mut out: WinRTValue,
    ) -> windows_core::Result<DirectResult> {
        let mut ret = match typ.from_out_value(&raw_ret) {
            Ok(value) => value,
            Err(error) => {
                let error = output_error(error);
                if let WinRTValue::RawPtr(ptr) = &mut out {
                    unsafe { out_param.cleanup_failed_pointer(*ptr) };
                    *ptr = std::ptr::null_mut();
                }
                return Err(error);
            }
        };
        ret.sanitize_null_object();
        if let WinRTValue::RawPtr(raw_ptr) = out {
            out = match out_param.typ.from_out(raw_ptr) {
                Ok(value) => value,
                Err(error) => {
                    let error = output_error(error);
                    if cleanup != OutputCleanup::None
                        && let WinRTValue::RawPtr(ptr) = ret
                    {
                        unsafe { cleanup.cleanup(ptr) };
                    }
                    return Err(error);
                }
            };
        }
        out.sanitize_null_object();
        Ok(DirectResult::Two(ret, out))
    }

    fn call_direct_tracked<F>(
        &self,
        obj: *mut std::ffi::c_void,
        args: &InvocationArgs<'_>,
        mut mark_dispatched: F,
    ) -> windows_core::Result<DirectResult>
    where
        F: FnMut() -> windows_core::Result<()>,
    {
        match &self.strategy.0 {
            CallStrategy::Direct0In0Out => match &self.info.return_kind {
                MethodReturn::HResult
                | MethodReturn::SemanticHResult
                | MethodReturn::PreservedHResult => {
                    mark_dispatched()?;
                    let hr = call::call_winrt_method_0(self.info.index, obj);
                    self.finalize_direct_hresult_0out(hr)
                }
                MethodReturn::Void => {
                    mark_dispatched()?;
                    call::call_0in_void(self.info.index, obj);
                    Ok(DirectResult::Zero)
                }
                MethodReturn::Value { typ, .. } => {
                    mark_dispatched()?;
                    let raw = call::call_0in_value(self.info.index, obj, typ.abi_type());
                    self.finalize_direct_value_0out(typ, raw)
                }
                MethodReturn::CapturedHResult(_) | MethodReturn::OutputsOnSuccess { .. } => {
                    unreachable!()
                }
            },
            CallStrategy::Direct0In1Out => {
                let param = &self.info.parameters[0];
                let mut out = param.typ.default_value();
                match &self.info.return_kind {
                    MethodReturn::HResult
                    | MethodReturn::SemanticHResult
                    | MethodReturn::PreservedHResult => {
                        mark_dispatched()?;
                        let hr = call::call_winrt_method_1(self.info.index, obj, out.out_ptr());
                        self.finalize_direct_hresult_1out(hr, param, out)
                    }
                    MethodReturn::Void => {
                        mark_dispatched()?;
                        call::call_0in_1out_void(self.info.index, obj, out.out_ptr());
                        Self::finalize_direct_void_1out(param, out)
                    }
                    MethodReturn::Value { typ, cleanup } => {
                        mark_dispatched()?;
                        let raw = call::call_0in_1out_value(
                            self.info.index,
                            obj,
                            out.out_ptr(),
                            typ.abi_type(),
                        );
                        self.finalize_direct_value_1out(typ, *cleanup, raw, param, out)
                    }
                    MethodReturn::CapturedHResult(_) | MethodReturn::OutputsOnSuccess { .. } => {
                        unreachable!()
                    }
                }
            }
            CallStrategy::Direct1In0Out => match &self.info.return_kind {
                MethodReturn::HResult
                | MethodReturn::SemanticHResult
                | MethodReturn::PreservedHResult => {
                    mark_dispatched()?;
                    let hr = call::call_1in(self.info.index, obj, args.get_value(0));
                    self.finalize_direct_hresult_0out(hr)
                }
                MethodReturn::Void => {
                    mark_dispatched()?;
                    call::call_1in_void(self.info.index, obj, args.get_value(0));
                    Ok(DirectResult::Zero)
                }
                MethodReturn::Value { typ, .. } => {
                    mark_dispatched()?;
                    let raw = call::call_1in_value(
                        self.info.index,
                        obj,
                        args.get_value(0),
                        typ.abi_type(),
                    );
                    self.finalize_direct_value_0out(typ, raw)
                }
                MethodReturn::CapturedHResult(_) | MethodReturn::OutputsOnSuccess { .. } => {
                    unreachable!()
                }
            },
            CallStrategy::Direct1In1Out => {
                let out_param = self.info.parameters.last().unwrap();
                let mut out = out_param.typ.default_value();
                match &self.info.return_kind {
                    MethodReturn::HResult
                    | MethodReturn::SemanticHResult
                    | MethodReturn::PreservedHResult => {
                        mark_dispatched()?;
                        let hr = call::call_1in_1out(
                            self.info.index,
                            obj,
                            args.get_value(0),
                            out.out_ptr(),
                        );
                        self.finalize_direct_hresult_1out(hr, out_param, out)
                    }
                    MethodReturn::Void => {
                        mark_dispatched()?;
                        call::call_1in_1out_void(
                            self.info.index,
                            obj,
                            args.get_value(0),
                            out.out_ptr(),
                        );
                        Self::finalize_direct_void_1out(out_param, out)
                    }
                    MethodReturn::Value { typ, cleanup } => {
                        mark_dispatched()?;
                        let raw = call::call_1in_1out_value(
                            self.info.index,
                            obj,
                            args.get_value(0),
                            out.out_ptr(),
                            typ.abi_type(),
                        );
                        self.finalize_direct_value_1out(typ, *cleanup, raw, out_param, out)
                    }
                    MethodReturn::CapturedHResult(_) | MethodReturn::OutputsOnSuccess { .. } => {
                        unreachable!()
                    }
                }
            }
            CallStrategy::Direct2In0Out => match &self.info.return_kind {
                MethodReturn::HResult
                | MethodReturn::SemanticHResult
                | MethodReturn::PreservedHResult => {
                    mark_dispatched()?;
                    let hr =
                        call::call_2in(self.info.index, obj, args.get_value(0), args.get_value(1));
                    self.finalize_direct_hresult_0out(hr)
                }
                MethodReturn::Void => {
                    mark_dispatched()?;
                    call::call_2in_void(self.info.index, obj, args.get_value(0), args.get_value(1));
                    Ok(DirectResult::Zero)
                }
                MethodReturn::Value { typ, .. } => {
                    mark_dispatched()?;
                    let raw = call::call_2in_word_value(
                        self.info.index,
                        obj,
                        args.get_value(0),
                        args.get_value(1),
                        typ.abi_type(),
                    );
                    self.finalize_direct_value_0out(typ, raw)
                }
                MethodReturn::CapturedHResult(_) | MethodReturn::OutputsOnSuccess { .. } => {
                    unreachable!()
                }
            },
            CallStrategy::Direct2In1Out => {
                let out_param = self.info.parameters.last().unwrap();
                let mut out = out_param.typ.default_value();
                match &self.info.return_kind {
                    MethodReturn::HResult
                    | MethodReturn::SemanticHResult
                    | MethodReturn::PreservedHResult => {
                        mark_dispatched()?;
                        let hr = call::call_2in_1out(
                            self.info.index,
                            obj,
                            args.get_value(0),
                            args.get_value(1),
                            out.out_ptr(),
                        );
                        self.finalize_direct_hresult_1out(hr, out_param, out)
                    }
                    MethodReturn::Void => {
                        mark_dispatched()?;
                        call::call_2in_1out_void(
                            self.info.index,
                            obj,
                            args.get_value(0),
                            args.get_value(1),
                            out.out_ptr(),
                        );
                        Self::finalize_direct_void_1out(out_param, out)
                    }
                    MethodReturn::Value { typ, cleanup } => {
                        mark_dispatched()?;
                        let raw = call::call_2in_word_1out_value(
                            self.info.index,
                            obj,
                            args.get_value(0),
                            args.get_value(1),
                            out.out_ptr(),
                            typ.abi_type(),
                        );
                        self.finalize_direct_value_1out(typ, *cleanup, raw, out_param, out)
                    }
                    MethodReturn::CapturedHResult(_) | MethodReturn::OutputsOnSuccess { .. } => {
                        unreachable!()
                    }
                }
            }
            CallStrategy::Direct3In0Out => match &self.info.return_kind {
                MethodReturn::HResult
                | MethodReturn::SemanticHResult
                | MethodReturn::PreservedHResult => {
                    mark_dispatched()?;
                    let hr = call::call_3in(
                        self.info.index,
                        obj,
                        args.get_value(0),
                        args.get_value(1),
                        args.get_value(2),
                    );
                    self.finalize_direct_hresult_0out(hr)
                }
                MethodReturn::Void => {
                    mark_dispatched()?;
                    call::call_3in_void(
                        self.info.index,
                        obj,
                        args.get_value(0),
                        args.get_value(1),
                        args.get_value(2),
                    );
                    Ok(DirectResult::Zero)
                }
                _ => unreachable!(),
            },
            CallStrategy::Direct3In1Out => {
                let out_param = self.info.parameters.last().unwrap();
                let mut out = out_param.typ.default_value();
                match &self.info.return_kind {
                    MethodReturn::HResult
                    | MethodReturn::SemanticHResult
                    | MethodReturn::PreservedHResult => {
                        mark_dispatched()?;
                        let hr = call::call_3in_1out(
                            self.info.index,
                            obj,
                            args.get_value(0),
                            args.get_value(1),
                            args.get_value(2),
                            out.out_ptr(),
                        );
                        self.finalize_direct_hresult_1out(hr, out_param, out)
                    }
                    MethodReturn::Void => {
                        mark_dispatched()?;
                        call::call_3in_1out_void(
                            self.info.index,
                            obj,
                            args.get_value(0),
                            args.get_value(1),
                            args.get_value(2),
                            out.out_ptr(),
                        );
                        Self::finalize_direct_void_1out(out_param, out)
                    }
                    _ => unreachable!(),
                }
            }
            CallStrategy::DirectReceiveArray => call_direct_receive_array(
                self.info.index,
                obj,
                self.info.parameters[0].typ.array_element_type(),
                self.com_error_info,
                mark_dispatched,
            )
            .map(DirectResult::One),
            CallStrategy::DirectPassArray0Out => {
                let in_param = self.info.parameters.iter().find(|p| p.is_input()).unwrap();
                let array_data =
                    args.get_value(in_param.value_index)
                        .as_array()
                        .ok_or_else(|| {
                            invalid_argument("Expected WinRTValue::Array for PassArray parameter")
                        })?;
                call_direct_pass_array_0out(
                    self.info.index,
                    obj,
                    array_data,
                    self.com_error_info,
                    mark_dispatched,
                )?;
                Ok(DirectResult::Zero)
            }
            CallStrategy::DirectPassArray1Out => {
                let in_param = self.info.parameters.iter().find(|p| p.is_input()).unwrap();
                let out_param = self.info.parameters.iter().find(|p| p.is_out()).unwrap();
                let array_data =
                    args.get_value(in_param.value_index)
                        .as_array()
                        .ok_or_else(|| {
                            invalid_argument("Expected WinRTValue::Array for PassArray parameter")
                        })?;
                call_direct_pass_array_1out(
                    self.info.index,
                    obj,
                    array_data,
                    out_param.typ.default_value(),
                    out_param.output_cleanup,
                    |raw_ptr| out_param.typ.from_out(raw_ptr).map_err(output_error),
                    self.com_error_info,
                    mark_dispatched,
                )
                .map(DirectResult::One)
            }
            CallStrategy::DirectFillArray => {
                let param = &self.info.parameters[0];
                let input_index = param.input_index.ok_or_else(|| {
                    invalid_argument("FillArray parameter is missing an input index")
                })?;
                let len = args
                    .get_value(input_index)
                    .as_array()
                    .ok_or_else(|| {
                        invalid_argument(
                            "DirectFillArray requires a pre-allocated array argument with the desired capacity",
                        )
                    })?
                    .len();
                call_direct_fill_array(
                    self.info.index,
                    obj,
                    param.typ.array_element_type(),
                    len,
                    self.com_error_info,
                    mark_dispatched,
                )
                .map(DirectResult::One)
            }
            CallStrategy::Direct1InFillArray => {
                let in_param = self.info.parameters.iter().find(|p| p.is_input()).unwrap();
                let fill_param = self
                    .info
                    .parameters
                    .iter()
                    .find(|p| p.is_fill_array())
                    .unwrap();
                let input_index = fill_param.input_index.ok_or_else(|| {
                    invalid_argument("FillArray parameter is missing an input index")
                })?;
                let len = args
                    .get_value(input_index)
                    .as_array()
                    .ok_or_else(|| {
                        invalid_argument(
                            "Direct1InFillArray requires a pre-allocated array argument with the desired capacity",
                        )
                    })?
                    .len();
                call_direct_1in_fill_array(
                    self.info.index,
                    obj,
                    fill_param.typ.array_element_type(),
                    args.get_value(in_param.value_index),
                    len,
                    self.com_error_info,
                    mark_dispatched,
                )
                .map(DirectResult::One)
            }
            CallStrategy::Libffi(_) => unreachable!("Libffi handled by caller"),
        }
    }

    fn call_dynamic_single_tracked<F>(
        &self,
        obj: *mut std::ffi::c_void,
        args: &[WinRTValue],
        mark_dispatched: F,
    ) -> windows_core::Result<Option<WinRTValue>>
    where
        F: FnOnce() -> windows_core::Result<()>,
    {
        let args = self.prepare_winrt_invocation_args(args)?;
        let mut mark_dispatched = Some(mark_dispatched);
        let mark_dispatched = || {
            self.prepare_output_cleanup()?;
            mark_dispatched
                .take()
                .expect("native dispatch marker must run exactly once")()
        };

        if let CallStrategy::Libffi(cif) = &self.strategy.0 {
            return call::call_method_dynamic_single(
                self.info.index,
                obj,
                &self.info.parameters,
                &args,
                self.info.out_count,
                &self.info.return_kind,
                cif,
                self.com_error_info,
                mark_dispatched,
            )
            .and_then(unwrap_single_native_call_value);
        }

        self.call_direct_tracked(obj, &args, mark_dispatched)?
            .into_single()
    }

    pub(crate) fn call_dynamic_tracked<F>(
        &self,
        obj: *mut std::ffi::c_void,
        args: &[WinRTValue],
        mark_dispatched: F,
    ) -> windows_core::Result<Vec<WinRTValue>>
    where
        F: FnOnce() -> windows_core::Result<()>,
    {
        let args = self.prepare_winrt_invocation_args(args)?;
        let mut mark_dispatched = Some(mark_dispatched);
        let mark_dispatched = || {
            self.prepare_output_cleanup()?;
            mark_dispatched
                .take()
                .expect("native dispatch marker must run exactly once")()
        };

        if let CallStrategy::Libffi(cif) = &self.strategy.0 {
            return call::call_method_dynamic(
                self.info.index,
                obj,
                &self.info.parameters,
                &args,
                self.info.out_count,
                &self.info.return_kind,
                cif,
                self.com_error_info,
                mark_dispatched,
            )
            .and_then(unwrap_winrt_call_values);
        }

        self.call_direct_tracked(obj, &args, mark_dispatched)
            .map(DirectResult::into_vec)
    }

    fn prepare_com_invocation_args<'a>(
        &self,
        args: &'a [crate::com::Value],
    ) -> windows_core::Result<ComInvocationArgs<'a>> {
        if args.len() != self.info.input_count {
            return Err(invalid_argument(&format!(
                "Argument count mismatch: expected {}, received {}",
                self.info.input_count,
                args.len()
            )));
        }
        let mut invocation_args = ComInvocationArgs::new(args);
        for parameter in &self.info.parameters {
            if parameter.is_fill_array() {
                let input_index = parameter.input_index.ok_or_else(|| {
                    invalid_argument("FillArray parameter is missing an input index")
                })?;
                let crate::com::Value::WinRt(value) = &args[input_index] else {
                    return Err(invalid_argument(
                        "Expected WinRT array argument for FillArray parameter",
                    ));
                };
                let typ = parameter.typ.as_winrt().ok_or_else(|| {
                    invalid_argument("FillArray parameter requires a WinRT array type")
                })?;
                validate_fill_array_input(typ, value)?;
                continue;
            }
            if !parameter.is_input() {
                continue;
            }
            let input_index = parameter.input_index.expect("input parameter index");
            if parameter.is_optional_out() {
                if !matches!(
                    &args[input_index],
                    crate::com::Value::WinRt(WinRTValue::Bool(_))
                ) {
                    return Err(invalid_argument(
                        "Optional COM output request must be a Boolean value",
                    ));
                }
                continue;
            }
            if parameter.typ.is_dispatch_params() {
                if !matches!(&args[input_index], crate::com::Value::DispatchParams(_)) {
                    return Err(invalid_argument(
                        "Argument type mismatch: expected DISPPARAMS",
                    ));
                }
                continue;
            }
            if parameter.typ.is_excep_info() {
                return Err(invalid_argument("EXCEPINFO is output-only"));
            }
            if let Some(expected_layout) = parameter.typ.native_struct_layout() {
                if parameter.typ.is_nullable_native_struct_pointer()
                    && matches!(
                        &args[input_index],
                        crate::com::Value::WinRt(value) if value.is_null_object()
                    )
                {
                    continue;
                }
                let value = match &args[input_index] {
                    crate::com::Value::NativeStruct(value) => value,
                    crate::com::Value::WinRt(value) => {
                        return Err(invalid_argument(&format!(
                            "Argument type mismatch: expected native struct `{}`, found {:?}",
                            expected_layout.name(),
                            value.get_type_kind()
                        )));
                    }
                    crate::com::Value::Buffer(_) => {
                        return Err(invalid_argument(
                            "COM buffer passed to a native struct parameter",
                        ));
                    }
                    _ => {
                        return Err(invalid_argument(
                            "COM-local value passed to a native struct parameter",
                        ));
                    }
                };
                if value.layout() != expected_layout {
                    return Err(invalid_argument(&format!(
                        "Native struct type mismatch: expected `{}`, received `{}`",
                        expected_layout.name(),
                        value.layout().name()
                    )));
                }
                continue;
            }

            if let Some(expected_layout) = parameter.typ.native_union_layout() {
                if parameter.typ.is_nullable_native_union_pointer()
                    && match &args[input_index] {
                        crate::com::Value::WinRt(WinRTValue::RawPtr(pointer)) => pointer.is_null(),
                        crate::com::Value::WinRt(value) => value.is_null_object(),
                        _ => false,
                    }
                {
                    continue;
                }
                let crate::com::Value::NativeUnion(value) = &args[input_index] else {
                    return Err(invalid_argument(&format!(
                        "Argument type mismatch: expected native union `{}`",
                        expected_layout.name()
                    )));
                };
                if value.layout() != expected_layout {
                    return Err(invalid_argument(&format!(
                        "Native union type mismatch: expected `{}`, received `{}`",
                        expected_layout.name(),
                        value.layout().name()
                    )));
                }
                continue;
            }

            // ComCallPlan has already rejected null for required inputs. A null
            // Automation pointer is distinct from a pointer to VT_NULL/VT_EMPTY.
            if (parameter.typ.is_variant() || parameter.typ.is_prop_variant())
                && matches!(
                    args[input_index],
                    crate::com::Value::WinRt(WinRTValue::Null)
                )
            {
                continue;
            }
            if parameter.typ.is_variant() {
                let crate::com::Value::Variant(value) = &args[input_index] else {
                    return Err(invalid_argument("Argument type mismatch: expected VARIANT"));
                };
                value
                    .validate_supported()
                    .map_err(|error| invalid_argument(&error.message()))?;
                continue;
            }

            if parameter.typ.is_bstr() {
                let crate::com::Value::Bstr(value) = &args[input_index] else {
                    return Err(invalid_argument("Argument type mismatch: expected BSTR"));
                };
                if value.as_deref().is_none() && !parameter.typ.is_nullable_bstr() {
                    return Err(invalid_argument(
                        "Null BSTR input requires a nullable BSTR contract",
                    ));
                }
                continue;
            }

            if parameter.typ.is_variant_by_value() {
                let crate::com::Value::Variant(value) = &args[input_index] else {
                    return Err(invalid_argument(
                        "Argument type mismatch: expected by-value VARIANT",
                    ));
                };
                value
                    .validate_supported()
                    .map_err(|error| invalid_argument(&error.message()))?;
                continue;
            }

            if parameter.typ.is_safe_array() {
                let crate::com::Value::SafeArray(value) = &args[input_index] else {
                    return Err(invalid_argument(
                        "Argument type mismatch: expected SAFEARRAY",
                    ));
                };
                if parameter
                    .typ
                    .safe_array_element()
                    .is_some_and(|expected| expected != value.element_type())
                {
                    return Err(invalid_argument(&format!(
                        "SAFEARRAY element type mismatch: expected {:?}, received {:?}",
                        parameter.typ.safe_array_element().unwrap(),
                        value.element_type()
                    )));
                }
                if parameter
                    .typ
                    .safe_array_interface_iid()
                    .is_some_and(|expected| value.interface_iid() != Some(expected))
                {
                    return Err(invalid_argument(&format!(
                        "SAFEARRAY interface IID mismatch: expected {:?}, received {:?}",
                        parameter.typ.safe_array_interface_iid().unwrap(),
                        value.interface_iid()
                    )));
                }
                continue;
            }

            if parameter.typ.is_prop_variant() {
                let crate::com::Value::PropVariant(value) = &args[input_index] else {
                    return Err(invalid_argument(
                        "Argument type mismatch: expected PROPVARIANT",
                    ));
                };
                value
                    .validate_supported()
                    .map_err(|error| invalid_argument(&error.message()))?;
                continue;
            }

            if parameter.typ.is_format_etc() {
                if !matches!(&args[input_index], crate::com::Value::FormatEtc(_)) {
                    return Err(invalid_argument(
                        "Argument type mismatch: expected FORMATETC",
                    ));
                }
                continue;
            }

            if parameter.typ.is_stg_medium() {
                let crate::com::Value::StgMedium(medium) = &args[input_index] else {
                    return Err(invalid_argument(
                        "Argument type mismatch: expected STGMEDIUM",
                    ));
                };
                if parameter.is_in_out() && medium.hglobal_bytes().is_err() {
                    return Err(invalid_argument("STGMEDIUM InOut requires TYMED_HGLOBAL"));
                }
                continue;
            }

            if parameter.typ.is_audio_format() {
                let is_format = matches!(&args[input_index], crate::com::Value::AudioFormat(_));
                let is_nullable_input = parameter.typ.is_nullable_audio_format_input()
                    && matches!(
                        &args[input_index],
                        crate::com::Value::WinRt(WinRTValue::Null)
                    );
                if !is_format && !is_nullable_input {
                    return Err(invalid_argument(
                        "Argument type mismatch: expected WAVEFORMATEX",
                    ));
                }
                continue;
            }

            let crate::com::Value::WinRt(value) = &args[input_index] else {
                return Err(invalid_argument(
                    "COM-local value passed to a scalar or pointer parameter",
                ));
            };
            if parameter.is_nullable_in_out() && matches!(value, WinRTValue::Null) {
                continue;
            }
            let coerced = if let Some(typ) = parameter.typ.as_winrt() {
                if typ.is_array() {
                    coerce_input_array(typ, value)?
                } else if let Some(iid) = parameter.expected_iid {
                    coerce_input_object_with_iid(&iid, || typ.display_name(), value)?
                } else if typ.kind().is_com_pointer() {
                    coerce_input_object(typ, value)?
                } else {
                    coerce_scalar_input(typ, value)?
                }
            } else {
                validate_pointer_input(value)?;
                None
            };
            if let Some(value) = coerced {
                invocation_args.replace(input_index, value);
            }
        }
        Ok(invocation_args)
    }

    pub(crate) fn call_com_dynamic<F>(
        &self,
        obj: *mut std::ffi::c_void,
        args: &[crate::com::Value],
        mark_dispatched: F,
    ) -> windows_core::Result<Vec<crate::com::Value>>
    where
        F: FnOnce() -> windows_core::Result<()>,
    {
        if matches!(self.info.return_kind, MethodReturn::CapturedHResult(_)) {
            return Err(invalid_argument(
                "captured HRESULT calls require the dedicated COM invocation path",
            ));
        }
        let invocation_args = self.prepare_com_invocation_args(args)?;
        let CallStrategy::Libffi(cif) = &self.strategy.0 else {
            return Err(invalid_argument(
                "native POD calls must use the prepared libffi plan",
            ));
        };
        call::call_method_dynamic(
            self.info.index,
            obj,
            &self.info.parameters,
            &invocation_args,
            self.info.out_count,
            &self.info.return_kind,
            cif,
            self.com_error_info,
            || {
                self.prepare_output_cleanup()?;
                mark_dispatched()
            },
        )
        .map(|values| {
            values
                .into_iter()
                .map(|value| match value {
                    NativeCallValue::WinRt(value) => crate::com::Value::WinRt(value),
                    NativeCallValue::NativeStruct(value) => crate::com::Value::NativeStruct(value),
                    NativeCallValue::NativeUnion(value) => crate::com::Value::NativeUnion(value),
                    NativeCallValue::Variant(value) => crate::com::Value::Variant(value),
                    NativeCallValue::SafeArray(value) => crate::com::Value::SafeArray(value),
                    NativeCallValue::PropVariant(value) => crate::com::Value::PropVariant(value),
                    NativeCallValue::ExcepInfo(value) => crate::com::Value::ExcepInfo(value),
                    NativeCallValue::StatStg(value) => crate::com::Value::StatStg(value),
                    NativeCallValue::FormatEtc(value) => crate::com::Value::FormatEtc(value),
                    NativeCallValue::StgMedium(value) => crate::com::Value::StgMedium(value),
                    NativeCallValue::AudioFormat(value) => crate::com::Value::AudioFormat(value),
                })
                .collect()
        })
    }

    pub(crate) fn call_com_dynamic_captured<F>(
        &self,
        obj: *mut std::ffi::c_void,
        args: &[crate::com::Value],
        before_dispatch: F,
    ) -> windows_core::Result<call::CapturedHResultCall>
    where
        F: FnOnce() -> windows_core::Result<()>,
    {
        let invocation_args = self.prepare_com_invocation_args(args)?;
        let CallStrategy::Libffi(cif) = &self.strategy.0 else {
            return Err(invalid_argument(
                "captured HRESULT calls must use the prepared libffi plan",
            ));
        };
        call::call_method_dynamic_captured(
            self.info.index,
            obj,
            &self.info.parameters,
            &invocation_args,
            self.info.out_count,
            &self.info.return_kind,
            cif,
            || {
                self.prepare_output_cleanup()?;
                before_dispatch()
            },
        )
    }
}

fn default_value_for_kind(table: &Arc<MetadataTable>, kind: TypeKind) -> WinRTValue {
    match kind {
        TypeKind::Bool => WinRTValue::Bool(false),
        TypeKind::I8 => WinRTValue::I8(0),
        TypeKind::U8 => WinRTValue::U8(0),
        TypeKind::I16 => WinRTValue::I16(0),
        TypeKind::U16 | TypeKind::Char16 => WinRTValue::U16(0),
        TypeKind::I32 => WinRTValue::I32(0),
        TypeKind::U32 => WinRTValue::U32(0),
        TypeKind::I64 => WinRTValue::I64(0),
        TypeKind::U64 => WinRTValue::U64(0),
        TypeKind::F32 => WinRTValue::F32(0.0),
        TypeKind::F64 => WinRTValue::F64(0.0),
        TypeKind::HString => WinRTValue::HString(windows_core::HSTRING::new()),
        TypeKind::Guid => WinRTValue::Guid(windows_core::GUID::zeroed()),
        TypeKind::HResult => WinRTValue::HResult(windows_core::HRESULT(0)),
        TypeKind::Object
        | TypeKind::Interface(_)
        | TypeKind::Delegate(_)
        | TypeKind::RuntimeClass(_)
        | TypeKind::Parameterized(_)
        | TypeKind::IAsyncAction
        | TypeKind::IAsyncActionWithProgress(_)
        | TypeKind::IAsyncOperation(_)
        | TypeKind::IAsyncOperationWithProgress(_) => WinRTValue::RawPtr(std::ptr::null_mut()),
        _ => table.make(kind).default_winrt_value(),
    }
}

#[inline]
fn from_out_for_kind(
    table: &Arc<MetadataTable>,
    kind: TypeKind,
    raw_ptr: *mut std::ffi::c_void,
) -> windows_core::Result<WinRTValue> {
    match kind {
        TypeKind::Object
        | TypeKind::Interface(_)
        | TypeKind::Delegate(_)
        | TypeKind::RuntimeClass(_) => {
            if raw_ptr.is_null() {
                Ok(WinRTValue::Null)
            } else {
                Ok(WinRTValue::object(unsafe {
                    windows_core::IUnknown::from_raw(raw_ptr)
                }))
            }
        }
        _ => table.make(kind).from_out(raw_ptr).map_err(output_error),
    }
}

fn coerce_prepared_scalar_input(
    table: &Arc<MetadataTable>,
    expected_kind: TypeKind,
    underlying_kind: TypeKind,
    value: &WinRTValue,
) -> windows_core::Result<Option<WinRTValue>> {
    match (expected_kind, value) {
        (TypeKind::Bool, WinRTValue::Bool(_))
        | (TypeKind::I8, WinRTValue::I8(_))
        | (TypeKind::U8, WinRTValue::U8(_))
        | (TypeKind::I16, WinRTValue::I16(_))
        | (TypeKind::U16 | TypeKind::Char16, WinRTValue::U16(_))
        | (TypeKind::I32, WinRTValue::I32(_))
        | (TypeKind::U32, WinRTValue::U32(_))
        | (TypeKind::I64, WinRTValue::I64(_))
        | (TypeKind::U64, WinRTValue::U64(_))
        | (TypeKind::F32, WinRTValue::F32(_))
        | (TypeKind::F64, WinRTValue::F64(_))
        | (TypeKind::Guid, WinRTValue::Guid(_))
        | (TypeKind::HString, WinRTValue::HString(_))
        | (TypeKind::HResult, WinRTValue::HResult(_) | WinRTValue::I32(_)) => Ok(None),
        (TypeKind::Enum(_), WinRTValue::I32(_)) if underlying_kind == TypeKind::I32 => Ok(None),
        (TypeKind::Enum(_), WinRTValue::U32(_)) if underlying_kind == TypeKind::U32 => Ok(None),
        (TypeKind::Enum(_), WinRTValue::Enum { value, type_handle })
            if Arc::ptr_eq(table, type_handle.table()) && type_handle.kind() == expected_kind =>
        {
            if underlying_kind == TypeKind::U32 {
                Ok(Some(WinRTValue::U32(*value as u32)))
            } else {
                Ok(None)
            }
        }
        (TypeKind::Struct(_), WinRTValue::Struct(actual))
            if Arc::ptr_eq(table, actual.type_handle().table())
                && actual.type_handle().kind() == expected_kind =>
        {
            Ok(None)
        }
        // Projected aliases and error paths fall through to the canonical helper.
        _ => coerce_scalar_input(&table.make(expected_kind), value),
    }
}

impl PreparedMethod {
    #[cfg(test)]
    pub(crate) fn prepared_call(&self) -> &Arc<PreparedCall> {
        &self.strategy
    }

    #[inline]
    fn validate_fast_getter(
        &self,
        label: &str,
        accepts: impl FnOnce(TypeKind) -> bool,
    ) -> windows_core::Result<()> {
        let valid = self.input_count == 0
            && self.out_count == 1
            && self.parameters.len() == 1
            && self.parameters[0].kind == ParamKind::Out
            && accepts(self.parameters[0].underlying_kind);
        if valid {
            Ok(())
        } else {
            Err(invalid_argument(&format!(
                "{label} requires a zero-input, one-output WinRT getter with the expected ABI type",
            )))
        }
    }

    #[inline]
    fn validate_fast_setter(
        &self,
        label: &str,
        accepts: impl FnOnce(TypeKind) -> bool,
    ) -> windows_core::Result<()> {
        let valid = self.input_count == 1
            && self.out_count == 0
            && self.parameters.len() == 1
            && self.parameters[0].kind == ParamKind::In
            && accepts(self.parameters[0].underlying_kind);
        if valid {
            Ok(())
        } else {
            Err(invalid_argument(&format!(
                "{label} requires a one-input, zero-output WinRT setter with the expected ABI type",
            )))
        }
    }

    pub(crate) fn call_getter_i32(&self, obj: *mut std::ffi::c_void) -> windows_core::Result<i32> {
        self.validate_fast_getter("get_i32", |kind| matches!(kind, TypeKind::I32))?;
        call_raw_getter_scalar(self.index, obj, false)
    }

    pub(crate) fn call_getter_u32(&self, obj: *mut std::ffi::c_void) -> windows_core::Result<u32> {
        self.validate_fast_getter("get_u32", |kind| matches!(kind, TypeKind::U32))?;
        call_raw_getter_scalar(self.index, obj, false)
    }

    pub(crate) fn call_getter_i64(&self, obj: *mut std::ffi::c_void) -> windows_core::Result<i64> {
        self.validate_fast_getter("get_i64", |kind| matches!(kind, TypeKind::I64))?;
        call_raw_getter_scalar(self.index, obj, false)
    }

    pub(crate) fn call_getter_u64(&self, obj: *mut std::ffi::c_void) -> windows_core::Result<u64> {
        self.validate_fast_getter("get_u64", |kind| matches!(kind, TypeKind::U64))?;
        call_raw_getter_scalar(self.index, obj, false)
    }

    pub(crate) fn call_getter_f32(&self, obj: *mut std::ffi::c_void) -> windows_core::Result<f32> {
        self.validate_fast_getter("get_f32", |kind| matches!(kind, TypeKind::F32))?;
        call_raw_getter_scalar(self.index, obj, false)
    }

    pub(crate) fn call_getter_f64(&self, obj: *mut std::ffi::c_void) -> windows_core::Result<f64> {
        self.validate_fast_getter("get_f64", |kind| matches!(kind, TypeKind::F64))?;
        call_raw_getter_scalar(self.index, obj, false)
    }

    pub(crate) fn call_getter_bool(
        &self,
        obj: *mut std::ffi::c_void,
    ) -> windows_core::Result<bool> {
        self.validate_fast_getter("get_bool", |kind| matches!(kind, TypeKind::Bool))?;
        call_raw_getter_scalar::<u8>(self.index, obj, false).map(|out| out != 0)
    }

    pub(crate) fn call_getter_hstring(
        &self,
        obj: *mut std::ffi::c_void,
    ) -> windows_core::Result<windows_core::HSTRING> {
        self.validate_fast_getter("get_hstring", |kind| matches!(kind, TypeKind::HString))?;
        call_raw_getter_hstring(self.index, obj, false)
    }

    pub(crate) fn call_getter_object(
        &self,
        table: &Arc<MetadataTable>,
        obj: *mut std::ffi::c_void,
    ) -> windows_core::Result<WinRTValue> {
        self.validate_fast_getter("get_object", TypeKind::is_com_pointer)?;
        self.call_direct_0in_1out(table, obj)
    }

    pub(crate) fn call_setter_hstring(
        &self,
        obj: *mut std::ffi::c_void,
        value: &windows_core::HSTRING,
    ) -> windows_core::Result<()> {
        self.validate_fast_setter("set_hstring", |kind| matches!(kind, TypeKind::HString))?;
        let raw: *mut std::ffi::c_void = unsafe { std::mem::transmute_copy(value) };
        call::call_winrt_method_1(self.index, obj, raw).ok()
    }

    pub(crate) fn call_setter_bool(
        &self,
        obj: *mut std::ffi::c_void,
        value: bool,
    ) -> windows_core::Result<()> {
        self.validate_fast_setter("set_bool", |kind| matches!(kind, TypeKind::Bool))?;
        call::call_winrt_method_1(self.index, obj, u8::from(value)).ok()
    }

    pub(crate) fn call_setter_i32(
        &self,
        obj: *mut std::ffi::c_void,
        value: i32,
    ) -> windows_core::Result<()> {
        self.validate_fast_setter("set_i32", |kind| matches!(kind, TypeKind::I32))?;
        call::call_winrt_method_1(self.index, obj, value).ok()
    }

    pub(crate) fn call_setter_u32(
        &self,
        obj: *mut std::ffi::c_void,
        value: u32,
    ) -> windows_core::Result<()> {
        self.validate_fast_setter("set_u32", |kind| matches!(kind, TypeKind::U32))?;
        call::call_winrt_method_1(self.index, obj, value).ok()
    }

    pub(crate) fn call_setter_i64(
        &self,
        obj: *mut std::ffi::c_void,
        value: i64,
    ) -> windows_core::Result<()> {
        self.validate_fast_setter("set_i64", |kind| matches!(kind, TypeKind::I64))?;
        call::call_winrt_method_1(self.index, obj, value).ok()
    }

    pub(crate) fn call_setter_u64(
        &self,
        obj: *mut std::ffi::c_void,
        value: u64,
    ) -> windows_core::Result<()> {
        self.validate_fast_setter("set_u64", |kind| matches!(kind, TypeKind::U64))?;
        call::call_winrt_method_1(self.index, obj, value).ok()
    }

    pub(crate) fn call_setter_f32(
        &self,
        obj: *mut std::ffi::c_void,
        value: f32,
    ) -> windows_core::Result<()> {
        self.validate_fast_setter("set_f32", |kind| matches!(kind, TypeKind::F32))?;
        call::call_winrt_method_1(self.index, obj, value).ok()
    }

    pub(crate) fn call_setter_f64(
        &self,
        obj: *mut std::ffi::c_void,
        value: f64,
    ) -> windows_core::Result<()> {
        self.validate_fast_setter("set_f64", |kind| matches!(kind, TypeKind::F64))?;
        call::call_winrt_method_1(self.index, obj, value).ok()
    }

    pub(crate) fn call_setter_object(
        &self,
        table: &Arc<MetadataTable>,
        obj: *mut std::ffi::c_void,
        value: &WinRTValue,
    ) -> windows_core::Result<()> {
        self.validate_fast_setter("set_object", |kind| kind.is_com_pointer())?;
        let parameter = &self.parameters[0];
        let iid = parameter
            .expected_iid
            .or_else(|| try_expected_object_iid(&table.make(parameter.typ)))
            .ok_or_else(|| {
                invalid_argument("set_object requires a COM interface parameter with a valid IID")
            })?;
        call_raw_setter_object(
            self.index,
            obj,
            &iid,
            || table.display_name_kind(parameter.typ),
            value,
            false,
        )
    }

    fn prepare_invocation_args<'a>(
        &self,
        table: &Arc<MetadataTable>,
        args: &'a [WinRTValue],
    ) -> windows_core::Result<InvocationArgs<'a>> {
        if args.len() != self.input_count {
            return Err(invalid_argument(&format!(
                "Argument count mismatch: expected {}, received {}",
                self.input_count,
                args.len()
            )));
        }

        let mut args = InvocationArgs::new(args);
        for parameter in self.parameters.iter() {
            if parameter.is_out() {
                validate_output_kind(parameter.typ)?;
            }
            if parameter.is_fill_array() {
                let input_index = parameter.input_index.ok_or_else(|| {
                    invalid_argument("FillArray parameter is missing an input index")
                })?;
                validate_fill_array_input(&table.make(parameter.typ), args.get_value(input_index))?;
                continue;
            }
            if !parameter.is_input() {
                continue;
            }
            let input_index = parameter.input_index.expect("input parameter index");
            let value = args.get_value(input_index);
            let coerced = if parameter.array_element_kind.is_some() {
                coerce_input_array_with_element_iid(
                    &table.make(parameter.typ),
                    parameter.array_element_expected_iid,
                    value,
                )?
            } else if let Some(iid) = parameter.expected_iid {
                coerce_input_object_with_iid(
                    &iid,
                    || table.display_name_kind(parameter.typ),
                    value,
                )?
            } else if parameter.typ.is_com_pointer() {
                coerce_input_object(&table.make(parameter.typ), value)?
            } else {
                coerce_prepared_scalar_input(
                    table,
                    parameter.typ,
                    parameter.underlying_kind,
                    value,
                )?
            };
            if let Some(value) = coerced {
                args.replace(input_index, value);
            }
        }
        Ok(args)
    }

    #[inline]
    fn call_direct_0in_1out(
        &self,
        table: &Arc<MetadataTable>,
        obj: *mut std::ffi::c_void,
    ) -> windows_core::Result<WinRTValue> {
        let param = &self.parameters[0];
        macro_rules! direct_out {
            ($ty:ty, $ctor:expr) => {{
                let v: $ty = call_raw_getter_scalar(self.index, obj, false)?;
                Ok($ctor(v))
            }};
        }
        match param.typ {
            TypeKind::Bool => direct_out!(u8, |v| WinRTValue::Bool(v != 0)),
            TypeKind::I8 => direct_out!(i8, WinRTValue::I8),
            TypeKind::U8 => direct_out!(u8, WinRTValue::U8),
            TypeKind::I16 => direct_out!(i16, WinRTValue::I16),
            TypeKind::U16 | TypeKind::Char16 => direct_out!(u16, WinRTValue::U16),
            TypeKind::I32 => direct_out!(i32, WinRTValue::I32),
            TypeKind::U32 => direct_out!(u32, WinRTValue::U32),
            TypeKind::I64 => direct_out!(i64, WinRTValue::I64),
            TypeKind::U64 => direct_out!(u64, WinRTValue::U64),
            TypeKind::F32 => direct_out!(f32, WinRTValue::F32),
            TypeKind::F64 => direct_out!(f64, WinRTValue::F64),
            TypeKind::HString => {
                call_raw_getter_hstring(self.index, obj, false).map(WinRTValue::HString)
            }
            TypeKind::HResult => {
                direct_out!(i32, |hr| WinRTValue::HResult(windows_core::HRESULT(hr)))
            }
            TypeKind::Guid => {
                let mut g = windows_core::GUID::zeroed();
                call::call_winrt_method_1(
                    self.index,
                    obj,
                    &mut g as *mut windows_core::GUID as *mut std::ffi::c_void,
                )
                .ok()?;
                Ok(WinRTValue::Guid(g))
            }
            kind if kind.is_com_pointer() => {
                let mut raw: *mut std::ffi::c_void = std::ptr::null_mut();
                let hr = call::call_winrt_method_1(
                    self.index,
                    obj,
                    &mut raw as *mut *mut std::ffi::c_void as *mut std::ffi::c_void,
                );
                if let Err(error) = hr.ok() {
                    unsafe { param.output_cleanup.cleanup(raw) };
                    return Err(error);
                }
                let mut out = from_out_for_kind(table, param.typ, raw)?;
                out.sanitize_null_object();
                Ok(out)
            }
            _ => {
                let mut out = default_value_for_kind(table, param.typ);
                let hr = call::call_winrt_method_1(self.index, obj, out.out_ptr());
                if let Err(error) = hr.ok() {
                    if let WinRTValue::RawPtr(ptr) = &mut out {
                        unsafe { param.output_cleanup.cleanup(*ptr) };
                        *ptr = std::ptr::null_mut();
                    }
                    return Err(error);
                }
                if let WinRTValue::RawPtr(raw_ptr) = out {
                    out = from_out_for_kind(table, param.typ, raw_ptr)?;
                }
                out.sanitize_null_object();
                Ok(out)
            }
        }
    }

    #[inline]
    fn call_direct_1out_with(
        &self,
        table: &Arc<MetadataTable>,
        out_param: &PreparedParameter,
        call_fn: impl FnOnce(*mut std::ffi::c_void) -> windows_core::HRESULT,
    ) -> windows_core::Result<WinRTValue> {
        match out_param.typ {
            TypeKind::Bool => {
                let mut out: u8 = 0;
                call_fn(&mut out as *mut u8 as *mut std::ffi::c_void).ok()?;
                Ok(WinRTValue::Bool(out != 0))
            }
            TypeKind::I32 => {
                let mut out: i32 = 0;
                call_fn(&mut out as *mut i32 as *mut std::ffi::c_void).ok()?;
                Ok(WinRTValue::I32(out))
            }
            TypeKind::U32 => {
                let mut out: u32 = 0;
                call_fn(&mut out as *mut u32 as *mut std::ffi::c_void).ok()?;
                Ok(WinRTValue::U32(out))
            }
            TypeKind::HString => {
                let mut out = windows_core::HSTRING::new();
                call_fn(&mut out as *mut windows_core::HSTRING as *mut std::ffi::c_void).ok()?;
                Ok(WinRTValue::HString(out))
            }
            kind if kind.is_com_pointer() => {
                let mut raw: *mut std::ffi::c_void = std::ptr::null_mut();
                let hr = call_fn(&mut raw as *mut *mut std::ffi::c_void as *mut std::ffi::c_void);
                if let Err(error) = hr.ok() {
                    unsafe { out_param.output_cleanup.cleanup(raw) };
                    return Err(error);
                }
                let mut out = from_out_for_kind(table, out_param.typ, raw)?;
                out.sanitize_null_object();
                Ok(out)
            }
            _ => {
                let mut out = default_value_for_kind(table, out_param.typ);
                let hr = call_fn(out.out_ptr());
                if let Err(error) = hr.ok() {
                    if let WinRTValue::RawPtr(ptr) = &mut out {
                        unsafe { out_param.output_cleanup.cleanup(*ptr) };
                        *ptr = std::ptr::null_mut();
                    }
                    return Err(error);
                }
                if let WinRTValue::RawPtr(raw_ptr) = out {
                    out = from_out_for_kind(table, out_param.typ, raw_ptr)?;
                }
                out.sanitize_null_object();
                Ok(out)
            }
        }
    }

    #[inline]
    pub(crate) fn call_dynamic_single(
        &self,
        table: &Arc<MetadataTable>,
        obj: *mut std::ffi::c_void,
        args: &[WinRTValue],
    ) -> windows_core::Result<Option<WinRTValue>> {
        match &self.strategy.0 {
            CallStrategy::Direct0In1Out if args.is_empty() => {
                validate_output_kind(self.parameters[0].typ)?;
                self.call_direct_0in_1out(table, obj).map(Some)
            }
            CallStrategy::Direct0In0Out if args.is_empty() => {
                call::call_winrt_method_0(self.index, obj).ok()?;
                Ok(None)
            }
            _ => self.call_dynamic_single_general(table, obj, args),
        }
    }

    fn call_dynamic_single_general(
        &self,
        table: &Arc<MetadataTable>,
        obj: *mut std::ffi::c_void,
        args: &[WinRTValue],
    ) -> windows_core::Result<Option<WinRTValue>> {
        if self.out_count > 1 {
            return Err(invalid_argument(
                "invoke_single requires a method with at most one output parameter",
            ));
        }

        let args = self.prepare_invocation_args(table, args)?;
        match &self.strategy.0 {
            CallStrategy::Direct0In0Out => {
                call::call_winrt_method_0(self.index, obj).ok()?;
                Ok(None)
            }
            CallStrategy::Direct0In1Out => self.call_direct_0in_1out(table, obj).map(Some),
            CallStrategy::Direct1In0Out => {
                call::call_1in(self.index, obj, args.get_value(0)).ok()?;
                Ok(None)
            }
            CallStrategy::Direct1In1Out => {
                let out_param = self.parameters.last().unwrap();
                self.call_direct_1out_with(table, out_param, |out_ptr| {
                    call::call_1in_1out(self.index, obj, args.get_value(0), out_ptr)
                })
                .map(Some)
            }
            CallStrategy::Direct2In0Out => {
                call::call_2in(self.index, obj, args.get_value(0), args.get_value(1)).ok()?;
                Ok(None)
            }
            CallStrategy::Direct2In1Out => {
                let out_param = self.parameters.last().unwrap();
                self.call_direct_1out_with(table, out_param, |out_ptr| {
                    call::call_2in_1out(
                        self.index,
                        obj,
                        args.get_value(0),
                        args.get_value(1),
                        out_ptr,
                    )
                })
                .map(Some)
            }
            CallStrategy::Direct3In0Out => {
                call::call_3in(
                    self.index,
                    obj,
                    args.get_value(0),
                    args.get_value(1),
                    args.get_value(2),
                )
                .ok()?;
                Ok(None)
            }
            CallStrategy::Direct3In1Out => {
                let out_param = self.parameters.last().unwrap();
                self.call_direct_1out_with(table, out_param, |out_ptr| {
                    call::call_3in_1out(
                        self.index,
                        obj,
                        args.get_value(0),
                        args.get_value(1),
                        args.get_value(2),
                        out_ptr,
                    )
                })
                .map(Some)
            }
            CallStrategy::DirectReceiveArray => call_direct_receive_array(
                self.index,
                obj,
                table.make(
                    self.parameters[0]
                        .array_element_kind
                        .expect("ReceiveArray element kind"),
                ),
                false,
                || Ok(()),
            )
            .map(Some),
            CallStrategy::DirectPassArray0Out => {
                let in_param = self.parameters.iter().find(|p| p.is_input()).unwrap();
                let array_data =
                    args.get_value(in_param.value_index)
                        .as_array()
                        .ok_or_else(|| {
                            invalid_argument("Expected WinRTValue::Array for PassArray parameter")
                        })?;
                call_direct_pass_array_0out(self.index, obj, array_data, false, || Ok(()))?;
                Ok(None)
            }
            CallStrategy::DirectPassArray1Out => {
                let in_param = self.parameters.iter().find(|p| p.is_input()).unwrap();
                let out_param = self.parameters.iter().find(|p| p.is_out()).unwrap();
                let array_data =
                    args.get_value(in_param.value_index)
                        .as_array()
                        .ok_or_else(|| {
                            invalid_argument("Expected WinRTValue::Array for PassArray parameter")
                        })?;
                call_direct_pass_array_1out(
                    self.index,
                    obj,
                    array_data,
                    default_value_for_kind(table, out_param.typ),
                    out_param.output_cleanup,
                    |raw_ptr| from_out_for_kind(table, out_param.typ, raw_ptr),
                    false,
                    || Ok(()),
                )
                .map(Some)
            }
            CallStrategy::DirectFillArray => {
                let param = &self.parameters[0];
                let input_index = param.input_index.ok_or_else(|| {
                    invalid_argument("FillArray parameter is missing an input index")
                })?;
                let len = args
                    .get_value(input_index)
                    .as_array()
                    .ok_or_else(|| {
                        invalid_argument(
                            "DirectFillArray requires a pre-allocated array argument with the desired capacity",
                        )
                    })?
                    .len();
                call_direct_fill_array(
                    self.index,
                    obj,
                    table.make(param.array_element_kind.expect("FillArray element kind")),
                    len,
                    false,
                    || Ok(()),
                )
                .map(Some)
            }
            CallStrategy::Direct1InFillArray => {
                let in_param = self.parameters.iter().find(|p| p.is_input()).unwrap();
                let fill_param = self.parameters.iter().find(|p| p.is_fill_array()).unwrap();
                let input_index = fill_param.input_index.ok_or_else(|| {
                    invalid_argument("FillArray parameter is missing an input index")
                })?;
                let len = args
                    .get_value(input_index)
                    .as_array()
                    .ok_or_else(|| {
                        invalid_argument(
                            "Direct1InFillArray requires a pre-allocated array argument with the desired capacity",
                        )
                    })?
                    .len();
                call_direct_1in_fill_array(
                    self.index,
                    obj,
                    table.make(
                        fill_param
                            .array_element_kind
                            .expect("FillArray element kind"),
                    ),
                    args.get_value(in_param.value_index),
                    len,
                    false,
                    || Ok(()),
                )
                .map(Some)
            }
            CallStrategy::Libffi(cif) => {
                let bound = InlineBoundParams::from_prepared(&self.parameters, table);
                call::call_method_dynamic_single(
                    self.index,
                    obj,
                    bound.as_slice(),
                    &args,
                    self.out_count,
                    &MethodReturn::HResult,
                    cif,
                    false,
                    || Ok(()),
                )
                .and_then(unwrap_single_native_call_value)
            }
        }
    }

    #[inline]
    pub(crate) fn call_dynamic(
        &self,
        table: &Arc<MetadataTable>,
        obj: *mut std::ffi::c_void,
        args: &[WinRTValue],
    ) -> windows_core::Result<Vec<WinRTValue>> {
        if self.out_count <= 1 {
            return self
                .call_dynamic_single(table, obj, args)
                .map(|result| result.map_or_else(Vec::new, |value| vec![value]));
        }
        self.call_dynamic_multi_out(table, obj, args)
    }

    #[cold]
    #[inline(never)]
    fn call_dynamic_multi_out(
        &self,
        table: &Arc<MetadataTable>,
        obj: *mut std::ffi::c_void,
        args: &[WinRTValue],
    ) -> windows_core::Result<Vec<WinRTValue>> {
        let args = self.prepare_invocation_args(table, args)?;
        let CallStrategy::Libffi(cif) = &self.strategy.0 else {
            unreachable!("multi-output methods must lower to CallStrategy::Libffi")
        };
        let bound = InlineBoundParams::from_prepared(&self.parameters, table);
        call::call_method_dynamic(
            self.index,
            obj,
            bound.as_slice(),
            &args,
            self.out_count,
            &MethodReturn::HResult,
            cif,
            false,
            || Ok(()),
        )
        .and_then(unwrap_winrt_call_values)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use windows::Foundation::{IStringable, IUriRuntimeClass, Uri};
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
    use windows_core::{IInspectable, Interface, h};

    #[repr(C)]
    struct FakeComObject {
        vtable: *const *mut std::ffi::c_void,
        calls: AtomicU32,
    }

    #[repr(C)]
    struct FailureGetterObject {
        vtable: *const *mut std::ffi::c_void,
        output: *mut std::ffi::c_void,
    }

    #[repr(C)]
    struct TrackedUnknown {
        vtable: *const *mut std::ffi::c_void,
        refs: AtomicU32,
    }

    unsafe extern "system" fn tracked_query_interface(
        this: *mut std::ffi::c_void,
        iid: *const windows_core::GUID,
        object: *mut *mut std::ffi::c_void,
    ) -> windows_core::HRESULT {
        if unsafe { *iid } == windows_core::IUnknown::IID {
            unsafe {
                *object = this;
                tracked_add_ref(this);
            }
            return windows_core::HRESULT(0);
        }
        unsafe { *object = std::ptr::null_mut() };
        windows_core::HRESULT(0x80004002u32 as i32)
    }

    unsafe extern "system" fn tracked_add_ref(this: *mut std::ffi::c_void) -> u32 {
        let object = unsafe { &*this.cast::<TrackedUnknown>() };
        object.refs.fetch_add(1, Ordering::SeqCst) + 1
    }

    unsafe extern "system" fn tracked_release(this: *mut std::ffi::c_void) -> u32 {
        let object = unsafe { &*this.cast::<TrackedUnknown>() };
        object.refs.fetch_sub(1, Ordering::SeqCst).wrapping_sub(1)
    }

    unsafe extern "system" fn tracked_release_clearing_error(this: *mut std::ffi::c_void) -> u32 {
        let _ = crate::com::set_error_info(None);
        unsafe { tracked_release(this) }
    }

    fn expect_windows_error(error: crate::Error) -> windows_core::Error {
        let crate::Error::WindowsError(error) = error else {
            panic!("expected Windows error, got {error:?}");
        };
        error
    }

    unsafe extern "system" fn fail_after_writing_object(
        this: *mut std::ffi::c_void,
        output: *mut *mut std::ffi::c_void,
    ) -> windows_core::HRESULT {
        let object = unsafe { &*(this.cast::<FailureGetterObject>()) };
        unsafe { *output = object.output };
        windows_core::HRESULT(0x80004005u32 as i32)
    }

    unsafe extern "system" fn increment_struct_first_field(
        this: *mut std::ffi::c_void,
        value: *mut i32,
    ) -> windows_core::HRESULT {
        let object = unsafe { &*(this as *const FakeComObject) };
        object.calls.fetch_add(1, Ordering::Relaxed);
        unsafe { *value += 1 };
        windows_core::HRESULT(0)
    }

    unsafe extern "system" fn record_i32(
        this: *mut std::ffi::c_void,
        _value: i32,
    ) -> windows_core::HRESULT {
        let object = unsafe { &*(this as *const FakeComObject) };
        object.calls.fetch_add(1, Ordering::Relaxed);
        windows_core::HRESULT(0)
    }

    unsafe extern "system" fn write_bool(
        _this: *mut std::ffi::c_void,
        value: *mut u8,
    ) -> windows_core::HRESULT {
        unsafe { *value = 1 };
        windows_core::HRESULT(0)
    }

    unsafe extern "system" fn record_bool(
        this: *mut std::ffi::c_void,
        value: u8,
    ) -> windows_core::HRESULT {
        let object = unsafe { &*(this as *const FakeComObject) };
        object.calls.store(value as u32, Ordering::Relaxed);
        windows_core::HRESULT(0)
    }

    fn struct_in_out_method(
        table: &Arc<MetadataTable>,
        expected: TypeHandle,
    ) -> (Method, FakeComObject, Box<[*mut std::ffi::c_void; 1]>) {
        let method = AbiMethodSignature::new(table)
            .add_in_out_type(ParameterType::winrt(expected))
            .build(0);
        let vtable = Box::new([increment_struct_first_field as *mut std::ffi::c_void]);
        let object = FakeComObject {
            vtable: vtable.as_ptr(),
            calls: AtomicU32::new(0),
        };
        (method, object, vtable)
    }

    #[test]
    fn fill_array_tracks_distinct_input_and_output_indices() {
        let table = MetadataTable::new();
        let method = AbiMethodSignature::new(&table)
            .add_in_type(ParameterType::winrt(table.u32_type()))
            .add_out_fill_type(ParameterType::winrt(table.array(&table.hstring())))
            .add_out_type(ParameterType::winrt(table.u32_type()))
            .build(6);

        assert_eq!(method.info.parameters[0].value_index, 0);
        assert_eq!(method.info.parameters[0].input_index, Some(0));
        assert_eq!(method.info.parameters[1].value_index, 0);
        assert_eq!(method.info.parameters[1].input_index, Some(1));
        assert_eq!(method.info.parameters[2].value_index, 1);
        assert_eq!(method.info.parameters[2].input_index, None);
    }

    #[test]
    fn rejecting_dispatch_guard_skips_fill_array_fast_paths() {
        unsafe extern "system" fn fill(
            this: *mut std::ffi::c_void,
            _capacity: u32,
            _data: *mut u8,
        ) -> windows_core::HRESULT {
            unsafe { record_i32(this, 0) }
        }
        unsafe extern "system" fn fill_after_scalar(
            this: *mut std::ffi::c_void,
            _value: u32,
            capacity: u32,
            data: *mut u8,
        ) -> windows_core::HRESULT {
            unsafe { fill(this, capacity, data) }
        }

        let table = MetadataTable::new();
        let array_type = table.array(&table.i32_type());
        for with_scalar in [false, true] {
            let mut signature = AbiMethodSignature::new(&table);
            let mut args = Vec::new();
            if with_scalar {
                signature = signature.add_in_type(ParameterType::winrt(table.u32_type()));
                args.push(WinRTValue::U32(7));
            }
            let method = signature
                .add_out_fill_type(ParameterType::winrt(array_type.clone()))
                .build(0);
            assert!(matches!(
                (&method.strategy.0, with_scalar),
                (CallStrategy::DirectFillArray, false) | (CallStrategy::Direct1InFillArray, true)
            ));
            args.push(WinRTValue::Array(crate::array::ArrayData::from_values(
                table.i32_type(),
                &[WinRTValue::I32(0), WinRTValue::I32(0)],
            )));
            let vtable = Box::new([if with_scalar {
                fill_after_scalar as *mut std::ffi::c_void
            } else {
                fill as *mut std::ffi::c_void
            }]);
            let mut object = FakeComObject {
                vtable: vtable.as_ptr(),
                calls: AtomicU32::new(0),
            };
            let error = method
                .call_dynamic_tracked((&mut object as *mut FakeComObject).cast(), &args, || {
                    Err(windows_core::HRESULT(0x80004004u32 as i32).into())
                })
                .unwrap_err();
            assert_eq!(error.code().0, 0x80004004u32 as i32);
            assert_eq!(object.calls.load(Ordering::Relaxed), 0);
        }
    }

    #[test]
    fn fast_accessors_reject_incompatible_method_shapes() {
        let table = MetadataTable::new();
        let setter = AbiMethodSignature::new(&table)
            .add_in_type(ParameterType::winrt(table.i32_type()))
            .build(0);
        assert!(setter.call_getter_i32(std::ptr::null_mut()).is_err());

        let getter = AbiMethodSignature::new(&table)
            .add_out_type(ParameterType::winrt(table.i32_type()))
            .build(0);
        assert!(getter.call_setter_i32(std::ptr::null_mut(), 1).is_err());

        let boolean_setter = AbiMethodSignature::new(&table)
            .add_in_type(ParameterType::winrt(table.bool_type()))
            .build(0);
        assert!(
            boolean_setter
                .call_setter_i32(std::ptr::null_mut(), 1)
                .is_err()
        );
    }

    #[test]
    fn fast_boolean_accessors_use_u8_abi() {
        let table = MetadataTable::new();
        let getter = AbiMethodSignature::new(&table)
            .add_out_type(ParameterType::winrt(table.bool_type()))
            .build(0);
        let getter_vtable = Box::new([write_bool as *mut std::ffi::c_void]);
        let getter_object = FakeComObject {
            vtable: getter_vtable.as_ptr(),
            calls: AtomicU32::new(0),
        };
        assert!(
            getter
                .call_getter_bool(&getter_object as *const _ as *mut _)
                .unwrap()
        );

        let setter = AbiMethodSignature::new(&table)
            .add_in_type(ParameterType::winrt(table.bool_type()))
            .build(0);
        let setter_vtable = Box::new([record_bool as *mut std::ffi::c_void]);
        let setter_object = FakeComObject {
            vtable: setter_vtable.as_ptr(),
            calls: AtomicU32::new(0),
        };
        setter
            .call_setter_bool(&setter_object as *const _ as *mut _, true)
            .unwrap();
        assert_eq!(setter_object.calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn rejects_incorrect_argument_count_before_native_call() {
        let table = MetadataTable::new();
        let method = AbiMethodSignature::new(&table)
            .add_in_type(ParameterType::winrt(table.i32_type()))
            .build(0);
        let vtable = Box::new([record_i32 as *mut std::ffi::c_void]);
        let mut object = FakeComObject {
            vtable: vtable.as_ptr(),
            calls: AtomicU32::new(0),
        };

        let error = method
            .call_dynamic((&mut object as *mut FakeComObject).cast(), &[])
            .unwrap_err();

        assert_eq!(error.code().0, 0x80070057u32 as i32);
        assert!(error.message().contains("Argument count mismatch"));
        assert_eq!(object.calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn object_fast_getter_releases_failure_written_output() {
        let output_vtable = Box::new([
            tracked_query_interface as *mut std::ffi::c_void,
            tracked_add_ref as *mut std::ffi::c_void,
            tracked_release as *mut std::ffi::c_void,
        ]);
        let mut output = TrackedUnknown {
            vtable: output_vtable.as_ptr(),
            refs: AtomicU32::new(1),
        };
        let getter_vtable = Box::new([fail_after_writing_object as *mut std::ffi::c_void]);
        let mut getter = FailureGetterObject {
            vtable: getter_vtable.as_ptr(),
            output: (&mut output as *mut TrackedUnknown).cast(),
        };
        let table = MetadataTable::new();
        let method = AbiMethodSignature::new(&table)
            .add_out_type(ParameterType::winrt(table.object()))
            .build(0);

        let error = method
            .call_getter_object((&mut getter as *mut FailureGetterObject).cast())
            .expect_err("failure HRESULT must not produce an object");

        assert_eq!(error.code().0, 0x80004005u32 as i32);
        assert_eq!(output.refs.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn winrt_async_extraction_releases_adopted_and_pending_outputs_once() {
        use std::ffi::c_void;
        unsafe extern "system" fn write_outputs(
            this: *mut c_void,
            first: *mut *mut c_void,
            second: *mut *mut c_void,
        ) -> windows_core::HRESULT {
            let host = unsafe { &*this.cast::<FailureGetterObject>() };
            unsafe {
                *first = host.output;
                *second = host.output.cast::<TrackedUnknown>().add(1).cast();
            }
            windows_core::HRESULT(0)
        }

        let table = MetadataTable::new();
        let generic = table.generic(crate::metadata_table::IASYNC_OPERATION, 1);
        let invalid = table.parameterized(&generic, &[table.array(&table.i32_type())]);
        assert!(invalid.iid().is_none());
        let vtable = [
            tracked_query_interface as *mut c_void,
            tracked_add_ref as *mut c_void,
            tracked_release as *mut c_void,
        ];
        let methods = [write_outputs as *mut c_void];
        for (typ, expected) in [(table.async_action(), 0x80004002u32), (invalid, 0x80070057)] {
            let mut outputs = [(); 2].map(|_| TrackedUnknown {
                vtable: vtable.as_ptr(),
                refs: AtomicU32::new(1),
            });
            let mut host = FailureGetterObject {
                vtable: methods.as_ptr(),
                output: outputs.as_mut_ptr().cast(),
            };
            let method = AbiMethodSignature::new(&table)
                .add_out_type(ParameterType::winrt(typ))
                .add_out_type(ParameterType::winrt(table.object()))
                .build(0);
            let error = method
                .call_dynamic(std::ptr::from_mut(&mut host).cast(), &[])
                .unwrap_err();
            assert_eq!(error.code().0 as u32, expected);
            assert_eq!(outputs.map(|output| output.refs.into_inner()), [0, 0]);
        }
    }

    #[test]
    fn unsupported_winrt_outputs_never_reach_direct_or_libffi_dispatch() {
        use std::ffi::c_void;
        unsafe extern "system" fn one(
            this: *mut c_void,
            _: *mut *mut c_void,
        ) -> windows_core::HRESULT {
            unsafe { &*this.cast::<FakeComObject>() }
                .calls
                .fetch_add(1, Ordering::Relaxed);
            windows_core::HRESULT(0)
        }
        unsafe extern "system" fn two(
            this: *mut c_void,
            out: *mut *mut c_void,
            _: *mut u32,
        ) -> windows_core::HRESULT {
            unsafe { one(this, out) }
        }
        let table = MetadataTable::new();
        let methods = [one as *mut c_void, two as *mut c_void];
        let mut host = FakeComObject {
            vtable: methods.as_ptr(),
            calls: AtomicU32::new(0),
        };
        let raw = std::ptr::from_mut(&mut host).cast();
        for typ in [
            table.out_value(&table.object()),
            table.array_of_iunknown(),
            table.generic(crate::metadata_table::IVECTOR, 1),
        ] {
            let single = crate::MethodSignature::new(&table).add_out(typ);
            let multi = single.clone().add_out(table.u32_type());
            let handle = crate::MethodHandle::from_signature(table.clone(), 0, single.clone());
            let pair = crate::MethodHandle::from_signature(table.clone(), 1, multi.clone());
            let errors = [
                single.build(0).call_dynamic_single(raw, &[]).unwrap_err(),
                multi.build(1).call_dynamic(raw, &[]).unwrap_err(),
                expect_windows_error(handle.invoke_single(raw, &[]).unwrap_err()),
                expect_windows_error(pair.invoke(raw, &[]).unwrap_err()),
            ];
            assert_eq!(host.calls.load(Ordering::Relaxed), 0);
            for error in errors {
                assert_eq!(error.code().0 as u32, 0x80070057);
            }
        }
    }

    #[test]
    fn winrt_failure_preserves_restricted_error_before_release() {
        use std::ffi::c_void;
        use windows_core::{Error, HRESULT};
        unsafe extern "system" fn fail(
            this: *mut c_void,
            out: *mut *mut c_void,
            count: *mut u32,
        ) -> HRESULT {
            unsafe {
                *out = (*this.cast::<FailureGetterObject>()).output;
                *count = 0;
            }
            Error::new(HRESULT(0x80004005u32 as i32), "original WinRT failure").into()
        }
        crate::test_apartment::initialize_mta();
        let vtable = [
            tracked_query_interface as *mut c_void,
            tracked_add_ref as *mut c_void,
            tracked_release_clearing_error as *mut c_void,
        ];
        let mut output = TrackedUnknown {
            vtable: vtable.as_ptr(),
            refs: AtomicU32::new(1),
        };
        let methods = [fail as *mut c_void];
        let mut host = FailureGetterObject {
            vtable: methods.as_ptr(),
            output: std::ptr::from_mut(&mut output).cast(),
        };
        let table = MetadataTable::new();
        let method = AbiMethodSignature::new(&table)
            .add_out_type(ParameterType::winrt(table.object()))
            .add_out_type(ParameterType::winrt(table.u32_type()))
            .build(0);
        let error = method
            .call_dynamic(std::ptr::from_mut(&mut host).cast(), &[])
            .unwrap_err();
        assert_eq!(output.refs.into_inner(), 0);
        assert!(
            error.message().contains("original WinRT failure"),
            "{error:?}"
        );
    }

    #[test]
    fn winrt_single_and_object_getters_preserve_call_and_async_errors() {
        use std::ffi::c_void;
        use windows_core::{Error, HRESULT};
        unsafe extern "system" fn write(this: *mut c_void, out: *mut *mut c_void) -> HRESULT {
            unsafe { *out = (*this.cast::<FailureGetterObject>()).output };
            HRESULT(0)
        }
        unsafe extern "system" fn fail(this: *mut c_void, out: *mut *mut c_void) -> HRESULT {
            let _ = unsafe { write(this, out) };
            Error::new(HRESULT(0x80004005u32 as i32), "WinRT getter failure").into()
        }
        crate::test_apartment::initialize_mta();
        let table = MetadataTable::new();
        let vtable = [
            tracked_query_interface as *mut c_void,
            tracked_add_ref as *mut c_void,
            tracked_release_clearing_error as *mut c_void,
        ];
        let methods = [fail as *mut c_void, write as *mut c_void];
        let generic = table.generic(crate::metadata_table::IASYNC_OPERATION, 1);
        for (slot, typ, expected) in [
            (0, table.object(), 0x80004005u32),
            (1, table.async_action(), 0x80004002),
            (
                1,
                table.parameterized(&generic, &[table.i32_type()]),
                0x80004002,
            ),
            (
                1,
                table.parameterized(&generic, &[table.array(&table.i32_type())]),
                0x80070057,
            ),
        ] {
            let signature = crate::MethodSignature::new(&table).add_out(typ);
            let handle =
                crate::MethodHandle::from_signature(table.clone(), slot, signature.clone());
            let method = signature.build(slot);
            let check = |invoke: &dyn Fn(*mut c_void) -> Error| {
                let mut output = TrackedUnknown {
                    vtable: vtable.as_ptr(),
                    refs: AtomicU32::new(1),
                };
                let mut host = FailureGetterObject {
                    vtable: methods.as_ptr(),
                    output: std::ptr::from_mut(&mut output).cast(),
                };
                let error = invoke(std::ptr::from_mut(&mut host).cast());
                assert_eq!(output.refs.into_inner(), 0);
                assert_eq!(error.code().0 as u32, expected);
                if slot == 0 {
                    assert!(
                        error.message().contains("WinRT getter failure"),
                        "{error:?}"
                    );
                }
            };
            check(&|raw| expect_windows_error(handle.invoke_single(raw, &[]).unwrap_err()));
            check(&|raw| expect_windows_error(handle.call_getter_object(raw).unwrap_err()));
            check(&|raw| method.call_dynamic_single(raw, &[]).unwrap_err());
            check(&|raw| method.call_getter_object(raw).unwrap_err());
        }
    }

    #[test]
    fn rejects_wrong_native_pointer_value_before_native_call() {
        let table = MetadataTable::new();
        let method = AbiMethodSignature::new(&table)
            .add_in_type(ParameterType::pointer())
            .build(0);
        let vtable = Box::new([record_i32 as *mut std::ffi::c_void]);
        let mut object = FakeComObject {
            vtable: vtable.as_ptr(),
            calls: AtomicU32::new(0),
        };

        let error = method
            .call_dynamic(
                (&mut object as *mut FakeComObject).cast(),
                &[WinRTValue::I32(42)],
            )
            .unwrap_err();

        assert_eq!(error.code().0, 0x80070057u32 as i32);
        assert!(error.message().contains("native pointer"));
        assert_eq!(object.calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn rejects_wrong_in_out_scalar_width_before_native_call() {
        let table = MetadataTable::new();
        let method = AbiMethodSignature::new(&table)
            .add_in_out_type(ParameterType::winrt(table.u64_type()))
            .build(0);
        let vtable = Box::new([increment_struct_first_field as *mut std::ffi::c_void]);
        let mut object = FakeComObject {
            vtable: vtable.as_ptr(),
            calls: AtomicU32::new(0),
        };

        let error = method
            .call_dynamic(
                (&mut object as *mut FakeComObject).cast(),
                &[WinRTValue::I32(42)],
            )
            .unwrap_err();

        assert_eq!(error.code().0, 0x80070057u32 as i32);
        assert!(error.message().contains("Argument type mismatch"));
        assert_eq!(object.calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn coerces_established_winrt_i32_narrow_integer_projections() {
        let table = MetadataTable::new();

        assert!(matches!(
            coerce_scalar_input(&table.i8_type(), &WinRTValue::I32(-128)).unwrap(),
            Some(WinRTValue::I8(-128))
        ));
        assert!(matches!(
            coerce_scalar_input(&table.u8_type(), &WinRTValue::I32(255)).unwrap(),
            Some(WinRTValue::U8(255))
        ));
        assert!(matches!(
            coerce_scalar_input(&table.char16_type(), &WinRTValue::I32(0xffff)).unwrap(),
            Some(WinRTValue::U16(0xffff))
        ));
        assert!(coerce_scalar_input(&table.i8_type(), &WinRTValue::I32(128)).is_err());
        assert!(coerce_scalar_input(&table.u8_type(), &WinRTValue::I32(-1)).is_err());
        assert!(coerce_scalar_input(&table.char16_type(), &WinRTValue::I32(0x1_0000)).is_err());
    }

    #[test]
    fn coerces_object_inputs_to_the_expected_interface() -> windows_core::Result<()> {
        let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
        let uri = Uri::CreateUri(h!("https://example.com"))?;
        let default_interface: IUriRuntimeClass = uri.cast()?;
        let expected_interface: IStringable = uri.cast()?;
        assert_ne!(
            default_interface.as_raw(),
            expected_interface.as_raw(),
            "test requires distinct default and requested interface pointers"
        );

        let table = MetadataTable::new();
        let expected_type = table.interface(IStringable::IID);
        let value = WinRTValue::object(default_interface.cast()?);
        let coerced = coerce_input_object(&expected_type, &value)?
            .expect("interface parameters must be coerced");
        assert_eq!(
            coerced.as_object().unwrap().as_raw(),
            expected_interface.as_raw()
        );

        let inspectable: IInspectable = uri.cast()?;
        let coerced_object = coerce_input_object(&table.object(), &value)?
            .expect("Object parameters must be coerced to IInspectable");
        assert_eq!(
            coerced_object.as_object().unwrap().as_raw(),
            inspectable.as_raw()
        );
        Ok(())
    }

    #[test]
    fn raw_pointer_is_rejected_for_winrt_object_params() {
        let table = MetadataTable::new();
        let bogus = WinRTValue::RawPtr(0xDEADBEEF as *mut std::ffi::c_void);

        let object_ty = table.object();
        let object_err = coerce_input_object(&object_ty, &bogus)
            .expect_err("RawPtr into Object must be rejected");
        assert_eq!(object_err.code().0, 0x80070057u32 as i32);

        let iface_ty = table.interface(IStringable::IID);
        let err = coerce_input_object(&iface_ty, &bogus)
            .expect_err("RawPtr into a typed interface must be rejected");
        assert_eq!(
            err.code().0,
            0x80070057u32 as i32,
            "typed-interface RawPtr rejection must use E_INVALIDARG (got {:?})",
            err
        );
        let msg = err.message();
        assert!(
            msg.contains("raw pointer") && msg.contains("typed"),
            "rejection error must explain the constraint, got: {}",
            msg
        );

        let null_object = WinRTValue::Null;
        assert!(
            coerce_input_object(&object_ty, &null_object)
                .expect("null into TypeKind::Object must be allowed")
                .is_none(),
        );
        assert!(
            coerce_input_object(&iface_ty, &null_object)
                .expect("null into typed interface must be allowed")
                .is_none(),
        );
    }

    #[test]
    fn struct_in_out_rejects_different_sized_type_before_native_call() {
        let table = MetadataTable::new();
        let expected =
            table.struct_type("Test.ExpectedLarge", &[table.i64_type(), table.i64_type()]);
        let actual = table.struct_type("Test.ActualSmall", &[table.i32_type()]);
        let (method, mut object, _vtable) = struct_in_out_method(&table, expected);

        let error = method
            .call_dynamic(
                (&mut object as *mut FakeComObject).cast(),
                &[WinRTValue::Struct(actual.default_value())],
            )
            .expect_err("different-sized struct must be rejected");

        assert_eq!(error.code().0, 0x80070057u32 as i32);
        assert!(error.message().contains("Struct type mismatch"));
        assert_eq!(object.calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn struct_in_out_rejects_same_sized_different_type() {
        let table = MetadataTable::new();
        let expected = table.struct_type("Test.ExpectedI64", &[table.i64_type()]);
        let actual = table.struct_type("Test.ActualF64", &[table.f64_type()]);
        assert_eq!(expected.layout(), actual.layout());
        let (method, mut object, _vtable) = struct_in_out_method(&table, expected);

        let error = method
            .call_dynamic(
                (&mut object as *mut FakeComObject).cast(),
                &[WinRTValue::Struct(actual.default_value())],
            )
            .expect_err("same-sized different struct must be rejected");

        assert_eq!(error.code().0, 0x80070057u32 as i32);
        assert!(error.message().contains("Struct type mismatch"));
        assert_eq!(object.calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn struct_in_out_accepts_exact_type_and_returns_updated_value() -> windows_core::Result<()> {
        let table = MetadataTable::new();
        let expected = table.struct_type("Test.Counter", &[table.i32_type()]);
        let mut actual = expected.default_value();
        actual.set_field(0, 41i32);
        let (method, mut object, _vtable) = struct_in_out_method(&table, expected);

        let result = method.call_dynamic(
            (&mut object as *mut FakeComObject).cast(),
            &[WinRTValue::Struct(actual)],
        )?;
        let WinRTValue::Struct(value) = &result[0] else {
            panic!("expected struct result");
        };

        assert_eq!(value.get_field::<i32>(0), 42);
        assert_eq!(object.calls.load(Ordering::Relaxed), 1);
        Ok(())
    }

    #[test]
    fn struct_array_rejects_different_element_type() {
        let table = MetadataTable::new();
        let expected_element = table.struct_type(
            "Test.ExpectedArrayElement",
            &[table.i64_type(), table.i64_type()],
        );
        let actual_element = table.struct_type("Test.ActualArrayElement", &[table.i32_type()]);
        let expected_array = table.array(&expected_element);
        let value = WinRTValue::Array(crate::array::ArrayData::from_values(
            actual_element.clone(),
            &[WinRTValue::Struct(actual_element.default_value())],
        ));

        let error = coerce_input_array(&expected_array, &value)
            .expect_err("different struct array element type must be rejected");

        assert_eq!(error.code().0, 0x80070057u32 as i32);
        assert!(error.message().contains("Array element type mismatch"));
    }

    #[test]
    fn struct_array_rejects_value_that_lies_about_declared_element_type() {
        let table = MetadataTable::new();
        let expected_element = table.struct_type(
            "Test.ExpectedDeclaredElement",
            &[table.i64_type(), table.i64_type()],
        );
        let actual_element = table.struct_type("Test.ActualStoredElement", &[table.i32_type()]);
        let expected_array = table.array(&expected_element);
        let value = WinRTValue::Array(crate::array::ArrayData::from_values(
            expected_element.clone(),
            &[WinRTValue::Struct(actual_element.default_value())],
        ));

        let error = coerce_input_array(&expected_array, &value)
            .expect_err("mismatched stored struct value must be rejected");

        assert_eq!(error.code().0, 0x80070057u32 as i32);
        assert!(error.message().contains("Array element 0"));
        assert!(error.message().contains("Struct type mismatch"));
    }

    #[test]
    fn struct_array_accepts_exact_element_type() -> windows_core::Result<()> {
        let table = MetadataTable::new();
        let element = table.struct_type("Test.ValidArrayElement", &[table.i32_type()]);
        let expected_array = table.array(&element);
        let value = WinRTValue::Array(crate::array::ArrayData::from_values(
            element.clone(),
            &[WinRTValue::Struct(element.default_value())],
        ));

        assert!(coerce_input_array(&expected_array, &value)?.is_none());
        Ok(())
    }

    #[test]
    fn primitive_array_accepts_equivalent_type_from_another_table() -> windows_core::Result<()> {
        let signature_table = MetadataTable::new();
        let value_table = MetadataTable::new();
        let expected_array = signature_table.array(&signature_table.i32_type());
        let value = WinRTValue::Array(crate::array::ArrayData::from_values(
            value_table.i32_type(),
            &[WinRTValue::I32(42)],
        ));

        assert!(coerce_input_array(&expected_array, &value)?.is_none());
        Ok(())
    }

    #[test]
    fn char16_array_accepts_u16_projection() -> windows_core::Result<()> {
        let table = MetadataTable::new();
        let expected_array = table.array(&table.char16_type());
        let value = WinRTValue::Array(crate::array::ArrayData::from_values(
            table.u16_type(),
            &[WinRTValue::U16('x' as u16)],
        ));

        assert!(coerce_input_array(&expected_array, &value)?.is_none());
        Ok(())
    }

    #[test]
    fn enum_array_accepts_i32_projection() -> windows_core::Result<()> {
        let table = MetadataTable::new();
        let enum_type = table.enum_type("Test.ProjectedEnum", vec![("Value".to_string(), 7)]);
        let expected_array = table.array(&enum_type);
        let value = WinRTValue::Array(crate::array::ArrayData::from_values(
            table.i32_type(),
            &[WinRTValue::I32(7)],
        ));

        assert!(coerce_input_array(&expected_array, &value)?.is_none());
        Ok(())
    }

    #[test]
    fn enum_array_rejects_a_different_named_enum() {
        let table = MetadataTable::new();
        let expected = table.enum_type("Test.ExpectedEnum", Vec::new());
        let actual = table.enum_type("Test.ActualEnum", Vec::new());
        let expected_array = table.array(&expected);
        let value = WinRTValue::Array(crate::array::ArrayData::from_values(
            actual.clone(),
            &[WinRTValue::Enum {
                value: 0,
                type_handle: actual,
            }],
        ));

        let error = coerce_input_array(&expected_array, &value)
            .expect_err("different named enum array must be rejected");

        assert_eq!(error.code().0, 0x80070057u32 as i32);
        assert!(error.message().contains("Array element type mismatch"));
    }

    #[test]
    fn struct_array_rejects_equivalent_layout_from_another_table() {
        let signature_table = MetadataTable::new();
        let value_table = MetadataTable::new();
        let expected_element =
            signature_table.struct_type("Test.CrossTable", &[signature_table.i32_type()]);
        let actual_element = value_table.struct_type("Test.CrossTable", &[value_table.i32_type()]);
        assert_eq!(
            expected_element.signature_string(),
            actual_element.signature_string()
        );
        assert_eq!(expected_element.layout(), actual_element.layout());
        let expected_array = signature_table.array(&expected_element);
        let value = WinRTValue::Array(crate::array::ArrayData::from_values(
            actual_element.clone(),
            &[WinRTValue::Struct(actual_element.default_value())],
        ));

        let error = coerce_input_array(&expected_array, &value)
            .expect_err("struct identity from another table must be rejected");

        assert_eq!(error.code().0, 0x80070057u32 as i32);
        assert!(error.message().contains("Array element type mismatch"));
    }

    #[test]
    fn coerces_object_array_elements_to_the_expected_interface() -> windows_core::Result<()> {
        let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
        let uri = Uri::CreateUri(h!("https://example.com"))?;
        let default_interface: IUriRuntimeClass = uri.cast()?;
        let expected_interface: IStringable = uri.cast()?;

        let table = MetadataTable::new();
        let element_type = table.interface(IStringable::IID);
        let array_type = table.array(&element_type);
        let value = WinRTValue::Array(crate::array::ArrayData::from_values(
            element_type,
            &[WinRTValue::object(default_interface.cast()?)],
        ));
        let coerced = coerce_input_array(&array_type, &value)?
            .expect("object array elements must be coerced");
        assert_eq!(
            coerced
                .as_array()
                .unwrap()
                .get(0)
                .as_object()
                .unwrap()
                .as_raw(),
            expected_interface.as_raw()
        );
        Ok(())
    }

    #[test]
    fn all_new_fast_getters_setters_and_invoke_single_roundtrip_and_reject_bad_shapes()
    -> windows_core::Result<()> {
        use std::cell::Cell;
        use std::ffi::c_void;
        use windows_core::HRESULT;

        #[repr(C)]
        struct FastAccessorTarget {
            vtable: *const [*mut c_void; 19],
            calls: AtomicU32,
            u32_val: Cell<u32>,
            i64_val: Cell<i64>,
            u64_val: Cell<u64>,
            f32_val: Cell<f32>,
            f64_val: Cell<f64>,
            obj_ptr: Cell<*mut c_void>,
        }

        unsafe extern "system" fn get_u32(this: *mut c_void, out: *mut u32) -> HRESULT {
            let t = unsafe { &*(this.cast::<FastAccessorTarget>()) };
            t.calls.fetch_add(1, Ordering::Relaxed);
            unsafe { *out = t.u32_val.get() };
            HRESULT(0)
        }
        unsafe extern "system" fn get_i64(this: *mut c_void, out: *mut i64) -> HRESULT {
            let t = unsafe { &*(this.cast::<FastAccessorTarget>()) };
            t.calls.fetch_add(1, Ordering::Relaxed);
            unsafe { *out = t.i64_val.get() };
            HRESULT(0)
        }
        unsafe extern "system" fn get_u64(this: *mut c_void, out: *mut u64) -> HRESULT {
            let t = unsafe { &*(this.cast::<FastAccessorTarget>()) };
            t.calls.fetch_add(1, Ordering::Relaxed);
            unsafe { *out = t.u64_val.get() };
            HRESULT(0)
        }
        unsafe extern "system" fn get_f32(this: *mut c_void, out: *mut f32) -> HRESULT {
            let t = unsafe { &*(this.cast::<FastAccessorTarget>()) };
            t.calls.fetch_add(1, Ordering::Relaxed);
            unsafe { *out = t.f32_val.get() };
            HRESULT(0)
        }
        unsafe extern "system" fn get_f64(this: *mut c_void, out: *mut f64) -> HRESULT {
            let t = unsafe { &*(this.cast::<FastAccessorTarget>()) };
            t.calls.fetch_add(1, Ordering::Relaxed);
            unsafe { *out = t.f64_val.get() };
            HRESULT(0)
        }
        unsafe extern "system" fn set_i64(this: *mut c_void, value: i64) -> HRESULT {
            let t = unsafe { &*(this.cast::<FastAccessorTarget>()) };
            t.calls.fetch_add(1, Ordering::Relaxed);
            t.i64_val.set(value);
            HRESULT(0)
        }
        unsafe extern "system" fn set_u64(this: *mut c_void, value: u64) -> HRESULT {
            let t = unsafe { &*(this.cast::<FastAccessorTarget>()) };
            t.calls.fetch_add(1, Ordering::Relaxed);
            t.u64_val.set(value);
            HRESULT(0)
        }
        unsafe extern "system" fn set_obj(this: *mut c_void, value: *mut c_void) -> HRESULT {
            let t = unsafe { &*(this.cast::<FastAccessorTarget>()) };
            t.calls.fetch_add(1, Ordering::Relaxed);
            t.obj_ptr.set(value);
            HRESULT(0)
        }
        unsafe extern "system" fn noop_0_0(this: *mut c_void) -> HRESULT {
            let t = unsafe { &*(this.cast::<FastAccessorTarget>()) };
            t.calls.fetch_add(1, Ordering::Relaxed);
            HRESULT(0)
        }
        unsafe extern "system" fn add_one_i32(this: *mut c_void, x: i32, out: *mut i32) -> HRESULT {
            let t = unsafe { &*(this.cast::<FastAccessorTarget>()) };
            t.calls.fetch_add(1, Ordering::Relaxed);
            unsafe { *out = x + 1 };
            HRESULT(0)
        }
        unsafe extern "system" fn two_outs(
            this: *mut c_void,
            out1: *mut i32,
            out2: *mut u32,
        ) -> HRESULT {
            let t = unsafe { &*(this.cast::<FastAccessorTarget>()) };
            t.calls.fetch_add(1, Ordering::Relaxed);
            unsafe {
                *out1 = 11;
                *out2 = 22;
            }
            HRESULT(0)
        }

        let vtable: [*mut c_void; 19] = [
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            get_u32 as *mut c_void,     // 6
            get_i64 as *mut c_void,     // 7
            get_u64 as *mut c_void,     // 8
            get_f32 as *mut c_void,     // 9
            get_f64 as *mut c_void,     // 10
            set_i64 as *mut c_void,     // 11
            set_u64 as *mut c_void,     // 12
            set_obj as *mut c_void,     // 13 (IStringable)
            set_obj as *mut c_void,     // 14 (Object / IInspectable)
            noop_0_0 as *mut c_void,    // 15 (0-in 0-out)
            add_one_i32 as *mut c_void, // 16 (1-in 1-out)
            two_outs as *mut c_void,    // 17 (0-in 2-out)
            get_u32 as *mut c_void,     // 18 (U32-backed Enum getter)
        ];
        let mut target = FastAccessorTarget {
            vtable: &vtable,
            calls: AtomicU32::new(0),
            u32_val: Cell::new(0xCAFE_BABEu32),
            i64_val: Cell::new(-123_456_789_012_345i64),
            u64_val: Cell::new(0xFEDC_BA98_7654_3210u64),
            f32_val: Cell::new(-123.5f32),
            f64_val: Cell::new(std::f64::consts::PI),
            obj_ptr: Cell::new(std::ptr::null_mut()),
        };
        let raw = (&mut target as *mut FastAccessorTarget).cast::<c_void>();

        let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
        let uri = Uri::CreateUri(h!("https://example.com/fast"))?;
        let uri_default: IUriRuntimeClass = uri.cast()?;
        let uri_stringable: IStringable = uri.cast()?;
        let uri_inspectable: IInspectable = uri.cast()?;
        assert_ne!(uri_default.as_raw(), uri_stringable.as_raw());

        let table = MetadataTable::new();
        let u32_enum = table
            .enum_type_with_underlying("Test.FastU32Flags", vec![("Max".into(), -1)], TypeKind::U32)
            .unwrap();
        let test_iid = GUID::from_u128(0x7777_8888_9999_aaaa_bbbb_cccc_dddd_eeee);
        let iface = table
            .register_interface("IFastAccessors", test_iid)
            .add_method(
                "GetU32",
                crate::MethodSignature::new(&table).add_out(table.u32_type()),
            )
            .add_method(
                "GetI64",
                crate::MethodSignature::new(&table).add_out(table.i64_type()),
            )
            .add_method(
                "GetU64",
                crate::MethodSignature::new(&table).add_out(table.u64_type()),
            )
            .add_method(
                "GetF32",
                crate::MethodSignature::new(&table).add_out(table.f32_type()),
            )
            .add_method(
                "GetF64",
                crate::MethodSignature::new(&table).add_out(table.f64_type()),
            )
            .add_method(
                "SetI64",
                crate::MethodSignature::new(&table).add_in(table.i64_type()),
            )
            .add_method(
                "SetU64",
                crate::MethodSignature::new(&table).add_in(table.u64_type()),
            )
            .add_method(
                "SetStringable",
                crate::MethodSignature::new(&table).add_in(table.interface(IStringable::IID)),
            )
            .add_method(
                "SetObject",
                crate::MethodSignature::new(&table).add_in(table.object()),
            )
            .add_method("Noop", crate::MethodSignature::new(&table))
            .add_method(
                "AddOne",
                crate::MethodSignature::new(&table)
                    .add_in(table.i32_type())
                    .add_out(table.i32_type()),
            )
            .add_method(
                "TwoOuts",
                crate::MethodSignature::new(&table)
                    .add_out(table.i32_type())
                    .add_out(table.u32_type()),
            )
            .add_method(
                "GetU32Enum",
                crate::MethodSignature::new(&table).add_out(u32_enum.clone()),
            );

        // Positive getter tests via MethodHandle (PreparedMethod).
        let h_u32 = iface.method(6).unwrap();
        let h_i64 = iface.method(7).unwrap();
        let h_u64 = iface.method(8).unwrap();
        let h_f32 = iface.method(9).unwrap();
        let h_f64 = iface.method(10).unwrap();
        let h_set_i64 = iface.method(11).unwrap();
        let h_set_u64 = iface.method(12).unwrap();
        let h_set_str = iface.method(13).unwrap();
        let h_set_obj = iface.method(14).unwrap();
        let h_noop = iface.method(15).unwrap();
        let h_add_one = iface.method(16).unwrap();
        let h_two_outs = iface.method(17).unwrap();
        let h_enum_u32 = iface.method(18).unwrap();

        assert_eq!(h_u32.call_getter_u32(raw).unwrap(), 0xCAFE_BABEu32);
        assert_eq!(h_i64.call_getter_i64(raw).unwrap(), -123_456_789_012_345i64);
        assert_eq!(
            h_u64.call_getter_u64(raw).unwrap(),
            0xFEDC_BA98_7654_3210u64
        );
        assert_eq!(h_f32.call_getter_f32(raw).unwrap(), -123.5f32);
        assert_eq!(h_f64.call_getter_f64(raw).unwrap(), std::f64::consts::PI);
        assert_eq!(h_enum_u32.call_getter_u32(raw).unwrap(), 0xCAFE_BABEu32);

        // Positive setter tests via MethodHandle.
        h_set_i64.call_setter_i64(raw, i64::MIN).unwrap();
        assert_eq!(h_i64.call_getter_i64(raw).unwrap(), i64::MIN);
        h_set_u64.call_setter_u64(raw, u64::MAX).unwrap();
        assert_eq!(h_u64.call_getter_u64(raw).unwrap(), u64::MAX);

        // Object setter coerces to expected interface IID, handles Null, and rejects RawPtr/scalars.
        let uri_val = WinRTValue::object(uri_default.cast()?);
        h_set_str.call_setter_object(raw, &uri_val).unwrap();
        assert_eq!(target.obj_ptr.get(), uri_stringable.as_raw());
        h_set_obj.call_setter_object(raw, &uri_val).unwrap();
        assert_eq!(target.obj_ptr.get(), uri_inspectable.as_raw());
        h_set_str
            .call_setter_object(raw, &WinRTValue::Null)
            .unwrap();
        assert!(target.obj_ptr.get().is_null());

        let calls_before_reject = target.calls.load(Ordering::Relaxed);
        assert!(
            h_set_str
                .call_setter_object(raw, &WinRTValue::RawPtr(0xDEADBEEF as *mut c_void))
                .is_err()
        );
        assert!(
            h_set_str
                .call_setter_object(raw, &WinRTValue::I32(1))
                .is_err()
        );

        // Negative shape rejections across all new getters/setters (zero native calls!).
        assert!(h_i64.call_getter_u32(raw).is_err());
        assert!(h_u64.call_getter_i64(raw).is_err());
        assert!(h_i64.call_getter_u64(raw).is_err());
        assert!(h_f64.call_getter_f32(raw).is_err());
        assert!(h_f32.call_getter_f64(raw).is_err());
        assert!(h_set_i64.call_getter_i64(raw).is_err());
        assert!(h_two_outs.call_getter_u32(raw).is_err());
        assert!(h_enum_u32.call_getter_i32(raw).is_err());

        assert!(h_set_u64.call_setter_i64(raw, 1).is_err());
        assert!(h_set_i64.call_setter_u64(raw, 1).is_err());
        assert!(h_i64.call_setter_i64(raw, 1).is_err());
        assert!(h_u64.call_setter_u64(raw, 1).is_err());
        assert!(h_noop.call_setter_i64(raw, 1).is_err());
        assert!(h_add_one.call_setter_i64(raw, 1).is_err());
        assert!(
            h_set_i64
                .call_setter_object(raw, &WinRTValue::Null)
                .is_err()
        );
        assert!(h_u32.call_setter_object(raw, &WinRTValue::Null).is_err());
        assert_eq!(target.calls.load(Ordering::Relaxed), calls_before_reject);

        // Positive + negative invoke_single tests on MethodHandle.
        assert!(h_noop.invoke_single(raw, &[]).unwrap().is_none());
        assert!(matches!(
            h_u32.invoke_single(raw, &[]).unwrap(),
            Some(WinRTValue::U32(0xCAFE_BABE))
        ));
        assert!(matches!(
            h_f64.invoke_single(raw, &[]).unwrap(),
            Some(WinRTValue::F64(v)) if (v - std::f64::consts::PI).abs() < 1e-12
        ));
        assert!(
            h_set_i64
                .invoke_single(raw, &[WinRTValue::I64(99)])
                .unwrap()
                .is_none()
        );
        assert_eq!(target.i64_val.get(), 99);
        assert!(matches!(
            h_add_one
                .invoke_single(raw, &[WinRTValue::I32(41)])
                .unwrap(),
            Some(WinRTValue::I32(42))
        ));

        // invoke_single must reject multi-output methods BEFORE invoking vtable.
        let calls_before_multi = target.calls.load(Ordering::Relaxed);
        assert!(h_two_outs.invoke_single(raw, &[]).is_err());
        assert!(h_u32.invoke_single(raw, &[WinRTValue::I32(1)]).is_err());
        assert_eq!(target.calls.load(Ordering::Relaxed), calls_before_multi);

        // Multi-output invoke() still returns both values unchanged.
        let both = h_two_outs.invoke(raw, &[]).unwrap();
        assert!(matches!(
            both.as_slice(),
            [WinRTValue::I32(11), WinRTValue::U32(22)]
        ));

        // Parity check on standalone signature::Method (native_call::Method).
        let standalone_u64 = crate::MethodSignature::new(&table)
            .add_out(table.u64_type())
            .build(8);
        assert_eq!(standalone_u64.call_getter_u64(raw)?, u64::MAX);
        assert!(matches!(
            standalone_u64.call_dynamic_single(raw, &[])?,
            Some(WinRTValue::U64(u64::MAX))
        ));
        let standalone_two = crate::MethodSignature::new(&table)
            .add_out(table.i32_type())
            .add_out(table.u32_type())
            .build(17);
        assert!(standalone_two.call_dynamic_single(raw, &[]).is_err());
        let standalone_set_str = crate::MethodSignature::new(&table)
            .add_in(table.interface(IStringable::IID))
            .build(13);
        target.obj_ptr.set(std::ptr::null_mut());
        standalone_set_str.call_setter_object(raw, &uri_val)?;
        assert_eq!(target.obj_ptr.get(), uri_stringable.as_raw());

        Ok(())
    }

    #[test]
    fn struct_in_out_works_for_both_inline_and_heap_structs() -> windows_core::Result<()> {
        let table = MetadataTable::new();

        // 24B inline struct (<= 32B)
        let inline_ty = table.struct_type(
            "Test.InlineInOut",
            &[
                table.i32_type(),
                table.i32_type(),
                table.f64_type(),
                table.f64_type(),
            ],
        );
        let mut inline_val = inline_ty.default_value();
        assert!(inline_val.is_inline());
        inline_val.set_field(0, 100i32);
        inline_val.set_field(2, 3.5f64);
        let (inline_method, mut inline_obj, _vt1) = struct_in_out_method(&table, inline_ty);
        let inline_res = inline_method.call_dynamic(
            (&mut inline_obj as *mut FakeComObject).cast(),
            &[WinRTValue::Struct(inline_val)],
        )?;
        let out_inline = inline_res[0].as_struct().unwrap();
        assert!(
            out_inline.is_inline(),
            "returned <= 32B struct must stay inline without heap bridging"
        );
        assert_eq!(out_inline.get_field::<i32>(0), 101);
        assert_eq!(out_inline.get_field::<f64>(2), 3.5f64);
        assert!(out_inline.clone().is_inline());

        // 40B heap struct (> 32B)
        let heap_ty = table.struct_type(
            "Test.HeapInOut",
            &[
                table.i32_type(),
                table.i32_type(),
                table.f64_type(),
                table.f64_type(),
                table.f64_type(),
                table.f64_type(),
            ],
        );
        let mut heap_val = heap_ty.default_value();
        assert!(!heap_val.is_inline());
        heap_val.set_field(0, 200i32);
        heap_val.set_field(5, -7.5f64);
        let (heap_method, mut heap_obj, _vt2) = struct_in_out_method(&table, heap_ty);
        let heap_res = heap_method.call_dynamic(
            (&mut heap_obj as *mut FakeComObject).cast(),
            &[WinRTValue::Struct(heap_val)],
        )?;
        let out_heap = heap_res[0].as_struct().unwrap();
        assert_eq!(out_heap.get_field::<i32>(0), 201);
        assert_eq!(out_heap.get_field::<f64>(5), -7.5f64);
        assert!(!out_heap.clone().is_inline());
        Ok(())
    }

    #[test]
    fn call_strategy_classification_covers_hstring_multi_arg_and_com_direct_paths() {
        let table = MetadataTable::new();

        // WinRT HSTRING 1-in and 2-in methods must use Direct1In*/Direct2In* instead of Libffi.
        let create_uri = AbiMethodSignature::new(&table)
            .add_in_type(ParameterType::winrt(table.hstring()))
            .add_out_type(ParameterType::winrt(table.object()))
            .build(6);
        assert!(matches!(create_uri.strategy.0, CallStrategy::Direct1In1Out));

        let create_string = AbiMethodSignature::new(&table)
            .add_in_type(ParameterType::winrt(table.hstring()))
            .add_out_type(ParameterType::winrt(table.object()))
            .build_prepared(18);
        assert!(matches!(
            create_string.strategy.0,
            CallStrategy::Direct1In1Out
        ));

        let put_text = AbiMethodSignature::new(&table)
            .add_in_type(ParameterType::winrt(table.hstring()))
            .build_prepared(7);
        assert!(matches!(put_text.strategy.0, CallStrategy::Direct1In0Out));

        let create_with_relative = AbiMethodSignature::new(&table)
            .add_in_type(ParameterType::winrt(table.hstring()))
            .add_in_type(ParameterType::winrt(table.hstring()))
            .add_out_type(ParameterType::winrt(table.object()))
            .build_prepared(7);
        assert!(matches!(
            create_with_relative.strategy.0,
            CallStrategy::Direct2In1Out
        ));

        let set_at = AbiMethodSignature::new(&table)
            .add_in_type(ParameterType::winrt(table.u32_type()))
            .add_in_type(ParameterType::winrt(table.f64_type()))
            .build_prepared(8);
        assert!(matches!(set_at.strategy.0, CallStrategy::Direct2In0Out));

        let three_in_zero_out = AbiMethodSignature::new(&table)
            .add_in_type(ParameterType::winrt(table.hstring()))
            .add_in_type(ParameterType::winrt(table.i32_type()))
            .add_in_type(ParameterType::winrt(table.f64_type()))
            .build_prepared(9);
        assert!(matches!(
            three_in_zero_out.strategy.0,
            CallStrategy::Direct3In0Out
        ));

        let three_in_one_out = AbiMethodSignature::new(&table)
            .add_in_type(ParameterType::winrt(table.u32_type()))
            .add_in_type(ParameterType::winrt(table.f32_type()))
            .add_in_type(ParameterType::winrt(table.object()))
            .add_out_type(ParameterType::winrt(table.bool_type()))
            .build_prepared(10);
        assert!(matches!(
            three_in_one_out.strategy.0,
            CallStrategy::Direct3In1Out
        ));

        // 1-in HSTRING + FillArray uses Direct1InFillArray.
        let hstring_fill = AbiMethodSignature::new(&table)
            .add_in_type(ParameterType::winrt(table.hstring()))
            .add_out_fill_type(ParameterType::winrt(table.array(&table.u8_type())))
            .build(6);
        assert!(matches!(
            hstring_fill.strategy.0,
            CallStrategy::Direct1InFillArray
        ));

        // Classic COM SemanticHResult / PreservedHResult / Void / scalar Value use Direct*.
        let com_semantic = lower_completed_method(
            &table,
            3,
            vec![
                (
                    ParamKind::In,
                    ParameterType::winrt(table.u32_type()),
                    OutputCleanup::None,
                ),
                (
                    ParamKind::Out,
                    ParameterType::winrt(table.object()),
                    OutputCleanup::ComRelease,
                ),
            ],
            MethodReturn::SemanticHResult,
            None,
        );
        assert!(matches!(
            com_semantic.strategy.0,
            CallStrategy::Direct1In1Out
        ));

        let com_preserved = lower_completed_method(
            &table,
            3,
            vec![
                (
                    ParamKind::In,
                    ParameterType::winrt(table.u32_type()),
                    OutputCleanup::None,
                ),
                (ParamKind::In, ParameterType::pointer(), OutputCleanup::None),
                (
                    ParamKind::Out,
                    ParameterType::winrt(table.u32_type()),
                    OutputCleanup::None,
                ),
            ],
            MethodReturn::PreservedHResult,
            None,
        );
        assert!(matches!(
            com_preserved.strategy.0,
            CallStrategy::Direct2In1Out
        ));

        let com_void = lower_completed_method(
            &table,
            4,
            vec![
                (
                    ParamKind::In,
                    ParameterType::winrt(table.f32_type()),
                    OutputCleanup::None,
                ),
                (
                    ParamKind::In,
                    ParameterType::winrt(table.f64_type()),
                    OutputCleanup::None,
                ),
            ],
            MethodReturn::Void,
            None,
        );
        assert!(matches!(com_void.strategy.0, CallStrategy::Direct2In0Out));

        let com_scalar_val = lower_completed_method(
            &table,
            5,
            vec![
                (
                    ParamKind::In,
                    ParameterType::winrt(table.u32_type()),
                    OutputCleanup::None,
                ),
                (ParamKind::In, ParameterType::pointer(), OutputCleanup::None),
            ],
            MethodReturn::Value {
                typ: ParameterType::winrt(table.u32_type()),
                cleanup: OutputCleanup::None,
            },
            None,
        );
        assert!(matches!(
            com_scalar_val.strategy.0,
            CallStrategy::Direct2In0Out
        ));

        // Guard rails: out-before-in, 2-in with GUID, and 2-in float + scalar Value stay Libffi.
        let out_before_in = lower_completed_method(
            &table,
            3,
            vec![
                (
                    ParamKind::Out,
                    ParameterType::winrt(table.i32_type()),
                    OutputCleanup::None,
                ),
                (
                    ParamKind::In,
                    ParameterType::winrt(table.i32_type()),
                    OutputCleanup::None,
                ),
            ],
            MethodReturn::HResult,
            None,
        );
        assert!(matches!(out_before_in.strategy.0, CallStrategy::Libffi(_)));

        let two_in_guid = AbiMethodSignature::new(&table)
            .add_in_type(ParameterType::winrt(table.guid_type()))
            .add_in_type(ParameterType::winrt(table.u32_type()))
            .build(6);
        assert!(matches!(two_in_guid.strategy.0, CallStrategy::Libffi(_)));

        let two_in_float_scalar_ret = lower_completed_method(
            &table,
            3,
            vec![
                (
                    ParamKind::In,
                    ParameterType::winrt(table.f64_type()),
                    OutputCleanup::None,
                ),
                (
                    ParamKind::In,
                    ParameterType::winrt(table.u32_type()),
                    OutputCleanup::None,
                ),
            ],
            MethodReturn::Value {
                typ: ParameterType::winrt(table.f64_type()),
                cleanup: OutputCleanup::None,
            },
            None,
        );
        assert!(matches!(
            two_in_float_scalar_ret.strategy.0,
            CallStrategy::Libffi(_)
        ));
    }

    #[test]
    fn direct_multi_in_and_com_returns_preserve_abi_and_ierrorinfo_before_cleanup()
    -> windows_core::Result<()> {
        use std::ffi::c_void;
        use windows::Win32::System::Ole::ICreateErrorInfo;
        use windows_core::{HRESULT, HSTRING, PCWSTR};

        let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };

        // 1. Live WinRT Direct2In1Out with two HSTRING inputs: Uri::CreateWithRelativeUri.
        let table = MetadataTable::new();
        let factory_iid = GUID::from_u128(0x44a9796f_723e_4fdf_a218_033e75b0c084);
        let factory_iface = table
            .register_interface("IUriRuntimeClassFactory", factory_iid)
            .add_method(
                "CreateUri",
                crate::MethodSignature::new(&table)
                    .add_in(table.hstring())
                    .add_out(table.object()),
            )
            .add_method(
                "CreateWithRelativeUri",
                crate::MethodSignature::new(&table)
                    .add_in(table.hstring())
                    .add_in(table.hstring())
                    .add_out(table.object()),
            );
        let fac = crate::ro_get_activation_factory_2(h!("Windows.Foundation.Uri"))
            .unwrap()
            .cast(&factory_iid)
            .unwrap();
        let fac_raw = fac.as_object().unwrap().as_raw();
        let rel_handle = factory_iface.method(7).unwrap();
        let rel_out = rel_handle
            .invoke_single(
                fac_raw,
                &[
                    WinRTValue::HString(HSTRING::from("https://example.com/base/")),
                    WinRTValue::HString(HSTRING::from("child?k=v")),
                ],
            )
            .unwrap()
            .expect("Uri output");
        let rel_uri: Uri = rel_out.as_object().unwrap().cast()?;
        assert_eq!(rel_uri.AbsoluteUri()?, "https://example.com/base/child?k=v");

        // 2. Direct3In1Out mixing HSTRING, f32, f64 -> i32.
        unsafe extern "system" fn mix3(
            _this: *mut c_void,
            s: *mut c_void,
            a: f32,
            b: f64,
            out: *mut i32,
        ) -> HRESULT {
            let hs: &HSTRING = unsafe { &*(&s as *const *mut c_void as *const HSTRING) };
            unsafe { *out = (hs.len() as i32) * 100 + (a as i32) * 10 + (b as i32) };
            HRESULT(0)
        }
        let mix_method = AbiMethodSignature::new(&table)
            .add_in_type(ParameterType::winrt(table.hstring()))
            .add_in_type(ParameterType::winrt(table.f32_type()))
            .add_in_type(ParameterType::winrt(table.f64_type()))
            .add_out_type(ParameterType::winrt(table.i32_type()))
            .build(0);
        assert!(matches!(mix_method.strategy.0, CallStrategy::Direct3In1Out));
        let mix_vtbl = Box::new([mix3 as *mut c_void]);
        let mut mix_obj = FakeComObject {
            vtable: mix_vtbl.as_ptr(),
            calls: AtomicU32::new(0),
        };
        let mix_res = mix_method.call_dynamic_single(
            (&mut mix_obj as *mut FakeComObject).cast(),
            &[
                WinRTValue::HString(HSTRING::from("hello")),
                WinRTValue::F32(3.0),
                WinRTValue::F64(7.0),
            ],
        )?;
        assert!(matches!(mix_res, Some(WinRTValue::I32(537))));

        // 3. Classic COM SemanticHResult failure on Direct1In1Out MUST capture TLS IErrorInfo
        //    BEFORE calling Release on a failed-written COM output pointer (whose Release clears
        //    TLS IErrorInfo!).
        static ERROR_CLEARING_RELEASES: AtomicU32 = AtomicU32::new(0);
        ERROR_CLEARING_RELEASES.store(0, Ordering::SeqCst);

        unsafe extern "system" fn clearing_release(_this: *mut c_void) -> u32 {
            ERROR_CLEARING_RELEASES.fetch_add(1, Ordering::SeqCst);
            let _ = crate::com::set_error_info(None);
            0
        }
        unsafe extern "system" fn semantic_fail_with_error_info(
            this: *mut c_void,
            flag: u32,
            out: *mut *mut c_void,
        ) -> HRESULT {
            let host = unsafe { &*(this.cast::<FailureGetterObject>()) };
            if flag == 0 {
                unsafe { *out = std::ptr::null_mut() };
                return HRESULT(1); // S_FALSE
            }
            unsafe { *out = host.output };
            if let Ok(created) = crate::com::create_error_info() {
                if let Ok(creator) = created.as_object().unwrap().cast::<ICreateErrorInfo>() {
                    let src_wide: Vec<u16> = "DirectComSource\0".encode_utf16().collect();
                    let desc_wide: Vec<u16> = "direct-com-err\0".encode_utf16().collect();
                    let _ = unsafe { creator.SetSource(PCWSTR(src_wide.as_ptr())) };
                    let _ = unsafe { creator.SetDescription(PCWSTR(desc_wide.as_ptr())) };
                    let _ = crate::com::set_error_info(Some(&created));
                }
            }
            HRESULT(0x80004005u32 as i32)
        }

        let clearing_vtbl = Box::new([
            tracked_query_interface as *mut c_void,
            tracked_add_ref as *mut c_void,
            clearing_release as *mut c_void,
        ]);
        let mut clearing_out = TrackedUnknown {
            vtable: clearing_vtbl.as_ptr(),
            refs: AtomicU32::new(1),
        };
        let host_vtbl = Box::new([semantic_fail_with_error_info as *mut c_void]);
        let mut host = FailureGetterObject {
            vtable: host_vtbl.as_ptr(),
            output: (&mut clearing_out as *mut TrackedUnknown).cast(),
        };
        let com_sem = lower_completed_method(
            &table,
            0,
            vec![
                (
                    ParamKind::In,
                    ParameterType::winrt(table.u32_type()),
                    OutputCleanup::None,
                ),
                (
                    ParamKind::Out,
                    ParameterType::winrt(table.object()),
                    OutputCleanup::ComRelease,
                ),
            ],
            MethodReturn::SemanticHResult,
            None,
        );
        assert!(matches!(com_sem.strategy.0, CallStrategy::Direct1In1Out));

        // S_FALSE preserves status at index 0 and out at index 1.
        let ok_res = com_sem.call_dynamic(
            (&mut host as *mut FailureGetterObject).cast(),
            &[WinRTValue::U32(0)],
        )?;
        assert_eq!(ok_res.len(), 2);
        assert!(matches!(ok_res[0], WinRTValue::HResult(HRESULT(1))));
        assert!(matches!(ok_res[1], WinRTValue::Null));

        // Failing HRESULT must preserve IErrorInfo description/source AND still release written out.
        let err = com_sem
            .call_dynamic(
                (&mut host as *mut FailureGetterObject).cast(),
                &[WinRTValue::U32(1)],
            )
            .expect_err("failing SemanticHResult must error");
        assert_eq!(err.code(), HRESULT(0x80004005u32 as i32));
        assert!(
            err.message().contains("direct-com-err"),
            "IErrorInfo must be captured BEFORE failed-output Release clears TLS: {}",
            err.message()
        );
        assert_eq!(ERROR_CLEARING_RELEASES.load(Ordering::SeqCst), 1);

        // 4. PreservedHResult + Void + scalar Value direct COM methods.
        unsafe extern "system" fn preserved_fn(
            _this: *mut c_void,
            v: u32,
            out: *mut u32,
        ) -> HRESULT {
            unsafe { *out = v + 1 };
            HRESULT(0x80004005u32 as i32)
        }
        unsafe extern "system" fn void_fn(_this: *mut c_void, a: f64, out: *mut i32) {
            unsafe { *out = (a * 2.0) as i32 };
        }
        unsafe extern "system" fn value_fn(
            _this: *mut c_void,
            a: u32,
            b: i32,
            out: *mut i32,
        ) -> u32 {
            unsafe { *out = b - 10 };
            a.wrapping_add(5)
        }

        let vtbl = Box::new([
            preserved_fn as *mut c_void,
            void_fn as *mut c_void,
            value_fn as *mut c_void,
        ]);
        let mut obj = FakeComObject {
            vtable: vtbl.as_ptr(),
            calls: AtomicU32::new(0),
        };
        let obj_ptr = (&mut obj as *mut FakeComObject).cast();

        let m_pres = lower_completed_method(
            &table,
            0,
            vec![
                (
                    ParamKind::In,
                    ParameterType::winrt(table.u32_type()),
                    OutputCleanup::None,
                ),
                (
                    ParamKind::Out,
                    ParameterType::winrt(table.u32_type()),
                    OutputCleanup::None,
                ),
            ],
            MethodReturn::PreservedHResult,
            None,
        );
        assert!(matches!(m_pres.strategy.0, CallStrategy::Direct1In1Out));
        let pres_out = m_pres.call_dynamic(obj_ptr, &[WinRTValue::U32(41)])?;
        assert!(matches!(
            pres_out.as_slice(),
            [
                WinRTValue::HResult(HRESULT(hr)),
                WinRTValue::U32(42)
            ] if *hr == 0x80004005u32 as i32
        ));

        let m_void = lower_completed_method(
            &table,
            1,
            vec![
                (
                    ParamKind::In,
                    ParameterType::winrt(table.f64_type()),
                    OutputCleanup::None,
                ),
                (
                    ParamKind::Out,
                    ParameterType::winrt(table.i32_type()),
                    OutputCleanup::None,
                ),
            ],
            MethodReturn::Void,
            None,
        );
        assert!(matches!(m_void.strategy.0, CallStrategy::Direct1In1Out));
        let void_out = m_void.call_dynamic(obj_ptr, &[WinRTValue::F64(21.0)])?;
        assert!(matches!(void_out.as_slice(), [WinRTValue::I32(42)]));

        let m_val = lower_completed_method(
            &table,
            2,
            vec![
                (
                    ParamKind::In,
                    ParameterType::winrt(table.u32_type()),
                    OutputCleanup::None,
                ),
                (
                    ParamKind::In,
                    ParameterType::winrt(table.i32_type()),
                    OutputCleanup::None,
                ),
                (
                    ParamKind::Out,
                    ParameterType::winrt(table.i32_type()),
                    OutputCleanup::None,
                ),
            ],
            MethodReturn::Value {
                typ: ParameterType::winrt(table.u32_type()),
                cleanup: OutputCleanup::None,
            },
            None,
        );
        assert!(matches!(m_val.strategy.0, CallStrategy::Direct2In1Out));
        let val_out = m_val.call_dynamic(obj_ptr, &[WinRTValue::U32(10), WinRTValue::I32(30)])?;
        assert!(matches!(
            val_out.as_slice(),
            [WinRTValue::U32(15), WinRTValue::I32(20)]
        ));

        Ok(())
    }

    #[test]
    fn inline_padded_struct_out_and_in_out_remain_stable_across_heap_spill_over_4_outs()
    -> windows_core::Result<()> {
        use std::ffi::c_void;
        use std::mem::MaybeUninit;
        use windows_core::HRESULT;

        #[repr(C)]
        struct PaddedNative {
            a: u8,
            // 3 bytes padding
            b: i32,
            c: u8,
            // 7 bytes padding
            d: i64,
        }
        assert_eq!(std::mem::size_of::<PaddedNative>(), 24);
        assert_eq!(std::mem::align_of::<PaddedNative>(), 8);

        // 2 inputs + 6 outputs = 9 FFI args (forces OutStorage::Heap, OutArgStorage::Heap,
        // AND InlineFfiArgs::Heap!). Writes uninitialized padding bytes into all 3 inline structs.
        unsafe extern "system" fn multi_out_padded(
            _this: *mut c_void,
            in_a: i32,
            in_b: i32,
            out_s0: *mut MaybeUninit<PaddedNative>,
            out_i1: *mut i32,
            out_g2: *mut GUID,
            out_f3: *mut f64,
            inout_s4: *mut MaybeUninit<PaddedNative>,
            out_s5: *mut MaybeUninit<PaddedNative>,
        ) -> HRESULT {
            let mut s0 = MaybeUninit::<PaddedNative>::uninit();
            unsafe {
                let p = s0.as_mut_ptr();
                std::ptr::addr_of_mut!((*p).a).write(0x11);
                std::ptr::addr_of_mut!((*p).b).write(in_a);
                std::ptr::addr_of_mut!((*p).c).write(0x22);
                std::ptr::addr_of_mut!((*p).d).write(0x0102_0304_0506_0708);
                out_s0.write(s0);

                *out_i1 = in_a + in_b;
                *out_g2 = GUID::from_u128(0xAABBCCDD_1122_3344_5566_77889900AABB);
                *out_f3 = -42.25;

                // Mutate inout_s4 in place (preserving input fields + leaving padding untouched).
                let p4 = (*inout_s4).as_mut_ptr();
                let prev_b = std::ptr::addr_of!((*p4).b).read();
                std::ptr::addr_of_mut!((*p4).b).write(prev_b + in_b);
                std::ptr::addr_of_mut!((*p4).c).write(0x7F);

                let mut s5 = MaybeUninit::<PaddedNative>::uninit();
                let p5 = s5.as_mut_ptr();
                std::ptr::addr_of_mut!((*p5).a).write(0xAA);
                std::ptr::addr_of_mut!((*p5).b).write(-999);
                std::ptr::addr_of_mut!((*p5).c).write(0x55);
                std::ptr::addr_of_mut!((*p5).d).write(-0x1122_3344_5566_7788);
                out_s5.write(s5);
            }
            HRESULT(0)
        }

        let table = MetadataTable::new();
        let padded_ty = table.struct_type(
            "Test.PaddedSpill",
            &[
                table.u8_type(),
                table.i32_type(),
                table.u8_type(),
                table.i64_type(),
            ],
        );

        let method = AbiMethodSignature::new(&table)
            .add_in_type(ParameterType::winrt(table.i32_type()))
            .add_in_type(ParameterType::winrt(table.i32_type()))
            .add_out_type(ParameterType::winrt(padded_ty.clone()))
            .add_out_type(ParameterType::winrt(table.i32_type()))
            .add_out_type(ParameterType::winrt(table.guid_type()))
            .add_out_type(ParameterType::winrt(table.f64_type()))
            .add_in_out_type(ParameterType::winrt(padded_ty.clone()))
            .add_out_type(ParameterType::winrt(padded_ty.clone()))
            .build(0);
        assert!(matches!(method.strategy.0, CallStrategy::Libffi(_)));

        let vtbl = Box::new([multi_out_padded as *mut c_void]);
        let mut obj = FakeComObject {
            vtable: vtbl.as_ptr(),
            calls: AtomicU32::new(0),
        };

        let mut inout_val = padded_ty.default_value();
        assert!(inout_val.is_inline());
        inout_val.set_field(0, 0x33u8);
        inout_val.set_field(1, 500i32);
        inout_val.set_field(2, 0x44u8);
        inout_val.set_field(3, 987654321i64);

        let results = method.call_dynamic(
            (&mut obj as *mut FakeComObject).cast(),
            &[
                WinRTValue::I32(100),
                WinRTValue::I32(25),
                WinRTValue::Struct(inout_val),
            ],
        )?;
        assert_eq!(results.len(), 6);

        let s0 = results[0].as_struct().unwrap();
        assert!(s0.is_inline());
        assert_eq!(s0.get_field::<u8>(0), 0x11);
        assert_eq!(s0.get_field::<i32>(1), 100);
        assert_eq!(s0.get_field::<u8>(2), 0x22);
        assert_eq!(s0.get_field::<i64>(3), 0x0102_0304_0506_0708);

        assert!(matches!(results[1], WinRTValue::I32(125)));
        assert!(matches!(
            results[2],
            WinRTValue::Guid(g) if g == GUID::from_u128(0xAABBCCDD_1122_3344_5566_77889900AABB)
        ));
        assert!(matches!(results[3], WinRTValue::F64(v) if v == -42.25));

        let s4 = results[4].as_struct().unwrap();
        assert!(s4.is_inline());
        assert_eq!(s4.get_field::<u8>(0), 0x33);
        assert_eq!(s4.get_field::<i32>(1), 525);
        assert_eq!(s4.get_field::<u8>(2), 0x7F);
        assert_eq!(s4.get_field::<i64>(3), 987654321);

        let s5 = results[5].as_struct().unwrap();
        assert!(s5.is_inline());
        assert_eq!(s5.get_field::<u8>(0), 0xAA);
        assert_eq!(s5.get_field::<i32>(1), -999);
        assert_eq!(s5.get_field::<u8>(2), 0x55);
        assert_eq!(s5.get_field::<i64>(3), -0x1122_3344_5566_7788);

        Ok(())
    }

    #[test]
    fn invocation_args_handles_inline_and_heap_spill_coercion() -> windows_core::Result<()> {
        use std::ffi::c_void;
        use windows_core::HRESULT;

        unsafe extern "system" fn sum5(
            _this: *mut c_void,
            a: u8,
            b: u8,
            c: u8,
            d: u8,
            e: u8,
            out: *mut i32,
        ) -> HRESULT {
            unsafe {
                *out = i32::from(a) + i32::from(b) + i32::from(c) + i32::from(d) + i32::from(e)
            };
            HRESULT(0)
        }

        let table = MetadataTable::new();
        let method = AbiMethodSignature::new(&table)
            .add_in_type(ParameterType::winrt(table.u8_type()))
            .add_in_type(ParameterType::winrt(table.u8_type()))
            .add_in_type(ParameterType::winrt(table.u8_type()))
            .add_in_type(ParameterType::winrt(table.u8_type()))
            .add_in_type(ParameterType::winrt(table.u8_type()))
            .add_out_type(ParameterType::winrt(table.i32_type()))
            .build(0);
        let vtbl = Box::new([sum5 as *mut c_void]);
        let mut obj = FakeComObject {
            vtable: vtbl.as_ptr(),
            calls: AtomicU32::new(0),
        };
        // Passing I32 values forces scalar coercion across all 5 args (> INLINE_ARG_REPLACEMENTS = 4).
        let res = method.call_dynamic_single(
            (&mut obj as *mut FakeComObject).cast(),
            &[
                WinRTValue::I32(1),
                WinRTValue::I32(2),
                WinRTValue::I32(3),
                WinRTValue::I32(4),
                WinRTValue::I32(5),
            ],
        )?;
        assert!(matches!(res, Some(WinRTValue::I32(15))));
        Ok(())
    }

    #[test]
    fn verified_known_iid_and_is_inspectable_elide_qi_and_fail_closed() -> windows_core::Result<()>
    {
        use std::ffi::c_void;
        use std::sync::atomic::AtomicUsize;
        use windows_core::{HRESULT, IUnknown};

        const IID_CUSTOM_COM: GUID = GUID::from_u128(0x11112222_3333_4444_5555_666677778888);
        const IID_CUSTOM_WINRT: GUID = GUID::from_u128(0x22223333_4444_5555_6666_777788889999);
        const IID_OTHER_IFACE: GUID = GUID::from_u128(0x33334444_5555_6666_7777_88889999aaaa);
        const IID_CUSTOM_DELEGATE: GUID = GUID::from_u128(0x44445555_6666_7777_8888_9999aaaabbbb);
        const PIID_TYPED_EVENT_HANDLER: GUID =
            GUID::from_u128(0x9de1c534_6ae1_11e0_84e1_18a905bcc53f);

        #[repr(C)]
        struct CountingComVtbl {
            qi: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
            add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
            release: unsafe extern "system" fn(*mut c_void) -> u32,
            slot3_get_iids:
                unsafe extern "system" fn(*mut c_void, *mut u32, *mut *mut GUID) -> HRESULT,
            slot4_get_name: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
            slot5_get_trust: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT,
            slot6_accept_obj_ret_bool:
                unsafe extern "system" fn(*mut c_void, *mut c_void, *mut bool) -> HRESULT,
            slot7_get_self_obj: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
            slot8_set_obj: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
        }

        #[repr(C)]
        struct CountingComObj {
            vtbl: *const CountingComVtbl,
            refs: AtomicU32,
            implements_inspectable: bool,
            supported_iid: GUID,
            qi_calls: Arc<AtomicUsize>,
            last_received_arg: Arc<AtomicUsize>,
        }

        unsafe extern "system" fn c_qi(
            this: *mut c_void,
            iid: *const GUID,
            out: *mut *mut c_void,
        ) -> HRESULT {
            let obj = unsafe { &*this.cast::<CountingComObj>() };
            obj.qi_calls.fetch_add(1, Ordering::SeqCst);
            let requested = unsafe { *iid };
            let ok = requested == IUnknown::IID
                || requested == obj.supported_iid
                || (obj.implements_inspectable && requested == IInspectable::IID);
            if ok {
                obj.refs.fetch_add(1, Ordering::SeqCst);
                unsafe { *out = this };
                HRESULT(0)
            } else {
                unsafe { *out = std::ptr::null_mut() };
                HRESULT(0x80004002u32 as i32) // E_NOINTERFACE
            }
        }

        unsafe extern "system" fn c_add_ref(this: *mut c_void) -> u32 {
            unsafe { &*this.cast::<CountingComObj>() }
                .refs
                .fetch_add(1, Ordering::SeqCst)
                + 1
        }

        unsafe extern "system" fn c_release(this: *mut c_void) -> u32 {
            let obj = unsafe { &*this.cast::<CountingComObj>() };
            let prev = obj.refs.fetch_sub(1, Ordering::Release);
            if prev == 1 {
                std::sync::atomic::fence(Ordering::Acquire);
                drop(unsafe { Box::from_raw(this.cast::<CountingComObj>()) });
                0
            } else {
                prev - 1
            }
        }

        unsafe extern "system" fn c_stub_iids(
            _: *mut c_void,
            _: *mut u32,
            _: *mut *mut GUID,
        ) -> HRESULT {
            HRESULT(0x80004001u32 as i32)
        }
        unsafe extern "system" fn c_stub_name(_: *mut c_void, _: *mut *mut c_void) -> HRESULT {
            HRESULT(0x80004001u32 as i32)
        }
        unsafe extern "system" fn c_stub_trust(_: *mut c_void, _: *mut i32) -> HRESULT {
            HRESULT(0x80004001u32 as i32)
        }
        unsafe extern "system" fn c_accept_obj(
            this: *mut c_void,
            arg: *mut c_void,
            out: *mut bool,
        ) -> HRESULT {
            let obj = unsafe { &*this.cast::<CountingComObj>() };
            obj.last_received_arg.store(arg as usize, Ordering::SeqCst);
            unsafe { *out = !arg.is_null() };
            HRESULT(0)
        }
        unsafe extern "system" fn c_get_self(this: *mut c_void, out: *mut *mut c_void) -> HRESULT {
            let obj = unsafe { &*this.cast::<CountingComObj>() };
            obj.refs.fetch_add(1, Ordering::SeqCst);
            unsafe { *out = this };
            HRESULT(0)
        }
        unsafe extern "system" fn c_set_obj(this: *mut c_void, arg: *mut c_void) -> HRESULT {
            let obj = unsafe { &*this.cast::<CountingComObj>() };
            obj.last_received_arg.store(arg as usize, Ordering::SeqCst);
            HRESULT(0)
        }

        static VTBL: CountingComVtbl = CountingComVtbl {
            qi: c_qi,
            add_ref: c_add_ref,
            release: c_release,
            slot3_get_iids: c_stub_iids,
            slot4_get_name: c_stub_name,
            slot5_get_trust: c_stub_trust,
            slot6_accept_obj_ret_bool: c_accept_obj,
            slot7_get_self_obj: c_get_self,
            slot8_set_obj: c_set_obj,
        };

        let make_mock = |supported_iid: GUID, implements_inspectable: bool| {
            let qi_calls = Arc::new(AtomicUsize::new(0));
            let last_arg = Arc::new(AtomicUsize::new(0));
            let raw = Box::into_raw(Box::new(CountingComObj {
                vtbl: &VTBL,
                refs: AtomicU32::new(1),
                implements_inspectable,
                supported_iid,
                qi_calls: Arc::clone(&qi_calls),
                last_received_arg: Arc::clone(&last_arg),
            }));
            let unk = unsafe { IUnknown::from_raw(raw.cast()) };
            (unk, qi_calls, last_arg)
        };

        let table = MetadataTable::new();
        let winrt_rc = table.runtime_class(
            "Tests.MockWinRtClass".to_string(),
            &table.interface(IID_CUSTOM_WINRT),
        );
        let winrt_iface = table.interface(IID_CUSTOM_WINRT);
        let object_ty = table.object();
        let delegate_ty = table.delegate(IID_CUSTOM_DELEGATE);
        let ivector_str = table.parameterized(
            &table.generic(crate::metadata_table::IVECTOR, 1),
            &[table.hstring()],
        );
        let typed_event_handler = table.parameterized(
            &table.generic(PIID_TYPED_EVENT_HANDLER, 2),
            &[table.object(), table.object()],
        );

        // Build WinRT host interface with methods at slots 6, 7, 8.
        let equals_like = crate::MethodHandle::from_signature(
            Arc::clone(&table),
            6,
            crate::MethodSignature::new(&table)
                .add_in(winrt_rc.clone())
                .add_out(table.bool_type()),
        );
        let inspectable_in = crate::MethodHandle::from_signature(
            Arc::clone(&table),
            6,
            crate::MethodSignature::new(&table)
                .add_in(object_ty.clone())
                .add_out(table.bool_type()),
        );
        let get_object_out = crate::MethodHandle::from_signature(
            Arc::clone(&table),
            7,
            crate::MethodSignature::new(&table).add_out(object_ty.clone()),
        );
        let get_activation_factory_out = crate::MethodHandle::from_signature(
            Arc::clone(&table),
            7,
            crate::MethodSignature::new(&table)
                .add_out(table.interface(windows::Win32::System::WinRT::IActivationFactory::IID)),
        );
        let get_winrt_rc = crate::MethodHandle::from_signature(
            Arc::clone(&table),
            7,
            crate::MethodSignature::new(&table).add_out(winrt_rc.clone()),
        );
        let get_winrt_iface = crate::MethodHandle::from_signature(
            Arc::clone(&table),
            7,
            crate::MethodSignature::new(&table).add_out(winrt_iface.clone()),
        );
        let get_delegate = crate::MethodHandle::from_signature(
            Arc::clone(&table),
            7,
            crate::MethodSignature::new(&table).add_out(delegate_ty.clone()),
        );
        let get_ivector = crate::MethodHandle::from_signature(
            Arc::clone(&table),
            7,
            crate::MethodSignature::new(&table).add_out(ivector_str.clone()),
        );
        let get_typed_event_handler = crate::MethodHandle::from_signature(
            Arc::clone(&table),
            7,
            crate::MethodSignature::new(&table).add_out(typed_event_handler.clone()),
        );
        let set_winrt_iface = crate::MethodHandle::from_signature(
            Arc::clone(&table),
            8,
            crate::MethodSignature::new(&table).add_in(winrt_iface.clone()),
        );

        let (host, _, host_last_arg) = make_mock(IID_CUSTOM_WINRT, true);

        // 0. ComObject::from_verified_abi forces is_inspectable=false when known_iid is zeroed.
        let (zero_unk, _, _) = make_mock(IID_CUSTOM_WINRT, true);
        let zero_val =
            unsafe { WinRTValue::object_from_verified_abi(zero_unk, GUID::zeroed(), true) };
        let WinRTValue::Object(zero_obj) = &zero_val else {
            panic!("expected Object");
        };
        assert_eq!(zero_obj.known_iid(), GUID::zeroed());
        assert!(!zero_obj.is_inspectable());

        // 1. Matching known_iid triggers 0 QueryInterface calls in coerce_input_object,
        //    invoke_single (Uri::Equals shape), and call_setter_object.
        let (arg_winrt, arg_winrt_qis, _) = make_mock(IID_CUSTOM_WINRT, true);
        let expected_raw = arg_winrt.as_raw() as usize;
        let verified_winrt =
            unsafe { WinRTValue::object_from_verified_abi(arg_winrt, IID_CUSTOM_WINRT, false) };
        assert!(coerce_input_object(&winrt_rc, &verified_winrt)?.is_none());
        assert_eq!(arg_winrt_qis.load(Ordering::SeqCst), 0);

        let eq_res = equals_like
            .invoke_single(host.as_raw(), std::slice::from_ref(&verified_winrt))
            .unwrap();
        assert!(matches!(eq_res, Some(WinRTValue::Bool(true))));
        assert_eq!(host_last_arg.load(Ordering::SeqCst), expected_raw);
        assert_eq!(arg_winrt_qis.load(Ordering::SeqCst), 0);

        set_winrt_iface
            .call_setter_object(host.as_raw(), &verified_winrt)
            .unwrap();
        assert_eq!(arg_winrt_qis.load(Ordering::SeqCst), 0);

        // 2. Unknown (GUID::zeroed()) and mismatched known_iid trigger exactly 1 QI call.
        let (unknown_unk, unknown_qis, _) = make_mock(IID_CUSTOM_WINRT, true);
        let unknown_val = WinRTValue::object(unknown_unk);
        assert!(coerce_input_object(&winrt_iface, &unknown_val)?.is_some());
        assert_eq!(unknown_qis.load(Ordering::SeqCst), 1);

        let (mismatched_unk, mismatched_qis, _) = make_mock(IID_CUSTOM_WINRT, true);
        let mismatched_val =
            unsafe { WinRTValue::object_from_verified_abi(mismatched_unk, IID_OTHER_IFACE, false) };
        assert!(coerce_input_object(&winrt_iface, &mismatched_val)?.is_some());
        assert_eq!(mismatched_qis.load(Ordering::SeqCst), 1);

        // 3. IUnknown-only object (known_iid = IID_CUSTOM_COM, is_inspectable = false)
        //    passed to IInspectable MUST run 1 QI(IInspectable) and fail closed with E_NOINTERFACE.
        let (com_only_unk, com_only_qis, _) = make_mock(IID_CUSTOM_COM, false);
        let com_only_val =
            unsafe { WinRTValue::object_from_verified_abi(com_only_unk, IID_CUSTOM_COM, false) };
        let err = inspectable_in
            .invoke_single(host.as_raw(), std::slice::from_ref(&com_only_val))
            .expect_err("IUnknown-only object must not bypass IInspectable QI");
        assert_eq!(com_only_qis.load(Ordering::SeqCst), 1);
        assert!(matches!(
            err,
            crate::Error::WindowsError(e) if e.code() == HRESULT(0x80004002u32 as i32)
        ));

        // Passing the same IUnknown-only object to a matching IID_CUSTOM_COM parameter triggers 0 QIs!
        assert!(coerce_input_object(&table.interface(IID_CUSTOM_COM), &com_only_val)?.is_none());
        assert_eq!(com_only_qis.load(Ordering::SeqCst), 1);

        // 4. Caller-authored FFI method outputs ALWAYS stay fail-closed unverified
        //    (known_iid == GUID::zeroed(), is_inspectable == false) across Object,
        //    Interface, RuntimeClass, Delegate, Parameterized, Classic COM, and public
        //    TypeHandle::from_out / from_out_value!
        //    Passing an ABI-compatible mismatched pointer returned by a caller-authored
        //    signature into another method MUST execute QueryInterface and fail closed
        //    with E_NOINTERFACE.
        let (mismatched_rc_prod, mismatched_rc_qis, _) = make_mock(IID_OTHER_IFACE, false);
        let produced_rc = get_winrt_rc
            .call_getter_object(mismatched_rc_prod.as_raw())
            .unwrap();
        let WinRTValue::Object(rc_obj) = &produced_rc else {
            panic!("expected Object from call_getter_object");
        };
        assert_eq!(rc_obj.known_iid(), GUID::zeroed());
        assert!(!rc_obj.is_inspectable());
        // Even though `get_winrt_rc` declared `winrt_rc` (`IID_CUSTOM_WINRT`),
        // `mismatched_rc_prod` only supports `IID_OTHER_IFACE` -> MUST run QI and fail closed!
        let err = equals_like
            .invoke_single(host.as_raw(), std::slice::from_ref(&produced_rc))
            .expect_err("caller-authored method output must not bypass QI on mismatched pointer");
        assert_eq!(mismatched_rc_qis.load(Ordering::SeqCst), 1);
        assert!(matches!(
            err,
            crate::Error::WindowsError(e) if e.code() == HRESULT(0x80004002u32 as i32)
        ));

        for (label, handle) in [
            ("Object", &get_object_out),
            ("IActivationFactory", &get_activation_factory_out),
            ("Interface", &get_winrt_iface),
            ("Delegate", &get_delegate),
            ("IVector<HSTRING>", &get_ivector),
            ("TypedEventHandler", &get_typed_event_handler),
        ] {
            let (prod, prod_qis, _) = make_mock(IID_OTHER_IFACE, false);
            let out = handle.invoke_single(prod.as_raw(), &[]).unwrap().unwrap();
            let WinRTValue::Object(obj) = &out else {
                panic!("expected Object from {label}");
            };
            assert_eq!(
                obj.known_iid(),
                GUID::zeroed(),
                "{label} output must stay fail-closed"
            );
            assert!(
                !obj.is_inspectable(),
                "{label} output must not mark is_inspectable"
            );
            assert!(
                inspectable_in
                    .invoke_single(host.as_raw(), std::slice::from_ref(&out))
                    .is_err(),
                "{label} non-IInspectable output must fail closed on IInspectable"
            );
            assert_eq!(prod_qis.load(Ordering::SeqCst), 1);
        }

        // Classic COM output (`lower_completed_method`) also returns fail-closed unverified provenance.
        let com_getter = lower_completed_method(
            &table,
            7,
            vec![(
                ParamKind::Out,
                ParameterType::winrt(table.interface(IID_CUSTOM_COM)),
                OutputCleanup::ComRelease,
            )],
            MethodReturn::HResult,
            None,
        );
        let (com_prod, com_prod_qis, _) = make_mock(IID_OTHER_IFACE, false);
        let com_out = com_getter
            .call_dynamic_single(com_prod.as_raw(), &[])?
            .expect("Classic COM output");
        let WinRTValue::Object(com_out_obj) = &com_out else {
            panic!("expected Object from Classic COM getter");
        };
        assert_eq!(com_out_obj.known_iid(), GUID::zeroed());
        assert!(!com_out_obj.is_inspectable());
        assert!(coerce_input_object(&table.interface(IID_CUSTOM_COM), &com_out).is_err());
        assert_eq!(com_prod_qis.load(Ordering::SeqCst), 1);

        // Safe public TypeHandle::from_out / from_out_value MUST fail closed with unknown provenance.
        for ty in [&object_ty, &winrt_iface, &winrt_rc, &ivector_str] {
            let (raw_a, _, _) = make_mock(IID_CUSTOM_WINRT, false);
            let out_a = ty.from_out(raw_a.into_raw()).unwrap();
            let WinRTValue::Object(obj_a) = out_a else {
                panic!("expected Object from TypeHandle::from_out");
            };
            assert_eq!(obj_a.known_iid(), GUID::zeroed());
            assert!(!obj_a.is_inspectable());

            let (raw_b, _, _) = make_mock(IID_CUSTOM_WINRT, false);
            let out_b = ty
                .from_out_value(&AbiValue::Pointer(raw_b.into_raw()))
                .unwrap();
            let WinRTValue::Object(obj_b) = out_b else {
                panic!("expected Object from TypeHandle::from_out_value");
            };
            assert_eq!(obj_b.known_iid(), GUID::zeroed());
            assert!(!obj_b.is_inspectable());
        }

        // 5. Genuine provenance source #1: live QueryInterface (ComObject::query_interface / WinRTValue::cast).
        //    Elides QI on matching IID (0 QIs), marks is_inspectable ONLY when iid == IInspectable::IID,
        //    and NEVER inherits is_inspectable onto non-IInspectable IIDs.
        let iact_iid = windows::Win32::System::WinRT::IActivationFactory::IID;
        let (no_promote_unk, _, _) = make_mock(iact_iid, false);
        let no_promote =
            unsafe { crate::ComObject::from_verified_abi(no_promote_unk, iact_iid, false) };
        assert_eq!(no_promote.known_iid(), iact_iid);
        assert!(!no_promote.is_inspectable());

        let (qi_src, qi_src_qis, _) = make_mock(IID_CUSTOM_WINRT, true);
        let qi_custom = WinRTValue::query_interface(&qi_src, &IID_CUSTOM_WINRT).unwrap();
        assert_eq!(qi_src_qis.load(Ordering::SeqCst), 1);
        let WinRTValue::Object(qi_custom_obj) = &qi_custom else {
            panic!("expected Object");
        };
        assert_eq!(qi_custom_obj.known_iid(), IID_CUSTOM_WINRT);
        assert!(!qi_custom_obj.is_inspectable());
        // Passing qi_custom to matching IID_CUSTOM_WINRT triggers 0 additional QIs!
        assert!(matches!(
            equals_like
                .invoke_single(host.as_raw(), std::slice::from_ref(&qi_custom))
                .unwrap(),
            Some(WinRTValue::Bool(true))
        ));
        assert_eq!(qi_src_qis.load(Ordering::SeqCst), 1);
        // Passing qi_custom (is_inspectable=false) to IInspectable triggers 1 QI!
        assert!(matches!(
            inspectable_in
                .invoke_single(host.as_raw(), std::slice::from_ref(&qi_custom))
                .unwrap(),
            Some(WinRTValue::Bool(true))
        ));
        assert_eq!(qi_src_qis.load(Ordering::SeqCst), 2);

        let casted_inspectable = qi_custom.cast(&IInspectable::IID).unwrap();
        assert_eq!(qi_src_qis.load(Ordering::SeqCst), 3);
        let WinRTValue::Object(casted_insp_obj) = &casted_inspectable else {
            panic!("expected Object");
        };
        assert_eq!(casted_insp_obj.known_iid(), IInspectable::IID);
        assert!(casted_insp_obj.is_inspectable());
        // Passing casted_inspectable to IInspectable triggers 0 additional QIs!
        let _ = inspectable_in
            .invoke_single(host.as_raw(), std::slice::from_ref(&casted_inspectable))
            .unwrap();
        assert_eq!(qi_src_qis.load(Ordering::SeqCst), 3);

        // Casting FROM an is_inspectable=true object to an arbitrary IID does NOT inherit is_inspectable!
        let casted_back = casted_inspectable.cast(&IID_CUSTOM_WINRT).unwrap();
        let WinRTValue::Object(casted_back_obj) = &casted_back else {
            panic!("expected Object");
        };
        assert_eq!(casted_back_obj.known_iid(), IID_CUSTOM_WINRT);
        assert!(!casted_back_obj.is_inspectable());

        // ComObject::query_interface(&obj, &IActivationFactory::IID) sets is_inspectable = false.
        let (qi_act_src, _, _) = make_mock(iact_iid, true);
        let qi_act = crate::ComObject::query_interface(&qi_act_src, &iact_iid).unwrap();
        assert_eq!(qi_act.known_iid(), iact_iid);
        assert!(!qi_act.is_inspectable());

        // 6. Genuine provenance source #2: Windows OS activation APIs (`ro_get_activation_factory_2`).
        let os_factory = crate::ro_get_activation_factory_2(h!("Windows.Foundation.Uri")).unwrap();
        let WinRTValue::Object(os_factory_obj) = &os_factory else {
            panic!("expected Object from ro_get_activation_factory_2");
        };
        assert_eq!(os_factory_obj.known_iid(), iact_iid);
        assert!(os_factory_obj.is_inspectable());
        assert!(coerce_input_object(&table.interface(iact_iid), &os_factory)?.is_none());
        assert!(coerce_input_object(&object_ty, &os_factory)?.is_none());

        // 7. Genuine provenance source #3: statically-typed windows-rs objects (`box_property_value`, `copy_to_ibuffer`).
        let boxed_pv = crate::box_property_value(&crate::PropertyValueData::Int32(42)).unwrap();
        let WinRTValue::Object(boxed_pv_obj) = &boxed_pv else {
            panic!("expected Object from box_property_value");
        };
        assert_eq!(boxed_pv_obj.known_iid(), IInspectable::IID);
        assert!(boxed_pv_obj.is_inspectable());
        assert!(coerce_input_object(&object_ty, &boxed_pv)?.is_none());

        let ibuf = crate::copy_to_ibuffer(&[1, 2, 3]).unwrap();
        let WinRTValue::Object(ibuf_obj) = &ibuf else {
            panic!("expected Object from copy_to_ibuffer");
        };
        assert_eq!(
            ibuf_obj.known_iid(),
            <windows::Storage::Streams::IBuffer as Interface>::IID
        );
        assert!(ibuf_obj.is_inspectable());
        assert!(coerce_input_object(&object_ty, &ibuf)?.is_none());

        // 8. Genuine provenance source #4: our Rust COM collection implementations
        //    (`create_vector_value_from_values`, `create_map_value_from_values`) carry
        //    verified `(iids.iterable, is_inspectable = true)` for their offset-0 vtable,
        //    eliding QI on IIterable<T> and IInspectable while still running QI to adjust
        //    to offset-1 IVector<T> / IMap<K, V>.
        let vec_iids = table.vector_iids(&table.hstring());
        let dyn_vec = crate::vector::create_vector_value_from_values(
            &[WinRTValue::HString(windows_core::HSTRING::from("item"))],
            &table.hstring(),
            vec_iids.clone(),
        )
        .unwrap();
        let WinRTValue::Object(dyn_vec_obj) = &dyn_vec else {
            panic!("expected Object from create_vector_value_from_values");
        };
        assert_eq!(dyn_vec_obj.known_iid(), vec_iids.iterable);
        assert!(dyn_vec_obj.is_inspectable());
        assert!(coerce_input_object(&table.interface(vec_iids.iterable), &dyn_vec)?.is_none());
        assert!(coerce_input_object(&object_ty, &dyn_vec)?.is_none());
        // Coercing to IVector<HSTRING> MUST run QI to adjust from offset 0 to offset 1!
        let as_ivector = coerce_input_object(&ivector_str, &dyn_vec)?
            .expect("IVector<T> requires offset adjustment QI from IIterable<T>");
        assert_ne!(
            as_ivector.as_object().unwrap().as_raw(),
            dyn_vec_obj.as_raw()
        );

        let map_iids = table.map_iids(&table.hstring(), &table.i32_type());
        let dyn_map = crate::map::create_map_value_from_values(
            &[(
                WinRTValue::HString(windows_core::HSTRING::from("k")),
                WinRTValue::I32(1),
            )],
            &table.hstring(),
            &table.i32_type(),
            map_iids.clone(),
        )
        .unwrap();
        let WinRTValue::Object(dyn_map_obj) = &dyn_map else {
            panic!("expected Object from create_map_value_from_values");
        };
        assert_eq!(dyn_map_obj.known_iid(), map_iids.iterable);
        assert!(dyn_map_obj.is_inspectable());
        assert!(coerce_input_object(&table.interface(map_iids.iterable), &dyn_map)?.is_none());
        assert!(coerce_input_object(&object_ty, &dyn_map)?.is_none());
        let as_imap = coerce_input_object(&table.interface(map_iids.map), &dyn_map)?
            .expect("IMap<K, V> requires offset adjustment QI from IIterable<KVP>");
        assert_ne!(as_imap.as_object().unwrap().as_raw(), dyn_map_obj.as_raw());

        // 9. Dynamic delegates stay fail-closed unverified (GUID::zeroed(), !is_inspectable()).
        let del_static = crate::delegate::try_create_delegate_value(
            IID_CUSTOM_DELEGATE,
            vec![],
            Box::new(|_| HRESULT(0)),
        )
        .unwrap();
        let WinRTValue::Object(del_static_obj) = &del_static else {
            panic!("expected Object from try_create_delegate_value");
        };
        assert_eq!(del_static_obj.known_iid(), GUID::zeroed());
        assert!(!del_static_obj.is_inspectable());

        let del_sig = crate::delegate::try_create_delegate_value_with_signature(
            IID_CUSTOM_DELEGATE,
            crate::MethodSignature::new(&table),
            crate::delegate::DelegateThreadingPolicy::Agile,
            Box::new(|_| Ok(Vec::new())),
        )
        .unwrap();
        let WinRTValue::Object(del_sig_obj) = &del_sig else {
            panic!("expected Object from try_create_delegate_value_with_signature");
        };
        assert_eq!(del_sig_obj.known_iid(), GUID::zeroed());
        assert!(!del_sig_obj.is_inspectable());

        Ok(())
    }

    #[test]
    fn invalid_pass_array_and_fill_array_arguments_return_e_invalidarg_without_panicking()
    -> windows_core::Result<()> {
        use std::ffi::c_void;
        use windows_core::{HRESULT, HSTRING};

        const E_INVALIDARG: HRESULT = HRESULT(0x80070057u32 as i32);
        crate::test_apartment::initialize_mta();

        let table = MetadataTable::new();
        let str_type = table.hstring();
        let str_arr_type = table.array(&str_type);
        let vec_iids = table.vector_iids(&str_type);

        // Real dynamic IVector<HSTRING> and IVectorView<HSTRING> (non-array WinRTValue::Object).
        let src = crate::vector::create_vector_from_values(
            &[
                WinRTValue::HString(HSTRING::from("alpha")),
                WinRTValue::HString(HSTRING::from("beta")),
            ],
            &str_type,
            vec_iids.clone(),
        )
        .unwrap();
        let dst =
            crate::vector::create_vector_from_values(&[], &str_type, vec_iids.clone()).unwrap();
        let src_vec: windows_collections::IVector<HSTRING> = src.cast()?;
        let src_view: windows_collections::IVectorView<HSTRING> = src_vec.GetView()?;
        let non_array_obj = WinRTValue::object(src_view.cast()?);

        // Register IVector<HSTRING> methods through slot 17 (ReplaceAll) and slot 16 (GetMany).
        let mut iface = table.register_interface("IVector_HSTRING_P26_1", vec_iids.vector);
        for slot in 6..=15 {
            iface = iface.add_method(&format!("Stub{slot}"), crate::MethodSignature::new(&table));
        }
        iface = iface
            .add_method(
                "GetMany",
                crate::MethodSignature::new(&table)
                    .add_in(table.u32_type())
                    .add_out_fill(str_arr_type.clone())
                    .add_out(table.u32_type()),
            )
            .add_method(
                "ReplaceAll",
                crate::MethodSignature::new(&table).add_in(str_arr_type.clone()),
            );

        let dst_vec: windows_collections::IVector<HSTRING> = dst.cast()?;
        let dst_raw = dst_vec.as_raw();
        let get_many = iface.method(16).unwrap();
        let replace_all = iface.method(17).unwrap();

        // 1. PassArray (ReplaceAll) with a non-array Object (e.g. IVectorView<HSTRING>) must
        //    return E_INVALIDARG with formatted `string[]` instead of panicking in signature_string().
        let err = replace_all
            .invoke(dst_raw, std::slice::from_ref(&non_array_obj))
            .expect_err("ReplaceAll with non-array Object must return E_INVALIDARG");
        let crate::Error::WindowsError(win_err) = err else {
            panic!("expected WindowsError, got {err:?}");
        };
        assert_eq!(win_err.code(), E_INVALIDARG);
        assert!(
            win_err.message().contains("string[]"),
            "expected non-panicking array display name in error: {}",
            win_err.message()
        );

        // PassArray with mismatched element type (including nested array element type) must not panic.
        let nested_arr_val = WinRTValue::Array(crate::array::ArrayData::empty(
            table.array(&table.i32_type()),
        ));
        let err = replace_all
            .invoke(dst_raw, std::slice::from_ref(&nested_arr_val))
            .expect_err("ReplaceAll with mismatched nested array must return E_INVALIDARG");
        let crate::Error::WindowsError(win_err) = err else {
            panic!("expected WindowsError, got {err:?}");
        };
        assert_eq!(win_err.code(), E_INVALIDARG);
        assert!(win_err.message().contains("i4[]"));

        // 2. Multi-out Libffi FillArray (GetMany) with non-array Object must return E_INVALIDARG.
        let err = get_many
            .invoke(dst_raw, &[WinRTValue::U32(0), non_array_obj.clone()])
            .expect_err("GetMany with non-array Object must return E_INVALIDARG");
        let crate::Error::WindowsError(win_err) = err else {
            panic!("expected WindowsError, got {err:?}");
        };
        assert_eq!(win_err.code(), E_INVALIDARG);
        assert!(win_err.message().contains("string[]"));

        // Multi-out Libffi FillArray (GetMany) with mismatched array element type must return E_INVALIDARG.
        let wrong_elem_arr = WinRTValue::Array(
            crate::array::ArrayData::from_i32_slice(table.i32_type(), &[0, 0]).unwrap(),
        );
        let err = get_many
            .invoke(dst_raw, &[WinRTValue::U32(0), wrong_elem_arr.clone()])
            .expect_err("GetMany with i32[] for HSTRING[] must return E_INVALIDARG");
        let crate::Error::WindowsError(win_err) = err else {
            panic!("expected WindowsError, got {err:?}");
        };
        assert_eq!(win_err.code(), E_INVALIDARG);

        // Multi-out Libffi FillArray (GetMany) with capacity == 0 succeeds cleanly.
        let empty_str_arr = WinRTValue::Array(crate::array::ArrayData::empty(str_type.clone()));
        let res = get_many
            .invoke(src_vec.as_raw(), &[WinRTValue::U32(0), empty_str_arr])
            .unwrap();
        assert_eq!(res.len(), 2);
        assert_eq!(res[0].as_array().unwrap().len(), 0);
        assert!(matches!(res[1], WinRTValue::U32(0)));

        // 3. DirectFillArray and Direct1InFillArray (both Method and PreparedMethod) must return
        //    E_INVALIDARG on non-array / mismatched inputs and succeed cleanly on capacity == 0.
        unsafe extern "system" fn fill_0in(_this: *mut c_void, cap: u32, buf: *mut i32) -> HRESULT {
            for i in 0..cap as usize {
                unsafe { *buf.add(i) = (i as i32) + 10 };
            }
            HRESULT(0)
        }
        unsafe extern "system" fn fill_1in(
            _this: *mut c_void,
            base: i32,
            cap: u32,
            buf: *mut i32,
        ) -> HRESULT {
            for i in 0..cap as usize {
                unsafe { *buf.add(i) = base + (i as i32) };
            }
            HRESULT(0)
        }
        let vtbl = Box::new([fill_0in as *mut c_void, fill_1in as *mut c_void]);
        let mut fake = FakeComObject {
            vtable: vtbl.as_ptr(),
            calls: AtomicU32::new(0),
        };
        let fake_ptr = (&mut fake as *mut FakeComObject).cast();

        let i32_arr_type = table.array(&table.i32_type());
        let direct_fill = AbiMethodSignature::new(&table)
            .add_out_fill_type(ParameterType::winrt(i32_arr_type.clone()))
            .build(0);
        assert!(matches!(
            direct_fill.strategy.0,
            CallStrategy::DirectFillArray
        ));
        let direct_fill_prepared = AbiMethodSignature::new(&table)
            .add_out_fill_type(ParameterType::winrt(i32_arr_type.clone()))
            .build_prepared(0);
        assert!(matches!(
            direct_fill_prepared.strategy.0,
            CallStrategy::DirectFillArray
        ));

        let direct_1in_fill = AbiMethodSignature::new(&table)
            .add_in_type(ParameterType::winrt(table.i32_type()))
            .add_out_fill_type(ParameterType::winrt(i32_arr_type.clone()))
            .build(1);
        assert!(matches!(
            direct_1in_fill.strategy.0,
            CallStrategy::Direct1InFillArray
        ));
        let direct_1in_fill_prepared = AbiMethodSignature::new(&table)
            .add_in_type(ParameterType::winrt(table.i32_type()))
            .add_out_fill_type(ParameterType::winrt(i32_arr_type.clone()))
            .build_prepared(1);
        assert!(matches!(
            direct_1in_fill_prepared.strategy.0,
            CallStrategy::Direct1InFillArray
        ));

        let mismatched_u8 = WinRTValue::Array(
            crate::array::ArrayData::from_u8_slice(table.u8_type(), &[0, 0]).unwrap(),
        );
        for bad in [&non_array_obj, &mismatched_u8] {
            let err = direct_fill
                .call_dynamic(fake_ptr, std::slice::from_ref(bad))
                .expect_err("DirectFillArray Method must reject invalid input");
            assert_eq!(err.code(), E_INVALIDARG);

            let err = direct_fill_prepared
                .call_dynamic(&table, fake_ptr, std::slice::from_ref(bad))
                .expect_err("DirectFillArray PreparedMethod must reject invalid input");
            assert_eq!(err.code(), E_INVALIDARG);

            let err = direct_1in_fill
                .call_dynamic(fake_ptr, &[WinRTValue::I32(5), bad.clone()])
                .expect_err("Direct1InFillArray Method must reject invalid input");
            assert_eq!(err.code(), E_INVALIDARG);

            let err = direct_1in_fill_prepared
                .call_dynamic(&table, fake_ptr, &[WinRTValue::I32(5), bad.clone()])
                .expect_err("Direct1InFillArray PreparedMethod must reject invalid input");
            assert_eq!(err.code(), E_INVALIDARG);
        }

        // Capacity == 0 succeeds cleanly on both DirectFillArray and Direct1InFillArray.
        let empty_i32_arr = WinRTValue::Array(crate::array::ArrayData::empty(table.i32_type()));
        let out0 = direct_fill
            .call_dynamic_single(fake_ptr, std::slice::from_ref(&empty_i32_arr))?
            .expect("empty fill result");
        assert_eq!(out0.as_array().unwrap().len(), 0);

        let out1 = direct_1in_fill_prepared
            .call_dynamic_single(&table, fake_ptr, &[WinRTValue::I32(5), empty_i32_arr])?
            .expect("empty 1-in fill result");
        assert_eq!(out1.as_array().unwrap().len(), 0);

        Ok(())
    }

    #[test]
    fn unsupported_array_element_abi_kinds_return_e_invalidarg_without_panicking() {
        use std::ffi::c_void;
        use windows_core::{GUID, HRESULT};

        const E_INVALIDARG: HRESULT = HRESULT(0x80070057u32 as i32);

        // ABI-matched counting stubs per call strategy so i686 stdcall never
        // corrupts the stack if admission ever regresses.
        const SLOT_DIRECT_FILL: usize = 0;
        const SLOT_LIBFFI_FILL: usize = 1;
        const SLOT_DIRECT_PASS_0OUT: usize = 2;
        const SLOT_DIRECT_PASS_1OUT: usize = 3;
        const SLOT_LIBFFI_PASS: usize = 4;
        const SLOT_DIRECT_RECV: usize = 5;
        const SLOT_LIBFFI_RECV: usize = 6;
        const SLOT_DIRECT_1IN_FILL: usize = 7;

        unsafe extern "system" fn never_run_direct_fill(
            this: *mut c_void,
            _cap: u32,
            _items: *mut c_void,
        ) -> HRESULT {
            let object = unsafe { &*(this as *const FakeComObject) };
            object.calls.fetch_add(1, Ordering::SeqCst);
            HRESULT(0)
        }

        unsafe extern "system" fn never_run_libffi_fill(
            this: *mut c_void,
            _start: u32,
            _cap: u32,
            _items: *mut c_void,
            actual: *mut u32,
        ) -> HRESULT {
            let object = unsafe { &*(this as *const FakeComObject) };
            object.calls.fetch_add(1, Ordering::SeqCst);
            if !actual.is_null() {
                unsafe { *actual = 0 };
            }
            HRESULT(0)
        }

        unsafe extern "system" fn never_run_direct_pass_0out(
            this: *mut c_void,
            _len: u32,
            _data: *const c_void,
        ) -> HRESULT {
            let object = unsafe { &*(this as *const FakeComObject) };
            object.calls.fetch_add(1, Ordering::SeqCst);
            HRESULT(0)
        }

        unsafe extern "system" fn never_run_direct_pass_1out(
            this: *mut c_void,
            _len: u32,
            _data: *const c_void,
            out: *mut u32,
        ) -> HRESULT {
            let object = unsafe { &*(this as *const FakeComObject) };
            object.calls.fetch_add(1, Ordering::SeqCst);
            if !out.is_null() {
                unsafe { *out = 0 };
            }
            HRESULT(0)
        }

        unsafe extern "system" fn never_run_libffi_pass(
            this: *mut c_void,
            _tag: u32,
            _len: u32,
            _data: *const c_void,
        ) -> HRESULT {
            let object = unsafe { &*(this as *const FakeComObject) };
            object.calls.fetch_add(1, Ordering::SeqCst);
            HRESULT(0)
        }

        unsafe extern "system" fn never_run_direct_recv(
            this: *mut c_void,
            out_len: *mut u32,
            out_data: *mut *mut c_void,
        ) -> HRESULT {
            let object = unsafe { &*(this as *const FakeComObject) };
            object.calls.fetch_add(1, Ordering::SeqCst);
            if !out_len.is_null() {
                unsafe { *out_len = 0 };
            }
            if !out_data.is_null() {
                unsafe { *out_data = std::ptr::null_mut() };
            }
            HRESULT(0)
        }

        unsafe extern "system" fn never_run_libffi_recv(
            this: *mut c_void,
            _tag: u32,
            out_len: *mut u32,
            out_data: *mut *mut c_void,
        ) -> HRESULT {
            let object = unsafe { &*(this as *const FakeComObject) };
            object.calls.fetch_add(1, Ordering::SeqCst);
            if !out_len.is_null() {
                unsafe { *out_len = 0 };
            }
            if !out_data.is_null() {
                unsafe { *out_data = std::ptr::null_mut() };
            }
            HRESULT(0)
        }

        unsafe extern "system" fn never_run_direct_1in_fill(
            this: *mut c_void,
            _tag: u32,
            _cap: u32,
            _items: *mut c_void,
        ) -> HRESULT {
            let object = unsafe { &*(this as *const FakeComObject) };
            object.calls.fetch_add(1, Ordering::SeqCst);
            HRESULT(0)
        }

        let vtbl = Box::new([
            never_run_direct_fill as *mut c_void,
            never_run_libffi_fill as *mut c_void,
            never_run_direct_pass_0out as *mut c_void,
            never_run_direct_pass_1out as *mut c_void,
            never_run_libffi_pass as *mut c_void,
            never_run_direct_recv as *mut c_void,
            never_run_libffi_recv as *mut c_void,
            never_run_direct_1in_fill as *mut c_void,
        ]);
        let mut fake = FakeComObject {
            vtable: vtbl.as_ptr(),
            calls: AtomicU32::new(0),
        };
        let fake_ptr = (&mut fake as *mut FakeComObject).cast();

        let table = MetadataTable::new();
        let i32_arr = table.array(&table.i32_type());
        let nested_arr = table.array(&i32_arr);
        let generic_ty = table.generic(crate::metadata_table::IVECTOR, 1);
        let out_val_ty = table.out_value(&table.i32_type());
        let arr_iunk_ty = table.make(TypeKind::ArrayOfIUnknown);
        let empty_struct_ty = table.struct_type("Test.EmptyArrayElem", &[]);
        let valid_struct_ty = table.struct_type("Test.ValidArrayElem", &[table.i32_type()]);
        let bad_param_ty = table.parameterized(&generic_ty, std::slice::from_ref(&i32_arr));
        let zero_iface_ty = table.interface(GUID::zeroed());
        let zero_delegate_ty = table.delegate(GUID::zeroed());
        let zero_rc_ty = table.runtime_class("Test.ZeroRc".into(), &zero_iface_ty);
        let bad_field_struct_ty =
            table.struct_type("Test.BadField", std::slice::from_ref(&bad_param_ty));
        let zero_iid_field_struct_ty =
            table.struct_type("Test.ZeroIidField", std::slice::from_ref(&zero_iface_ty));
        let nested_empty_struct_ty = table.struct_type(
            "Test.NestedEmptyStruct",
            &[table.i32_type(), empty_struct_ty.clone()],
        );
        let nested_bad_field_struct_ty = table.struct_type(
            "Test.NestedBadField",
            &[table.u32_type(), bad_field_struct_ty.clone()],
        );

        // 1. try_element_size and validate_array_element_type accept valid WinRT elements
        //    (including composite structs with HSTRING, valid COM interface, valid IReference<T>,
        //    and nested structs) without imposing collection-producer-only layout restrictions.
        assert_eq!(table.i32_type().try_element_size(), Some(4));
        assert_eq!(
            table.hstring().try_element_size(),
            Some(std::mem::size_of::<*mut c_void>())
        );
        assert_eq!(
            table.object().try_element_size(),
            Some(std::mem::size_of::<*mut c_void>())
        );
        assert_eq!(valid_struct_ty.try_element_size(), Some(4));
        assert_eq!(i32_arr.try_element_size(), None);
        assert_eq!(generic_ty.try_element_size(), None);
        assert_eq!(out_val_ty.try_element_size(), None);
        assert_eq!(arr_iunk_ty.try_element_size(), None);
        assert_eq!(empty_struct_ty.try_element_size(), None);

        let valid_iref_u64 = table.parameterized(
            &table.generic(crate::metadata_table::IREFERENCE, 1),
            &[table.u64_type()],
        );
        let valid_rich_struct = table.struct_type(
            "Test.ValidRichArrayStruct",
            &[
                table.u8_type(),
                table.hstring(),
                table.interface(IStringable::IID),
                valid_iref_u64,
                valid_struct_ty,
            ],
        );
        assert_eq!(
            validate_array_element_type(&valid_rich_struct, "ReceiveArray").unwrap(),
            valid_rich_struct.size_of()
        );

        let inner_elem = WinRTValue::Array(crate::array::ArrayData::empty(table.i32_type()));
        let nested_empty_val = WinRTValue::Array(crate::array::ArrayData::empty(i32_arr.clone()));
        let nested_nonempty_val = WinRTValue::Array(crate::array::ArrayData::from_values(
            i32_arr.clone(),
            std::slice::from_ref(&inner_elem),
        ));

        // 2. FillArray (DirectFillArray + Libffi multi-out FillArray, Method + PreparedMethod)
        //    with array(array(i32)) at BOTH capacity == 0 AND capacity > 0 must return E_INVALIDARG.
        let direct_fill_nested = AbiMethodSignature::new(&table)
            .add_out_fill_type(ParameterType::winrt(nested_arr.clone()))
            .build(SLOT_DIRECT_FILL);
        assert!(matches!(
            direct_fill_nested.strategy.0,
            CallStrategy::DirectFillArray
        ));
        let direct_fill_nested_prep = AbiMethodSignature::new(&table)
            .add_out_fill_type(ParameterType::winrt(nested_arr.clone()))
            .build_prepared(SLOT_DIRECT_FILL);
        let libffi_fill_nested = AbiMethodSignature::new(&table)
            .add_in_type(ParameterType::winrt(table.u32_type()))
            .add_out_fill_type(ParameterType::winrt(nested_arr.clone()))
            .add_out_type(ParameterType::winrt(table.u32_type()))
            .build(SLOT_LIBFFI_FILL);
        assert!(matches!(
            libffi_fill_nested.strategy.0,
            CallStrategy::Libffi(_)
        ));
        let libffi_fill_nested_prep = AbiMethodSignature::new(&table)
            .add_in_type(ParameterType::winrt(table.u32_type()))
            .add_out_fill_type(ParameterType::winrt(nested_arr.clone()))
            .add_out_type(ParameterType::winrt(table.u32_type()))
            .build_prepared(SLOT_LIBFFI_FILL);

        for arg in [&nested_empty_val, &nested_nonempty_val] {
            let err = direct_fill_nested
                .call_dynamic(fake_ptr, std::slice::from_ref(arg))
                .expect_err("DirectFillArray Method must reject array(array(i32))");
            assert_eq!(err.code(), E_INVALIDARG);

            let err = direct_fill_nested_prep
                .call_dynamic(&table, fake_ptr, std::slice::from_ref(arg))
                .expect_err("DirectFillArray PreparedMethod must reject array(array(i32))");
            assert_eq!(err.code(), E_INVALIDARG);

            let err = libffi_fill_nested
                .call_dynamic(fake_ptr, &[WinRTValue::U32(0), arg.clone()])
                .expect_err("Libffi FillArray Method must reject array(array(i32))");
            assert_eq!(err.code(), E_INVALIDARG);

            let err = libffi_fill_nested_prep
                .call_dynamic(&table, fake_ptr, &[WinRTValue::U32(0), arg.clone()])
                .expect_err("Libffi FillArray PreparedMethod must reject array(array(i32))");
            assert_eq!(err.code(), E_INVALIDARG);
        }

        // 3. PassArray (DirectPassArray0Out + Libffi PassArray, Method + PreparedMethod)
        //    with array(array(i32)) at len 0 and len > 0 must return E_INVALIDARG.
        let direct_pass_nested = AbiMethodSignature::new(&table)
            .add_in_type(ParameterType::winrt(nested_arr.clone()))
            .build(SLOT_DIRECT_PASS_0OUT);
        assert!(matches!(
            direct_pass_nested.strategy.0,
            CallStrategy::DirectPassArray0Out
        ));
        let direct_pass_nested_prep = AbiMethodSignature::new(&table)
            .add_in_type(ParameterType::winrt(nested_arr.clone()))
            .build_prepared(SLOT_DIRECT_PASS_0OUT);
        let libffi_pass_nested = AbiMethodSignature::new(&table)
            .add_in_type(ParameterType::winrt(table.u32_type()))
            .add_in_type(ParameterType::winrt(nested_arr))
            .build(SLOT_LIBFFI_PASS);
        assert!(matches!(
            libffi_pass_nested.strategy.0,
            CallStrategy::Libffi(_)
        ));
        let libffi_pass_nested_prep = AbiMethodSignature::new(&table)
            .add_in_type(ParameterType::winrt(table.u32_type()))
            .add_in_type(ParameterType::winrt(table.array(&i32_arr)))
            .build_prepared(SLOT_LIBFFI_PASS);

        for arg in [&nested_empty_val, &nested_nonempty_val] {
            let err = direct_pass_nested
                .call_dynamic(fake_ptr, std::slice::from_ref(arg))
                .expect_err("DirectPassArray Method must reject array(array(i32))");
            assert_eq!(err.code(), E_INVALIDARG);

            let err = direct_pass_nested_prep
                .call_dynamic(&table, fake_ptr, std::slice::from_ref(arg))
                .expect_err("DirectPassArray PreparedMethod must reject array(array(i32))");
            assert_eq!(err.code(), E_INVALIDARG);

            let err = libffi_pass_nested
                .call_dynamic(fake_ptr, &[WinRTValue::U32(0), arg.clone()])
                .expect_err("Libffi PassArray Method must reject array(array(i32))");
            assert_eq!(err.code(), E_INVALIDARG);

            let err = libffi_pass_nested_prep
                .call_dynamic(&table, fake_ptr, &[WinRTValue::U32(0), arg.clone()])
                .expect_err("Libffi PassArray PreparedMethod must reject array(array(i32))");
            assert_eq!(err.code(), E_INVALIDARG);
        }

        // Passing ArrayData::empty(bad_elem) to a valid Object[] PassArray or FillArray must
        // also fail cleanly with E_INVALIDARG across every malformed element kind.
        let pass_obj_arr = AbiMethodSignature::new(&table)
            .add_in_type(ParameterType::winrt(table.array(&table.object())))
            .build(SLOT_DIRECT_PASS_0OUT);
        let fill_obj_arr = AbiMethodSignature::new(&table)
            .add_out_fill_type(ParameterType::winrt(table.array(&table.object())))
            .build(SLOT_DIRECT_FILL);
        for bad_elem in [
            &i32_arr,
            &bad_param_ty,
            &zero_iface_ty,
            &bad_field_struct_ty,
        ] {
            let bad_empty = WinRTValue::Array(crate::array::ArrayData::empty(bad_elem.clone()));
            assert_eq!(
                pass_obj_arr
                    .call_dynamic(fake_ptr, std::slice::from_ref(&bad_empty))
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                fill_obj_arr
                    .call_dynamic(fake_ptr, std::slice::from_ref(&bad_empty))
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
        }

        // Helper asserting every FillArray, PassArray, and ReceiveArray strategy (Direct and
        // Libffi, Method and PreparedMethod) rejects `bad_elem` with E_INVALIDARG without
        // invoking any native vtable slot.
        let assert_all_array_paths_reject = |bad_elem: &TypeHandle| {
            let bad_arr_ty = table.array(bad_elem);
            let empty_bad = WinRTValue::Array(crate::array::ArrayData::empty(bad_elem.clone()));

            // FillArray: DirectFillArray + Direct1InFillArray + Libffi, Method + PreparedMethod.
            let m_fill = AbiMethodSignature::new(&table)
                .add_out_fill_type(ParameterType::winrt(bad_arr_ty.clone()))
                .build(SLOT_DIRECT_FILL);
            assert!(matches!(m_fill.strategy.0, CallStrategy::DirectFillArray));
            let m_fill_prep = AbiMethodSignature::new(&table)
                .add_out_fill_type(ParameterType::winrt(bad_arr_ty.clone()))
                .build_prepared(SLOT_DIRECT_FILL);
            assert!(matches!(
                m_fill_prep.strategy.0,
                CallStrategy::DirectFillArray
            ));
            let m_1in_fill = AbiMethodSignature::new(&table)
                .add_in_type(ParameterType::winrt(table.u32_type()))
                .add_out_fill_type(ParameterType::winrt(bad_arr_ty.clone()))
                .build(SLOT_DIRECT_1IN_FILL);
            assert!(matches!(
                m_1in_fill.strategy.0,
                CallStrategy::Direct1InFillArray
            ));
            let m_1in_fill_prep = AbiMethodSignature::new(&table)
                .add_in_type(ParameterType::winrt(table.u32_type()))
                .add_out_fill_type(ParameterType::winrt(bad_arr_ty.clone()))
                .build_prepared(SLOT_DIRECT_1IN_FILL);
            assert!(matches!(
                m_1in_fill_prep.strategy.0,
                CallStrategy::Direct1InFillArray
            ));
            let libffi_fill = AbiMethodSignature::new(&table)
                .add_in_type(ParameterType::winrt(table.u32_type()))
                .add_out_fill_type(ParameterType::winrt(bad_arr_ty.clone()))
                .add_out_type(ParameterType::winrt(table.u32_type()))
                .build(SLOT_LIBFFI_FILL);
            assert!(matches!(libffi_fill.strategy.0, CallStrategy::Libffi(_)));
            let libffi_fill_prep = AbiMethodSignature::new(&table)
                .add_in_type(ParameterType::winrt(table.u32_type()))
                .add_out_fill_type(ParameterType::winrt(bad_arr_ty.clone()))
                .add_out_type(ParameterType::winrt(table.u32_type()))
                .build_prepared(SLOT_LIBFFI_FILL);
            assert!(matches!(
                libffi_fill_prep.strategy.0,
                CallStrategy::Libffi(_)
            ));
            assert_eq!(
                m_fill
                    .call_dynamic(fake_ptr, std::slice::from_ref(&empty_bad))
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                m_fill_prep
                    .call_dynamic(&table, fake_ptr, std::slice::from_ref(&empty_bad))
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                m_1in_fill
                    .call_dynamic(fake_ptr, &[WinRTValue::U32(0), empty_bad.clone()])
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                m_1in_fill_prep
                    .call_dynamic(&table, fake_ptr, &[WinRTValue::U32(0), empty_bad.clone()])
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                libffi_fill
                    .call_dynamic(fake_ptr, &[WinRTValue::U32(0), empty_bad.clone()])
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                libffi_fill_prep
                    .call_dynamic(&table, fake_ptr, &[WinRTValue::U32(0), empty_bad.clone()])
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );

            // PassArray: DirectPassArray0Out + DirectPassArray1Out + Libffi, Method + PreparedMethod.
            let m_pass = AbiMethodSignature::new(&table)
                .add_in_type(ParameterType::winrt(bad_arr_ty.clone()))
                .build(SLOT_DIRECT_PASS_0OUT);
            assert!(matches!(
                m_pass.strategy.0,
                CallStrategy::DirectPassArray0Out
            ));
            let m_pass_prep = AbiMethodSignature::new(&table)
                .add_in_type(ParameterType::winrt(bad_arr_ty.clone()))
                .build_prepared(SLOT_DIRECT_PASS_0OUT);
            let m_pass_1out = AbiMethodSignature::new(&table)
                .add_in_type(ParameterType::winrt(bad_arr_ty.clone()))
                .add_out_type(ParameterType::winrt(table.u32_type()))
                .build(SLOT_DIRECT_PASS_1OUT);
            assert!(matches!(
                m_pass_1out.strategy.0,
                CallStrategy::DirectPassArray1Out
            ));
            let m_pass_1out_prep = AbiMethodSignature::new(&table)
                .add_in_type(ParameterType::winrt(bad_arr_ty.clone()))
                .add_out_type(ParameterType::winrt(table.u32_type()))
                .build_prepared(SLOT_DIRECT_PASS_1OUT);
            let libffi_pass = AbiMethodSignature::new(&table)
                .add_in_type(ParameterType::winrt(table.u32_type()))
                .add_in_type(ParameterType::winrt(bad_arr_ty.clone()))
                .build(SLOT_LIBFFI_PASS);
            assert!(matches!(libffi_pass.strategy.0, CallStrategy::Libffi(_)));
            let libffi_pass_prep = AbiMethodSignature::new(&table)
                .add_in_type(ParameterType::winrt(table.u32_type()))
                .add_in_type(ParameterType::winrt(bad_arr_ty.clone()))
                .build_prepared(SLOT_LIBFFI_PASS);
            assert_eq!(
                m_pass
                    .call_dynamic(fake_ptr, std::slice::from_ref(&empty_bad))
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                m_pass_prep
                    .call_dynamic(&table, fake_ptr, std::slice::from_ref(&empty_bad))
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                m_pass_1out
                    .call_dynamic(fake_ptr, std::slice::from_ref(&empty_bad))
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                m_pass_1out_prep
                    .call_dynamic(&table, fake_ptr, std::slice::from_ref(&empty_bad))
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                libffi_pass
                    .call_dynamic(fake_ptr, &[WinRTValue::U32(0), empty_bad.clone()])
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                libffi_pass_prep
                    .call_dynamic(&table, fake_ptr, &[WinRTValue::U32(0), empty_bad])
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );

            // ReceiveArray: DirectReceiveArray + Libffi, Method + PreparedMethod,
            // both call_dynamic and call_dynamic_single.
            let direct_recv = AbiMethodSignature::new(&table)
                .add_out_type(ParameterType::winrt(bad_arr_ty.clone()))
                .build(SLOT_DIRECT_RECV);
            assert!(matches!(
                direct_recv.strategy.0,
                CallStrategy::DirectReceiveArray
            ));
            let direct_recv_prep = AbiMethodSignature::new(&table)
                .add_out_type(ParameterType::winrt(bad_arr_ty.clone()))
                .build_prepared(SLOT_DIRECT_RECV);
            assert!(matches!(
                direct_recv_prep.strategy.0,
                CallStrategy::DirectReceiveArray
            ));
            let libffi_recv = AbiMethodSignature::new(&table)
                .add_in_type(ParameterType::winrt(table.u32_type()))
                .add_out_type(ParameterType::winrt(bad_arr_ty.clone()))
                .build(SLOT_LIBFFI_RECV);
            assert!(matches!(libffi_recv.strategy.0, CallStrategy::Libffi(_)));
            let libffi_recv_prep = AbiMethodSignature::new(&table)
                .add_in_type(ParameterType::winrt(table.u32_type()))
                .add_out_type(ParameterType::winrt(bad_arr_ty))
                .build_prepared(SLOT_LIBFFI_RECV);
            assert!(matches!(
                libffi_recv_prep.strategy.0,
                CallStrategy::Libffi(_)
            ));

            assert_eq!(
                direct_recv.call_dynamic(fake_ptr, &[]).unwrap_err().code(),
                E_INVALIDARG
            );
            assert_eq!(
                direct_recv
                    .call_dynamic_single(fake_ptr, &[])
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                direct_recv_prep
                    .call_dynamic(&table, fake_ptr, &[])
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                direct_recv_prep
                    .call_dynamic_single(&table, fake_ptr, &[])
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                libffi_recv
                    .call_dynamic(fake_ptr, &[WinRTValue::U32(0)])
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                libffi_recv
                    .call_dynamic_single(fake_ptr, &[WinRTValue::U32(0)])
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                libffi_recv_prep
                    .call_dynamic(&table, fake_ptr, &[WinRTValue::U32(0)])
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                libffi_recv_prep
                    .call_dynamic_single(&table, fake_ptr, &[WinRTValue::U32(0)])
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
        };

        // 4. All non-array-element ABI kinds (nested Array, Generic, OutValue, ArrayOfIUnknown,
        //    empty Struct, malformed Parameterized, zero-IID Interface/Delegate/RuntimeClass, and
        //    structs recursively containing any invalid field) must fail closed with E_INVALIDARG.
        for bad_elem in [
            i32_arr,
            generic_ty,
            out_val_ty,
            arr_iunk_ty,
            empty_struct_ty,
            bad_param_ty,
            zero_iface_ty,
            zero_delegate_ty,
            zero_rc_ty,
            bad_field_struct_ty,
            zero_iid_field_struct_ty,
            nested_empty_struct_ty,
            nested_bad_field_struct_ty,
        ] {
            assert_all_array_paths_reject(&bad_elem);
        }

        // No native vtable slot was ever invoked for any rejected signature/argument.
        assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn iid_cache_warming_never_bypasses_array_element_validation() {
        use std::ffi::c_void;
        use windows_core::HRESULT;

        const E_INVALIDARG: HRESULT = HRESULT(0x80070057u32 as i32);

        const SLOT_DIRECT_RECV: usize = 0;
        const SLOT_LIBFFI_RECV: usize = 1;
        const SLOT_DIRECT_PASS_0OUT: usize = 2;
        const SLOT_DIRECT_PASS_1OUT: usize = 3;
        const SLOT_LIBFFI_PASS: usize = 4;
        const SLOT_DIRECT_FILL: usize = 5;
        const SLOT_DIRECT_1IN_FILL: usize = 6;
        const SLOT_LIBFFI_FILL: usize = 7;

        unsafe extern "system" fn never_run_direct_recv(
            this: *mut c_void,
            out_len: *mut u32,
            out_data: *mut *mut c_void,
        ) -> HRESULT {
            let object = unsafe { &*(this as *const FakeComObject) };
            object.calls.fetch_add(1, Ordering::SeqCst);
            if !out_len.is_null() {
                unsafe { *out_len = 0 };
            }
            if !out_data.is_null() {
                unsafe { *out_data = std::ptr::null_mut() };
            }
            HRESULT(0)
        }

        unsafe extern "system" fn never_run_libffi_recv(
            this: *mut c_void,
            _tag: u32,
            out_len: *mut u32,
            out_data: *mut *mut c_void,
        ) -> HRESULT {
            let object = unsafe { &*(this as *const FakeComObject) };
            object.calls.fetch_add(1, Ordering::SeqCst);
            if !out_len.is_null() {
                unsafe { *out_len = 0 };
            }
            if !out_data.is_null() {
                unsafe { *out_data = std::ptr::null_mut() };
            }
            HRESULT(0)
        }

        unsafe extern "system" fn never_run_direct_pass_0out(
            this: *mut c_void,
            _len: u32,
            _data: *const c_void,
        ) -> HRESULT {
            let object = unsafe { &*(this as *const FakeComObject) };
            object.calls.fetch_add(1, Ordering::SeqCst);
            HRESULT(0)
        }

        unsafe extern "system" fn never_run_direct_pass_1out(
            this: *mut c_void,
            _len: u32,
            _data: *const c_void,
            out: *mut u32,
        ) -> HRESULT {
            let object = unsafe { &*(this as *const FakeComObject) };
            object.calls.fetch_add(1, Ordering::SeqCst);
            if !out.is_null() {
                unsafe { *out = 0 };
            }
            HRESULT(0)
        }

        unsafe extern "system" fn never_run_libffi_pass(
            this: *mut c_void,
            _tag: u32,
            _len: u32,
            _data: *const c_void,
        ) -> HRESULT {
            let object = unsafe { &*(this as *const FakeComObject) };
            object.calls.fetch_add(1, Ordering::SeqCst);
            HRESULT(0)
        }

        unsafe extern "system" fn never_run_direct_fill(
            this: *mut c_void,
            _cap: u32,
            _items: *mut c_void,
        ) -> HRESULT {
            let object = unsafe { &*(this as *const FakeComObject) };
            object.calls.fetch_add(1, Ordering::SeqCst);
            HRESULT(0)
        }

        unsafe extern "system" fn never_run_direct_1in_fill(
            this: *mut c_void,
            _tag: u32,
            _cap: u32,
            _items: *mut c_void,
        ) -> HRESULT {
            let object = unsafe { &*(this as *const FakeComObject) };
            object.calls.fetch_add(1, Ordering::SeqCst);
            HRESULT(0)
        }

        unsafe extern "system" fn never_run_libffi_fill(
            this: *mut c_void,
            _start: u32,
            _cap: u32,
            _items: *mut c_void,
            actual: *mut u32,
        ) -> HRESULT {
            let object = unsafe { &*(this as *const FakeComObject) };
            object.calls.fetch_add(1, Ordering::SeqCst);
            if !actual.is_null() {
                unsafe { *actual = 0 };
            }
            HRESULT(0)
        }

        let vtbl = Box::new([
            never_run_direct_recv as *mut c_void,
            never_run_libffi_recv as *mut c_void,
            never_run_direct_pass_0out as *mut c_void,
            never_run_direct_pass_1out as *mut c_void,
            never_run_libffi_pass as *mut c_void,
            never_run_direct_fill as *mut c_void,
            never_run_direct_1in_fill as *mut c_void,
            never_run_libffi_fill as *mut c_void,
        ]);
        let mut fake = FakeComObject {
            vtable: vtbl.as_ptr(),
            calls: AtomicU32::new(0),
        };
        let fake_ptr = (&mut fake as *mut FakeComObject).cast();

        let table = MetadataTable::new();
        let generic_ivector = table.generic(crate::metadata_table::IVECTOR, 1);

        let open_generic_param =
            table.parameterized(&generic_ivector, std::slice::from_ref(&generic_ivector));
        let wrong_arity_param =
            table.parameterized(&generic_ivector, &[table.i32_type(), table.i32_type()]);
        let zero_arity_param = table.parameterized(&generic_ivector, &[]);
        // Host-shaped wrong-arity built-in PIIDs where declared arity == supplied args.len()
        // (matching Python/JS `parameterized(piid, args)`) plus interface-base spelling and
        // struct-nested form.
        let host_ivector_2arg = table.parameterized(
            &table.generic(crate::metadata_table::IVECTOR, 2),
            &[table.i32_type(), table.u32_type()],
        );
        let iface_ivector_2arg = table.parameterized(
            &table.interface(crate::metadata_table::IVECTOR),
            &[table.i32_type(), table.u32_type()],
        );
        let host_imap_1arg = table.parameterized(
            &table.generic(crate::metadata_table::IMAP, 1),
            &[table.i32_type()],
        );
        let struct_with_imap_1arg = table.struct_type(
            "Test.StructWithHostImap1Arg",
            std::slice::from_ref(&host_imap_1arg),
        );
        let host_iref_2arg = table.parameterized(
            &table.generic(crate::metadata_table::IREFERENCE, 2),
            &[table.i32_type(), table.u32_type()],
        );
        let host_async_action_1arg = table.parameterized(
            &table.generic(crate::metadata_table::IASYNC_ACTION, 1),
            &[table.i32_type()],
        );
        let nested_wrap1 =
            table.parameterized(&generic_ivector, std::slice::from_ref(&host_ivector_2arg));
        let nested_wrap2 =
            table.parameterized(&generic_ivector, std::slice::from_ref(&nested_wrap1));
        let async_nested_bad = table.async_operation(&nested_wrap1);
        let invalid_base_param = table.parameterized(&table.i32_type(), &[table.i32_type()]);
        let open_async_op = table.async_operation(&generic_ivector);
        let open_async_action_prog = table.async_action_with_progress(&generic_ivector);
        let open_async_op_prog =
            table.async_operation_with_progress(&table.i32_type(), &generic_ivector);
        let open_rc = table.runtime_class("Test.OpenRc".into(), &open_generic_param);
        let struct_with_open_param = table.struct_type(
            "Test.StructWithOpenParam",
            std::slice::from_ref(&open_generic_param),
        );

        let build_bundle = |elem: &TypeHandle| {
            let arr_ty = table.array(elem);
            let direct_recv = AbiMethodSignature::new(&table)
                .add_out_type(ParameterType::winrt(arr_ty.clone()))
                .build(SLOT_DIRECT_RECV);
            let direct_recv_prep = AbiMethodSignature::new(&table)
                .add_out_type(ParameterType::winrt(arr_ty.clone()))
                .build_prepared(SLOT_DIRECT_RECV);
            let libffi_recv = AbiMethodSignature::new(&table)
                .add_in_type(ParameterType::winrt(table.u32_type()))
                .add_out_type(ParameterType::winrt(arr_ty.clone()))
                .build(SLOT_LIBFFI_RECV);
            let libffi_recv_prep = AbiMethodSignature::new(&table)
                .add_in_type(ParameterType::winrt(table.u32_type()))
                .add_out_type(ParameterType::winrt(arr_ty.clone()))
                .build_prepared(SLOT_LIBFFI_RECV);
            let direct_pass = AbiMethodSignature::new(&table)
                .add_in_type(ParameterType::winrt(arr_ty.clone()))
                .build(SLOT_DIRECT_PASS_0OUT);
            let direct_pass_prep = AbiMethodSignature::new(&table)
                .add_in_type(ParameterType::winrt(arr_ty.clone()))
                .build_prepared(SLOT_DIRECT_PASS_0OUT);
            let direct_pass_1out = AbiMethodSignature::new(&table)
                .add_in_type(ParameterType::winrt(arr_ty.clone()))
                .add_out_type(ParameterType::winrt(table.u32_type()))
                .build(SLOT_DIRECT_PASS_1OUT);
            let direct_pass_1out_prep = AbiMethodSignature::new(&table)
                .add_in_type(ParameterType::winrt(arr_ty.clone()))
                .add_out_type(ParameterType::winrt(table.u32_type()))
                .build_prepared(SLOT_DIRECT_PASS_1OUT);
            let libffi_pass = AbiMethodSignature::new(&table)
                .add_in_type(ParameterType::winrt(table.u32_type()))
                .add_in_type(ParameterType::winrt(arr_ty.clone()))
                .build(SLOT_LIBFFI_PASS);
            let libffi_pass_prep = AbiMethodSignature::new(&table)
                .add_in_type(ParameterType::winrt(table.u32_type()))
                .add_in_type(ParameterType::winrt(arr_ty.clone()))
                .build_prepared(SLOT_LIBFFI_PASS);
            let direct_fill = AbiMethodSignature::new(&table)
                .add_out_fill_type(ParameterType::winrt(arr_ty.clone()))
                .build(SLOT_DIRECT_FILL);
            let direct_fill_prep = AbiMethodSignature::new(&table)
                .add_out_fill_type(ParameterType::winrt(arr_ty.clone()))
                .build_prepared(SLOT_DIRECT_FILL);
            let direct_1in_fill = AbiMethodSignature::new(&table)
                .add_in_type(ParameterType::winrt(table.u32_type()))
                .add_out_fill_type(ParameterType::winrt(arr_ty.clone()))
                .build(SLOT_DIRECT_1IN_FILL);
            let direct_1in_fill_prep = AbiMethodSignature::new(&table)
                .add_in_type(ParameterType::winrt(table.u32_type()))
                .add_out_fill_type(ParameterType::winrt(arr_ty.clone()))
                .build_prepared(SLOT_DIRECT_1IN_FILL);
            let libffi_fill = AbiMethodSignature::new(&table)
                .add_in_type(ParameterType::winrt(table.u32_type()))
                .add_out_fill_type(ParameterType::winrt(arr_ty.clone()))
                .add_out_type(ParameterType::winrt(table.u32_type()))
                .build(SLOT_LIBFFI_FILL);
            let libffi_fill_prep = AbiMethodSignature::new(&table)
                .add_in_type(ParameterType::winrt(table.u32_type()))
                .add_out_fill_type(ParameterType::winrt(arr_ty))
                .add_out_type(ParameterType::winrt(table.u32_type()))
                .build_prepared(SLOT_LIBFFI_FILL);
            (
                direct_recv,
                direct_recv_prep,
                libffi_recv,
                libffi_recv_prep,
                direct_pass,
                direct_pass_prep,
                direct_pass_1out,
                direct_pass_1out_prep,
                libffi_pass,
                libffi_pass_prep,
                direct_fill,
                direct_fill_prep,
                direct_1in_fill,
                direct_1in_fill_prep,
                libffi_fill,
                libffi_fill_prep,
            )
        };

        let assert_bundle_rejects = |elem: &TypeHandle,
                                     bundle: &(
            Method,
            Arc<PreparedMethod>,
            Method,
            Arc<PreparedMethod>,
            Method,
            Arc<PreparedMethod>,
            Method,
            Arc<PreparedMethod>,
            Method,
            Arc<PreparedMethod>,
            Method,
            Arc<PreparedMethod>,
            Method,
            Arc<PreparedMethod>,
            Method,
            Arc<PreparedMethod>,
        )| {
            let empty_arr = WinRTValue::Array(crate::array::ArrayData::empty(elem.clone()));
            assert_eq!(
                bundle.0.call_dynamic(fake_ptr, &[]).unwrap_err().code(),
                E_INVALIDARG
            );
            assert_eq!(
                bundle
                    .0
                    .call_dynamic_single(fake_ptr, &[])
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                bundle
                    .1
                    .call_dynamic(&table, fake_ptr, &[])
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                bundle
                    .1
                    .call_dynamic_single(&table, fake_ptr, &[])
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                bundle
                    .2
                    .call_dynamic(fake_ptr, &[WinRTValue::U32(0)])
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                bundle
                    .3
                    .call_dynamic(&table, fake_ptr, &[WinRTValue::U32(0)])
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                bundle
                    .4
                    .call_dynamic(fake_ptr, std::slice::from_ref(&empty_arr))
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                bundle
                    .5
                    .call_dynamic(&table, fake_ptr, std::slice::from_ref(&empty_arr))
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                bundle
                    .6
                    .call_dynamic(fake_ptr, std::slice::from_ref(&empty_arr))
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                bundle
                    .7
                    .call_dynamic(&table, fake_ptr, std::slice::from_ref(&empty_arr))
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                bundle
                    .8
                    .call_dynamic(fake_ptr, &[WinRTValue::U32(0), empty_arr.clone()])
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                bundle
                    .9
                    .call_dynamic(&table, fake_ptr, &[WinRTValue::U32(0), empty_arr.clone()])
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                bundle
                    .10
                    .call_dynamic(fake_ptr, std::slice::from_ref(&empty_arr))
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                bundle
                    .11
                    .call_dynamic(&table, fake_ptr, std::slice::from_ref(&empty_arr))
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                bundle
                    .12
                    .call_dynamic(fake_ptr, &[WinRTValue::U32(0), empty_arr.clone()])
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                bundle
                    .13
                    .call_dynamic(&table, fake_ptr, &[WinRTValue::U32(0), empty_arr.clone()])
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                bundle
                    .14
                    .call_dynamic(fake_ptr, &[WinRTValue::U32(0), empty_arr.clone()])
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                bundle
                    .15
                    .call_dynamic(&table, fake_ptr, &[WinRTValue::U32(0), empty_arr])
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
        };

        for (elem, warm_target, expect_legacy_iid) in [
            (&open_generic_param, &open_generic_param, true),
            (&wrong_arity_param, &wrong_arity_param, true),
            (&zero_arity_param, &zero_arity_param, true),
            (&host_ivector_2arg, &host_ivector_2arg, true),
            (&iface_ivector_2arg, &iface_ivector_2arg, true),
            (&host_imap_1arg, &host_imap_1arg, true),
            (&struct_with_imap_1arg, &host_imap_1arg, true),
            (&host_iref_2arg, &host_iref_2arg, true),
            (&host_async_action_1arg, &host_async_action_1arg, true),
            (&nested_wrap1, &nested_wrap1, true),
            (&nested_wrap2, &nested_wrap2, true),
            (&async_nested_bad, &async_nested_bad, true),
            (&invalid_base_param, &invalid_base_param, false),
            (&open_async_op, &open_async_op, true),
            (&open_async_action_prog, &open_async_action_prog, true),
            (&open_async_op_prog, &open_async_op_prog, true),
            (&open_rc, &open_rc, true),
            (&struct_with_open_param, &open_generic_param, true),
        ] {
            let bundle_before = build_bundle(elem);
            assert_eq!(table.try_iid_kind_pure(elem.kind()), None);
            assert_bundle_rejects(elem, &bundle_before);

            // Warm legacy permissive `.iid()` (must NEVER panic and must NOT poison caches).
            assert_eq!(warm_target.iid().is_some(), expect_legacy_iid);
            assert_eq!(table.try_iid_kind_pure(elem.kind()), None);

            // Re-run the EXACT SAME built/prepared signatures after `.iid()` warming.
            assert_bundle_rejects(elem, &bundle_before);

            // Newly built/prepared signatures after `.iid()` warming must also reject.
            let bundle_after = build_bundle(elem);
            assert_bundle_rejects(elem, &bundle_after);
        }

        assert_eq!(fake.calls.load(Ordering::SeqCst), 0);

        // Positive controls: valid built-in generics (IVector<i32>, IMap<HSTRING, i32>,
        // IReference<i32>) and third-party custom generic PIIDs with matching declared arity
        // remain accepted across DirectReceiveArray, Libffi ReceiveArray, PassArray, and FillArray.
        let mut ok_fake = FakeComObject {
            vtable: vtbl.as_ptr(),
            calls: AtomicU32::new(0),
        };
        let ok_ptr = (&mut ok_fake as *mut FakeComObject).cast();

        let valid_ivector_i32 = table.parameterized(
            &table.generic(crate::metadata_table::IVECTOR, 1),
            &[table.i32_type()],
        );
        let valid_imap_str_i32 = table.parameterized(
            &table.generic(crate::metadata_table::IMAP, 2),
            &[table.hstring(), table.i32_type()],
        );
        let valid_iref_i32 = table.parameterized(
            &table.generic(crate::metadata_table::IREFERENCE, 1),
            &[table.i32_type()],
        );
        let custom_piid = windows_core::GUID::from_u128(0xdead_beef_cafe_1234_5678_90ab_cdef_0123);
        let valid_custom_2arg = table.parameterized(
            &table.generic(custom_piid, 2),
            &[table.i32_type(), table.u32_type()],
        );

        let mut expected_ok_calls = 0u32;
        for valid_elem in [
            &valid_ivector_i32,
            &valid_imap_str_i32,
            &valid_iref_i32,
            &valid_custom_2arg,
        ] {
            assert!(table.try_iid_kind_pure(valid_elem.kind()).is_some());
            assert_eq!(
                validate_array_element_type(valid_elem, "ReceiveArray").unwrap(),
                std::mem::size_of::<*mut c_void>()
            );
            let bundle = build_bundle(valid_elem);
            let empty_arr = WinRTValue::Array(crate::array::ArrayData::empty(valid_elem.clone()));

            // DirectReceiveArray, Libffi ReceiveArray, DirectPassArray0Out, DirectFillArray.
            assert!(bundle.0.call_dynamic(ok_ptr, &[]).is_ok());
            assert!(bundle.2.call_dynamic(ok_ptr, &[WinRTValue::U32(0)]).is_ok());
            assert!(
                bundle
                    .4
                    .call_dynamic(ok_ptr, std::slice::from_ref(&empty_arr))
                    .is_ok()
            );
            assert!(
                bundle
                    .10
                    .call_dynamic(ok_ptr, std::slice::from_ref(&empty_arr))
                    .is_ok()
            );
            expected_ok_calls += 4;
        }
        assert_eq!(ok_fake.calls.load(Ordering::SeqCst), expected_ok_calls);
        assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
    }
}
