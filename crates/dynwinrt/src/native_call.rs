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
    DeleteObject,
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
            Self::DeleteObject => {
                unsafe {
                    let _ = crate::system_helpers::GdiObjectDeleter::prepared().delete(
                        windows::Win32::Graphics::Gdi::HGDIOBJ(
                            std::ptr::with_exposed_provenance_mut(ptr.addr()),
                        ),
                    );
                };
            }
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

    pub(crate) fn is_hstring(&self) -> bool {
        matches!(self, Self::WinRT(typ) if matches!(typ.kind(), TypeKind::HString))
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
        ) || matches!(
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
                        | TypeKind::Struct(_)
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
        // `call.rs` captures `val.as_ptr()` before moving `val` into `struct_out_values`,
        // so `Libffi` struct output slots require move-stable heap storage.
        crate::metadata_table::ValueTypeData::new_heap_backed(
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
    InOut,
    /// FillArray: caller allocates buffer, callee fills it.
    /// ABI expands to 2 params: (u32 capacity, T* items).
    OutFillArray,
}

#[derive(Debug, Clone)]
pub struct Parameter {
    pub(crate) typ: ParameterType,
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
            ParamKind::In | ParamKind::OptionalOut | ParamKind::InOut
        )
    }

    pub fn is_out(&self) -> bool {
        matches!(
            self.kind,
            ParamKind::Out | ParamKind::OptionalOut | ParamKind::InOut | ParamKind::OutFillArray
        )
    }

    pub fn is_in_out(&self) -> bool {
        self.kind == ParamKind::InOut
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
        self.add_in_out_type_with_cleanup(typ, cleanup)
    }

    pub(crate) fn add_in_out_type_with_cleanup(
        mut self,
        typ: ParameterType,
        output_cleanup: OutputCleanup,
    ) -> Self {
        assert!(
            typ.supports_in_out(),
            "in/out currently supports native scalars, pointers, enums, and structs"
        );
        let input_index = self.input_count;
        self.input_count += 1;
        let expected_iid = typ.as_winrt().and_then(try_expected_object_iid);
        self.parameters.push(Parameter {
            kind: ParamKind::InOut,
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

        // Check if the single in-param (if any) is a simple non-HString, non-Struct type
        let simple_in = !has_complex_param && in_count == 1 && {
            let in_param = self.parameters.iter().find(|p| p.is_input()).unwrap();
            !in_param.typ.is_hstring()
        };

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
        if returns_hresult && !has_complex_param && in_count == 0 && self.out_count == 1 {
            CallStrategy::Direct0In1Out
        } else if returns_hresult && !has_complex_param && in_count == 0 && self.out_count == 0 {
            CallStrategy::Direct0In0Out
        } else if returns_hresult && simple_in && self.out_count == 0 {
            CallStrategy::Direct1In0Out
        } else if returns_hresult && simple_in && self.out_count == 1 {
            CallStrategy::Direct1In1Out
        // ReceiveArray only: fn(this, *mut u32, *mut *mut c_void) -> HRESULT
        } else if returns_hresult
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
            && scalar_in_count == 0
            && array_in_count == 1
            && array_out_count == 0
            && fill_out_count == 0
            && scalar_out_count == 1
        {
            CallStrategy::DirectPassArray1Out
        // FillArray only: fn(this, u32, *mut u8, *mut u32) -> HRESULT
        } else if returns_hresult
            && scalar_in_count == 0
            && array_in_count == 0
            && fill_out_count == 1
            && array_out_count == 0
            && scalar_out_count == 0
        {
            CallStrategy::DirectFillArray
        // 1 scalar in + FillArray: fn(this, val, u32, *mut u8, *mut u32) -> HRESULT
        } else if returns_hresult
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
            if !in_param.typ.is_hstring() && !in_param.typ.is_struct() {
                CallStrategy::Direct1InFillArray
            } else {
                CallStrategy::Libffi(system_cif(types, self.return_kind.libffi_type()))
            }
        } else {
            CallStrategy::Libffi(system_cif(types, self.return_kind.libffi_type()))
        }
    }

    pub(crate) fn build(self, index: usize) -> Method {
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
    pub(crate) fn build_prepared(self, index: usize) -> Arc<PreparedMethod> {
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
            ParamKind::InOut => signature.add_in_out_type_with_cleanup(typ, cleanup),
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
    /// 0 in + 0 out: fn(this) -> HRESULT.
    Direct0In0Out,
    /// 0 in + 1 out (getter): fn(this, out) -> HRESULT.
    Direct0In1Out,
    /// 1 in + 0 out (setter, non-HString): fn(this, val) -> HRESULT.
    Direct1In0Out,
    /// 1 in + 1 out (factory/query, non-HString in): fn(this, val, out) -> HRESULT.
    Direct1In1Out,
    /// ReceiveArray: fn(this, *mut u32, *mut *mut c_void) -> HRESULT.
    DirectReceiveArray,
    /// PassArray + 0 out: fn(this, u32, *const u8) -> HRESULT.
    DirectPassArray0Out,
    /// PassArray + 1 out: fn(this, u32, *const u8, out) -> HRESULT.
    DirectPassArray1Out,
    /// FillArray only: fn(this, u32, *mut u8) -> HRESULT.
    DirectFillArray,
    /// 1 scalar in + FillArray: fn(this, val, u32, *mut u8) -> HRESULT.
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
    needs_gdi_cleanup: bool,
    com_error_info: bool,
}

fn try_expected_object_iid(typ: &TypeHandle) -> Option<GUID> {
    match typ.kind() {
        TypeKind::Object => Some(IInspectable::IID),
        TypeKind::Interface(iid) | TypeKind::Delegate(iid) => Some(iid),
        TypeKind::IAsyncAction => Some(crate::metadata_table::IASYNC_ACTION),
        TypeKind::RuntimeClass(_)
        | TypeKind::Parameterized(_)
        | TypeKind::IAsyncActionWithProgress(_)
        | TypeKind::IAsyncOperation(_)
        | TypeKind::IAsyncOperationWithProgress(_) => {
            typ.table().try_iid_kind(typ.kind()).ok().flatten()
        }
        _ => None,
    }
}

fn expected_object_iid(typ: &TypeHandle) -> Option<GUID> {
    match typ.kind() {
        TypeKind::Object => Some(IInspectable::IID),
        TypeKind::Interface(_)
        | TypeKind::Delegate(_)
        | TypeKind::RuntimeClass(_)
        | TypeKind::Parameterized(_)
        | TypeKind::IAsyncAction
        | TypeKind::IAsyncActionWithProgress(_)
        | TypeKind::IAsyncOperation(_)
        | TypeKind::IAsyncOperationWithProgress(_) => typ.iid(),
        _ => None,
    }
}

fn query_object_for_iid(
    iid: &GUID,
    expected_sig: impl FnOnce() -> String,
    value: &WinRTValue,
) -> windows_core::Result<Option<windows_core::IUnknown>> {
    // Null objects are always allowed (`WinRTValue::Null` projects as a null pointer).
    if value.is_null_object() {
        return Ok(None);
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
        WinRTValue::Object(object) if !object.as_raw().is_null() => unsafe {
            object.query(iid, &mut queried)
        },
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
    if hr.is_err() {
        if !queried.is_null() {
            unsafe { drop(windows_core::IUnknown::from_raw(queried)) };
        }
        hr.ok()?;
    }
    if queried.is_null() {
        return Err(windows_core::Error::from_hresult(windows_core::HRESULT(
            0x80004002u32 as i32,
        )));
    }
    Ok(Some(unsafe { windows_core::IUnknown::from_raw(queried) }))
}

fn coerce_input_object_with_iid(
    iid: &GUID,
    expected_sig: impl FnOnce() -> String,
    value: &WinRTValue,
) -> windows_core::Result<Option<WinRTValue>> {
    query_object_for_iid(iid, expected_sig, value).map(|obj| obj.map(WinRTValue::Object))
}

pub(crate) fn coerce_input_object(
    expected: &TypeHandle,
    value: &WinRTValue,
) -> windows_core::Result<Option<WinRTValue>> {
    let Some(iid) = expected_object_iid(expected) else {
        return Ok(None);
    };
    coerce_input_object_with_iid(&iid, || expected.signature_string(), value)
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
    let array = value.as_array().ok_or_else(|| {
        windows_core::Error::new(
            windows_core::HRESULT(0x80070057u32 as i32),
            &format!(
                "Expected array argument for {}, found {:?}",
                expected.signature_string(),
                value.get_type_kind()
            ),
        )
    })?;
    let object_iid = precomputed_element_iid.or_else(|| expected_object_iid(&element_type));
    let is_object_array = object_iid.is_some();
    let element_type_matches = array_element_types_match(&element_type, &array.element_type);
    if !is_object_array && !element_type_matches {
        return Err(windows_core::Error::new(
            windows_core::HRESULT(0x80070057u32 as i32),
            &format!(
                "Array element type mismatch: expected {}, received {}",
                element_type.signature_string(),
                array.element_type.signature_string(),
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
            coerce_input_object_with_iid(&element_iid, || element_type.signature_string(), &value)?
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
                expected.signature_string(),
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
                expected.signature_string(),
                expected.size_of(),
                expected.align_of(),
                actual.type_handle().signature_string(),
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
            expected.signature_string(),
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

pub(crate) fn validate_array_element(
    expected: &TypeHandle,
    value: &WinRTValue,
    index: usize,
) -> windows_core::Result<()> {
    if expected_object_iid(expected).is_some() {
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
                    expected.signature_string(),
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
                expected.signature_string(),
                value.get_type_kind()
            ),
        ));
    }

    Ok(())
}

struct InvocationArgs<'a> {
    original: &'a [WinRTValue],
    replacements: Option<Vec<Option<WinRTValue>>>,
}

impl<'a> InvocationArgs<'a> {
    fn new(original: &'a [WinRTValue]) -> Self {
        Self {
            original,
            replacements: None,
        }
    }

    fn replace(&mut self, index: usize, value: WinRTValue) {
        self.replacements.get_or_insert_with(|| {
            std::iter::repeat_with(|| None)
                .take(self.original.len())
                .collect()
        })[index] = Some(value);
    }
}

impl call::ArgumentList for InvocationArgs<'_> {
    fn get_value(&self, index: usize) -> &WinRTValue {
        self.replacements
            .as_ref()
            .and_then(|values| values[index].as_ref())
            .unwrap_or(&self.original[index])
    }
}

struct ComInvocationArgs<'a> {
    original: &'a [crate::com::Value],
    replacements: Option<Vec<Option<WinRTValue>>>,
}

impl<'a> ComInvocationArgs<'a> {
    fn new(original: &'a [crate::com::Value]) -> Self {
        Self {
            original,
            replacements: None,
        }
    }

    fn replace(&mut self, index: usize, value: WinRTValue) {
        self.replacements.get_or_insert_with(|| {
            std::iter::repeat_with(|| None)
                .take(self.original.len())
                .collect()
        })[index] = Some(value);
    }
}

impl call::ArgumentList for ComInvocationArgs<'_> {
    fn get_value(&self, index: usize) -> &WinRTValue {
        if let Some(value) = self
            .replacements
            .as_ref()
            .and_then(|values| values[index].as_ref())
        {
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
) -> windows_core::Result<WinRTValue> {
    let mut out: *mut std::ffi::c_void = std::ptr::null_mut();
    let hr = call::call_winrt_method_1(index, obj, &mut out as *mut _ as *mut std::ffi::c_void);
    if hr.is_err() {
        let err = com_error_info.then(|| crate::com::com_error_from_hresult(hr));
        if !out.is_null() {
            drop(unsafe { windows_core::IUnknown::from_raw(out) });
        }
        if let Some(err) = err {
            return Err(err);
        }
        hr.ok()?;
    }
    if out.is_null() {
        Ok(WinRTValue::Null)
    } else {
        Ok(WinRTValue::Object(unsafe {
            windows_core::IUnknown::from_raw(out)
        }))
    }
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
    let queried = query_object_for_iid(iid, expected_sig, value)?;
    let raw = queried
        .as_ref()
        .map_or(std::ptr::null_mut(), windows_core::Interface::as_raw);
    check_native_hresult(call::call_winrt_method_1(index, obj, raw), com_error_info)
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
    if hr.is_err() {
        let com_err = com_error_info.then(|| crate::com::com_error_from_hresult(hr));
        if !data_ptr.is_null() {
            unsafe {
                crate::array::free_cotaskmem_buffer(&elem_type, data_ptr, length as usize);
            }
        }
        if let Some(err) = com_err {
            return Err(err);
        }
        hr.ok()?;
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
    if hr.is_err() {
        let err = com_error_info.then(|| crate::com::com_error_from_hresult(hr));
        if let WinRTValue::RawPtr(ptr) = &mut out {
            unsafe { cleanup.cleanup(*ptr) };
            *ptr = std::ptr::null_mut();
        }
        if let Some(err) = err {
            return Err(err);
        }
        hr.ok()?;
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
    let capacity =
        u32::try_from(len).map_err(|_| invalid_argument("FillArray length exceeds UINT32_MAX"))?;
    let total_bytes = (capacity as usize)
        .checked_mul(elem_type.element_size())
        .ok_or_else(|| invalid_argument("FillArray byte length overflows usize"))?;
    let buffer_ptr = unsafe { windows::Win32::System::Com::CoTaskMemAlloc(total_bytes) as *mut u8 };
    assert!(!buffer_ptr.is_null(), "CoTaskMemAlloc failed for FillArray");
    unsafe { std::ptr::write_bytes(buffer_ptr, 0, total_bytes) };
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

fn unwrap_single_winrt_call_value(
    values: Vec<NativeCallValue>,
) -> windows_core::Result<Option<WinRTValue>> {
    match values.into_iter().next() {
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

impl Method {
    fn prepare_output_cleanup(&self) -> windows_core::Result<()> {
        if self.needs_gdi_cleanup {
            crate::system_helpers::GdiObjectDeleter::resolve()?;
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
        let needs_gdi_cleanup = info
            .parameters
            .iter()
            .any(|parameter| parameter.output_cleanup == OutputCleanup::DeleteObject)
            || matches!(
                info.return_kind,
                MethodReturn::Value {
                    cleanup: OutputCleanup::DeleteObject,
                    ..
                }
            );
        Self {
            info,
            strategy,
            needs_gdi_cleanup,
            com_error_info: false,
        }
    }

    fn check_hresult(&self, hr: windows_core::HRESULT) -> windows_core::Result<()> {
        if hr.is_ok() {
            Ok(())
        } else if self.com_error_info {
            Err(crate::com::com_error_from_hresult(hr))
        } else {
            hr.ok()
        }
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
        self.validate_fast_getter("get_object", |kind| {
            matches!(
                kind,
                TypeKind::Object
                    | TypeKind::Interface(_)
                    | TypeKind::Delegate(_)
                    | TypeKind::RuntimeClass(_)
                    | TypeKind::Parameterized(_)
            )
        })?;
        call_raw_getter_object(self.info.index, obj, self.com_error_info)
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
            .or_else(|| expected_object_iid(typ))
            .ok_or_else(|| {
                invalid_argument("set_object requires a COM interface parameter with a valid IID")
            })?;
        call_raw_setter_object(
            self.info.index,
            obj,
            &iid,
            || typ.signature_string(),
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
        for parameter in self.info.parameters.iter().filter(|p| p.is_input()) {
            let input_index = parameter.input_index.expect("input parameter index");
            let value = args.get_value(input_index);
            let coerced = if let Some(typ) = parameter.typ.as_winrt() {
                if typ.is_array() {
                    coerce_input_array(typ, value)?
                } else if let Some(iid) = parameter.expected_iid {
                    coerce_input_object_with_iid(&iid, || typ.signature_string(), value)?
                } else if typ.kind().is_com_pointer() {
                    coerce_input_object(typ, value)?
                } else {
                    let coerced = coerce_scalar_input(typ, value)?;
                    if parameter.is_in_out() && parameter.typ.is_struct() {
                        // `call.rs` clones `InOut` struct inputs and captures `val.as_ptr()`
                        // before pushing into `struct_out_values`, so stage a move-stable buffer.
                        let source = coerced.as_ref().unwrap_or(value);
                        Some(WinRTValue::Struct(
                            source
                                .as_struct()
                                .expect("validated struct input")
                                .clone_heap_backed_for_ffi(),
                        ))
                    } else {
                        coerced
                    }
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
        let mut mark_dispatched = || {
            self.prepare_output_cleanup()?;
            mark_dispatched
                .take()
                .expect("native dispatch marker must run exactly once")()
        };

        match &self.strategy.0 {
            CallStrategy::Direct0In0Out => {
                mark_dispatched()?;
                let hr = call::call_winrt_method_0(self.info.index, obj);
                self.check_hresult(hr)?;
                Ok(None)
            }
            CallStrategy::Direct0In1Out => {
                let param = &self.info.parameters[0];
                let mut out = param.typ.default_value();
                mark_dispatched()?;
                let hr = call::call_winrt_method_1(self.info.index, obj, out.out_ptr());
                if hr.is_err() {
                    let err = self
                        .com_error_info
                        .then(|| crate::com::com_error_from_hresult(hr));
                    if let WinRTValue::RawPtr(ptr) = &mut out {
                        unsafe { param.cleanup_failed_pointer(*ptr) };
                        *ptr = std::ptr::null_mut();
                    }
                    if let Some(err) = err {
                        return Err(err);
                    }
                    hr.ok()?;
                }
                if let WinRTValue::RawPtr(raw_ptr) = out {
                    out = param.typ.from_out(raw_ptr).map_err(|e| {
                        windows_core::Error::new(windows_core::HRESULT(-1), &format!("{:?}", e))
                    })?;
                }
                out.sanitize_null_object();
                Ok(Some(out))
            }
            CallStrategy::Direct1In0Out => {
                mark_dispatched()?;
                let hr = call::call_1in(self.info.index, obj, args.get_value(0));
                self.check_hresult(hr)?;
                Ok(None)
            }
            CallStrategy::Direct1In1Out => {
                let out_param = self.info.parameters.iter().find(|p| p.is_out()).unwrap();
                let mut out = out_param.typ.default_value();
                mark_dispatched()?;
                let hr =
                    call::call_1in_1out(self.info.index, obj, args.get_value(0), out.out_ptr());
                if hr.is_err() {
                    let err = self
                        .com_error_info
                        .then(|| crate::com::com_error_from_hresult(hr));
                    if let WinRTValue::RawPtr(ptr) = &mut out {
                        unsafe { out_param.cleanup_failed_pointer(*ptr) };
                        *ptr = std::ptr::null_mut();
                    }
                    if let Some(err) = err {
                        return Err(err);
                    }
                    hr.ok()?;
                }
                if let WinRTValue::RawPtr(raw_ptr) = out {
                    out = out_param.typ.from_out(raw_ptr).map_err(|e| {
                        windows_core::Error::new(windows_core::HRESULT(-1), &format!("{:?}", e))
                    })?;
                }
                out.sanitize_null_object();
                Ok(Some(out))
            }
            CallStrategy::DirectReceiveArray => call_direct_receive_array(
                self.info.index,
                obj,
                self.info.parameters[0].typ.array_element_type(),
                self.com_error_info,
                mark_dispatched,
            )
            .map(Some),
            CallStrategy::DirectPassArray0Out => {
                let in_param = self.info.parameters.iter().find(|p| p.is_input()).unwrap();
                let array_data = args.get_value(in_param.value_index).as_array().unwrap();
                call_direct_pass_array_0out(
                    self.info.index,
                    obj,
                    array_data,
                    self.com_error_info,
                    mark_dispatched,
                )?;
                Ok(None)
            }
            CallStrategy::DirectPassArray1Out => {
                let in_param = self.info.parameters.iter().find(|p| p.is_input()).unwrap();
                let out_param = self.info.parameters.iter().find(|p| p.is_out()).unwrap();
                let array_data = args.get_value(in_param.value_index).as_array().unwrap();
                call_direct_pass_array_1out(
                    self.info.index,
                    obj,
                    array_data,
                    out_param.typ.default_value(),
                    out_param.output_cleanup,
                    |raw_ptr| {
                        out_param.typ.from_out(raw_ptr).map_err(|e| {
                            windows_core::Error::new(windows_core::HRESULT(-1), format!("{:?}", e))
                        })
                    },
                    self.com_error_info,
                    mark_dispatched,
                )
                .map(Some)
            }
            CallStrategy::DirectFillArray => {
                let param = &self.info.parameters[0];
                assert!(
                    param
                        .input_index
                        .is_some_and(|index| args.get_value(index).as_array().is_some()),
                    "DirectFillArray requires a pre-allocated array argument with the desired capacity. \
                     Pass an ArrayData with the expected number of elements."
                );
                let len = args
                    .get_value(param.input_index.unwrap())
                    .as_array()
                    .unwrap()
                    .len();
                call_direct_fill_array(
                    self.info.index,
                    obj,
                    param.typ.array_element_type(),
                    len,
                    self.com_error_info,
                    mark_dispatched,
                )
                .map(Some)
            }
            CallStrategy::Direct1InFillArray => {
                let in_param = self.info.parameters.iter().find(|p| p.is_input()).unwrap();
                let fill_param = self
                    .info
                    .parameters
                    .iter()
                    .find(|p| p.is_fill_array())
                    .unwrap();
                let len = args
                    .get_value(fill_param.input_index.unwrap())
                    .as_array()
                    .unwrap()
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
                .map(Some)
            }
            CallStrategy::Libffi(cif) => call::call_method_dynamic(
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
            .and_then(unwrap_single_winrt_call_value),
        }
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
        if !matches!(self.strategy.0, CallStrategy::Libffi(_)) {
            return self
                .call_dynamic_single_tracked(obj, args, mark_dispatched)
                .map(|result| result.map_or_else(Vec::new, |value| vec![value]));
        }

        let args = self.prepare_winrt_invocation_args(args)?;
        let mut mark_dispatched = Some(mark_dispatched);
        let mark_dispatched = || {
            self.prepare_output_cleanup()?;
            mark_dispatched
                .take()
                .expect("native dispatch marker must run exactly once")()
        };

        let CallStrategy::Libffi(cif) = &self.strategy.0 else {
            unreachable!()
        };
        call::call_method_dynamic(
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
        .and_then(unwrap_winrt_call_values)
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
        for parameter in self
            .info
            .parameters
            .iter()
            .filter(|parameter| parameter.is_input())
        {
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
                if !matches!(&args[input_index], crate::com::Value::StgMedium(_)) {
                    return Err(invalid_argument(
                        "Argument type mismatch: expected STGMEDIUM",
                    ));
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
            let coerced = if let Some(typ) = parameter.typ.as_winrt() {
                if typ.is_array() {
                    coerce_input_array(typ, value)?
                } else if let Some(iid) = parameter.expected_iid {
                    coerce_input_object_with_iid(&iid, || typ.signature_string(), value)?
                } else if typ.kind().is_com_pointer() {
                    coerce_input_object(typ, value)?
                } else {
                    let coerced = coerce_scalar_input(typ, value)?;
                    if parameter.is_in_out() && parameter.typ.is_struct() {
                        let source = coerced.as_ref().unwrap_or(value);
                        Some(WinRTValue::Struct(
                            source
                                .as_struct()
                                .expect("validated struct input")
                                .clone_heap_backed_for_ffi(),
                        ))
                    } else {
                        coerced
                    }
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
                Ok(WinRTValue::Object(unsafe {
                    windows_core::IUnknown::from_raw(raw_ptr)
                }))
            }
        }
        _ => table
            .make(kind)
            .from_out(raw_ptr)
            .map_err(|e| windows_core::Error::new(windows_core::HRESULT(-1), format!("{:?}", e))),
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
        obj: *mut std::ffi::c_void,
    ) -> windows_core::Result<WinRTValue> {
        self.validate_fast_getter("get_object", |kind| {
            matches!(
                kind,
                TypeKind::Object
                    | TypeKind::Interface(_)
                    | TypeKind::Delegate(_)
                    | TypeKind::RuntimeClass(_)
                    | TypeKind::Parameterized(_)
            )
        })?;
        call_raw_getter_object(self.index, obj, false)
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
            .or_else(|| expected_object_iid(&table.make(parameter.typ)))
            .ok_or_else(|| {
                invalid_argument("set_object requires a COM interface parameter with a valid IID")
            })?;
        call_raw_setter_object(
            self.index,
            obj,
            &iid,
            || table.signature_string_kind(parameter.typ),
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
        for parameter in self.parameters.iter().filter(|p| p.is_input()) {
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
                    || table.signature_string_kind(parameter.typ),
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
                if hr.is_err() {
                    unsafe { param.output_cleanup.cleanup(raw) };
                    hr.ok()?;
                }
                let mut out = from_out_for_kind(table, param.typ, raw)?;
                out.sanitize_null_object();
                Ok(out)
            }
            _ => {
                let mut out = default_value_for_kind(table, param.typ);
                let hr = call::call_winrt_method_1(self.index, obj, out.out_ptr());
                if hr.is_err() {
                    if let WinRTValue::RawPtr(ptr) = &mut out {
                        unsafe { param.output_cleanup.cleanup(*ptr) };
                        *ptr = std::ptr::null_mut();
                    }
                    hr.ok()?;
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
    pub(crate) fn call_dynamic_single(
        &self,
        table: &Arc<MetadataTable>,
        obj: *mut std::ffi::c_void,
        args: &[WinRTValue],
    ) -> windows_core::Result<Option<WinRTValue>> {
        match &self.strategy.0 {
            CallStrategy::Direct0In1Out if args.is_empty() => {
                self.call_direct_0in_1out(table, obj).map(Some)
            }
            CallStrategy::Direct0In0Out if args.is_empty() => {
                call::call_winrt_method_0(self.index, obj).ok()?;
                Ok(None)
            }
            _ => self.call_dynamic_single_slow(table, obj, args),
        }
    }

    #[cold]
    #[inline(never)]
    fn call_dynamic_single_slow(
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
                let out_param = self.parameters.iter().find(|p| p.is_out()).unwrap();
                let mut out = default_value_for_kind(table, out_param.typ);
                let hr = call::call_1in_1out(self.index, obj, args.get_value(0), out.out_ptr());
                if hr.is_err() {
                    if let WinRTValue::RawPtr(ptr) = &mut out {
                        unsafe { out_param.output_cleanup.cleanup(*ptr) };
                        *ptr = std::ptr::null_mut();
                    }
                    hr.ok()?;
                }
                if let WinRTValue::RawPtr(raw_ptr) = out {
                    out = from_out_for_kind(table, out_param.typ, raw_ptr)?;
                }
                out.sanitize_null_object();
                Ok(Some(out))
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
                let array_data = args.get_value(in_param.value_index).as_array().unwrap();
                call_direct_pass_array_0out(self.index, obj, array_data, false, || Ok(()))?;
                Ok(None)
            }
            CallStrategy::DirectPassArray1Out => {
                let in_param = self.parameters.iter().find(|p| p.is_input()).unwrap();
                let out_param = self.parameters.iter().find(|p| p.is_out()).unwrap();
                let array_data = args.get_value(in_param.value_index).as_array().unwrap();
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
                assert!(
                    param
                        .input_index
                        .is_some_and(|index| args.get_value(index).as_array().is_some()),
                    "DirectFillArray requires a pre-allocated array argument with the desired capacity. \
                     Pass an ArrayData with the expected number of elements."
                );
                let len = args
                    .get_value(param.input_index.unwrap())
                    .as_array()
                    .unwrap()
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
                let len = args
                    .get_value(fill_param.input_index.unwrap())
                    .as_array()
                    .unwrap()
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
                let bound: Vec<Parameter> = self.parameters.iter().map(|p| p.bind(table)).collect();
                call::call_method_dynamic(
                    self.index,
                    obj,
                    &bound,
                    &args,
                    self.out_count,
                    &MethodReturn::HResult,
                    cif,
                    false,
                    || Ok(()),
                )
                .and_then(unwrap_single_winrt_call_value)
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
        let bound: Vec<Parameter> = self.parameters.iter().map(|p| p.bind(table)).collect();
        call::call_method_dynamic(
            self.index,
            obj,
            &bound,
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
    }

    static TRACKED_RELEASES: AtomicU32 = AtomicU32::new(0);

    unsafe extern "system" fn tracked_query_interface(
        _this: *mut std::ffi::c_void,
        _iid: *const windows_core::GUID,
        _object: *mut *mut std::ffi::c_void,
    ) -> windows_core::HRESULT {
        windows_core::HRESULT(0x80004002u32 as i32)
    }

    unsafe extern "system" fn tracked_add_ref(_this: *mut std::ffi::c_void) -> u32 {
        2
    }

    unsafe extern "system" fn tracked_release(_this: *mut std::ffi::c_void) -> u32 {
        TRACKED_RELEASES.fetch_add(1, Ordering::SeqCst);
        0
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
        TRACKED_RELEASES.store(0, Ordering::SeqCst);
        let output_vtable = Box::new([
            tracked_query_interface as *mut std::ffi::c_void,
            tracked_add_ref as *mut std::ffi::c_void,
            tracked_release as *mut std::ffi::c_void,
        ]);
        let mut output = TrackedUnknown {
            vtable: output_vtable.as_ptr(),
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
        assert_eq!(TRACKED_RELEASES.load(Ordering::SeqCst), 1);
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
        let value = WinRTValue::Object(default_interface.cast()?);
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
            &[WinRTValue::Object(default_interface.cast()?)],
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
        let uri_val = WinRTValue::Object(uri_default.cast()?);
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
        assert_eq!(out_inline.get_field::<i32>(0), 101);
        assert_eq!(out_inline.get_field::<f64>(2), 3.5f64);
        // Cloning a returned <= 32B struct must return to inline storage.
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
}
