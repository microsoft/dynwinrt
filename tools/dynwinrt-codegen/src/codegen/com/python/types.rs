// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Exhaustive `ComType` and `ResultConversion` mappings for Python Classic COM
//! `.py` runtime code and `.pyi` type stubs.
//!
//! Every `match` over `ComType`, `ComPrimitive`, `ComEnumUnderlying`,
//! `ComScalarRepr`, `PointerAliasKind`, `StringEncoding`, `SafeArrayElement`,
//! `ResultConversion`, and `OwnedHandleCleanup` is strictly exhaustive with
//! zero wildcard `_ =>` fallbacks.

use super::super::ir::{
    ComEnumUnderlying, ComParamDirection, ComPrimitive, ComScalarRepr, ComType,
    NativePodArchitectureLayout, NativePodFieldType, NativePodInitializer, NativePodLayout,
    NativePodScalar, NativeUnionArchitectureLayout, NativeUnionFieldType, NativeUnionLayout,
    OwnedHandleCleanup, PointerAliasKind, ProjectedComMethod, ProjectedComParam,
    ProjectedComResult, ProjectedInterfaceRef, ResultConversion, ResultSource, SafeArrayElement,
    StringEncoding, is_known_branded_handle_name,
};

pub(super) fn abi_type_py(typ: &ComType) -> String {
    match typ {
        ComType::Primitive(primitive) => match primitive {
            ComPrimitive::Bool => "DynComType.bool_type()",
            ComPrimitive::I8 => "DynComType.i8()",
            ComPrimitive::U8 => "DynComType.u8()",
            ComPrimitive::I16 => "DynComType.i16()",
            ComPrimitive::U16 => "DynComType.u16()",
            ComPrimitive::I32 => "DynComType.i32()",
            ComPrimitive::U32 => "DynComType.u32()",
            ComPrimitive::I64 => "DynComType.i64()",
            ComPrimitive::U64 => "DynComType.u64()",
            ComPrimitive::F32 => "DynComType.f32()",
            ComPrimitive::F64 => "DynComType.f64()",
            ComPrimitive::Char16 => "DynComType.char16()",
        }
        .into(),
        ComType::NativeIsize => "DynComType.isize_type()".into(),
        ComType::NativeUsize => "DynComType.usize_type()".into(),
        ComType::Win32Bool => "DynComType.win32_bool()".into(),
        ComType::HResult => "DynComType.hresult()".into(),
        ComType::Guid => "DynComType.guid()".into(),
        ComType::GuidPointer => "DynComType.refguid()".into(),
        ComType::HString => "DynComType.hstring()".into(),
        ComType::Enum { underlying, .. } => enum_abi_type_py(*underlying).into(),
        ComType::ScalarAlias { underlying, .. } => scalar_abi_type_py(*underlying).into(),
        ComType::RawPointer
        | ComType::ExactNullPointer
        | ComType::AllocatorPointer
        | ComType::ConsumedAllocatorPointer
        | ComType::InspectedAllocatorPointer => "DynComType.data_pointer()".into(),
        ComType::PointerAlias { kind, .. } => match kind {
            PointerAliasKind::HandleValue => "DynComType.handle_value()".into(),
            PointerAliasKind::DataPointer => "DynComType.data_pointer()".into(),
            PointerAliasKind::StringPointer(StringEncoding::Wide) => "DynComType.pwstr()".into(),
            PointerAliasKind::StringPointer(StringEncoding::Ansi) => "DynComType.pstr()".into(),
        },
        ComType::NativePod { layout } => {
            format!("DynComType.native_struct({})", native_pod_layout_py(layout))
        }
        ComType::NativePodPointer { layout } => format!(
            "DynComType.native_struct_pointer({})",
            native_pod_layout_py(layout)
        ),
        ComType::NativeUnionPointer { layout } => format!(
            "DynComType.native_union_pointer({})",
            native_union_layout_py(layout)
        ),
        ComType::Bstr => "DynComType.bstr()".into(),
        ComType::Variant => "DynComType.variant()".into(),
        ComType::VariantByValue => "DynComType.variant_by_value()".into(),
        ComType::SafeArray { element } => safe_array_abi_type_py(*element, false),
        ComType::PropVariant => "DynComType.prop_variant()".into(),
        ComType::DispatchParams => "DynComType.dispatch_params()".into(),
        ComType::ExcepInfo => "DynComType.excep_info()".into(),
        ComType::StatStg => "DynComType.stat_stg()".into(),
        ComType::FormatEtc => "DynComType.format_etc()".into(),
        ComType::StgMedium => "DynComType.stg_medium()".into(),
        ComType::AudioFormat => "DynComType.audio_format()".into(),
        ComType::ManagedInterface { iid } => {
            format!("DynComType.interface_type(WinGUID.parse('{iid}'))")
        }
        ComType::CoTaskMemWideString => "DynComType.co_task_mem_wide_string()".into(),
        ComType::StringArray { .. } => "DynComType.data_pointer()".into(),
        ComType::TypedBuffer { element } => abi_type_py(element),
        ComType::OwningArray { element, .. } => abi_type_py(element),
    }
}

pub(super) fn safe_array_abi_type_py(element: SafeArrayElement, nullable: bool) -> String {
    match element {
        SafeArrayElement::Interface { iid } => format!(
            "DynComType.safe_array('unknown', interface_iid=WinGUID.parse('{}'){})",
            super::super::project::format_guid(&iid),
            if nullable { ", nullable=True" } else { "" }
        ),
        SafeArrayElement::I8
        | SafeArrayElement::U8
        | SafeArrayElement::I16
        | SafeArrayElement::U16
        | SafeArrayElement::I32
        | SafeArrayElement::U32
        | SafeArrayElement::I64
        | SafeArrayElement::U64
        | SafeArrayElement::F32
        | SafeArrayElement::F64
        | SafeArrayElement::Bool
        | SafeArrayElement::Bstr
        | SafeArrayElement::Variant => format!(
            "DynComType.safe_array('{}'{})",
            safe_array_element_name(element),
            if nullable { ", nullable=True" } else { "" }
        ),
    }
}

fn safe_array_element_name(element: SafeArrayElement) -> &'static str {
    match element {
        SafeArrayElement::I8 => "i8",
        SafeArrayElement::U8 => "u8",
        SafeArrayElement::I16 => "i16",
        SafeArrayElement::U16 => "u16",
        SafeArrayElement::I32 => "i32",
        SafeArrayElement::U32 => "u32",
        SafeArrayElement::I64 => "i64",
        SafeArrayElement::U64 => "u64",
        SafeArrayElement::F32 => "f32",
        SafeArrayElement::F64 => "f64",
        SafeArrayElement::Bool => "bool",
        SafeArrayElement::Bstr => "bstr",
        SafeArrayElement::Interface { .. } => {
            unreachable!("interface SAFEARRAY elements use exact-IID rendering")
        }
        SafeArrayElement::Variant => "variant",
    }
}

pub(super) fn param_abi_type_py(param: &ProjectedComParam) -> String {
    if param.nullable {
        match &param.typ {
            ComType::Bstr => return "DynComType.bstr(nullable=True)".into(),
            ComType::NativePodPointer { layout } => {
                return format!(
                    "DynComType.native_struct_pointer({}, nullable=True)",
                    native_pod_layout_py(layout)
                );
            }
            ComType::Primitive(_)
            | ComType::NativeIsize
            | ComType::NativeUsize
            | ComType::Win32Bool
            | ComType::HResult
            | ComType::Guid
            | ComType::GuidPointer
            | ComType::HString
            | ComType::Enum { .. }
            | ComType::ScalarAlias { .. }
            | ComType::RawPointer
            | ComType::ExactNullPointer
            | ComType::AllocatorPointer
            | ComType::ConsumedAllocatorPointer
            | ComType::InspectedAllocatorPointer
            | ComType::PointerAlias { .. }
            | ComType::NativePod { .. }
            | ComType::NativeUnionPointer { .. }
            | ComType::Variant
            | ComType::VariantByValue
            | ComType::SafeArray { .. }
            | ComType::PropVariant
            | ComType::DispatchParams
            | ComType::ExcepInfo
            | ComType::StatStg
            | ComType::FormatEtc
            | ComType::StgMedium
            | ComType::AudioFormat
            | ComType::ManagedInterface { .. }
            | ComType::CoTaskMemWideString
            | ComType::StringArray { .. }
            | ComType::TypedBuffer { .. }
            | ComType::OwningArray { .. } => {}
        }
    }
    abi_type_py(&param.typ)
}

pub(super) fn out_abi_type_py(
    method: &ProjectedComMethod,
    param_index: usize,
    typ: &ComType,
) -> String {
    if method.params[param_index].nullable
        && let ComType::SafeArray { element } = typ
    {
        return safe_array_abi_type_py(*element, true);
    }
    let conversion = method
        .results
        .iter()
        .find(|result| result.source == ResultSource::Param(param_index))
        .map(|result| &result.conversion);
    match conversion {
        Some(ResultConversion::DynamicIidAdoption) => "DynComType.owned_com_pointer()".into(),
        Some(ResultConversion::BorrowedHandle) => "DynComType.handle_value()".into(),
        Some(ResultConversion::OwnedHandle(OwnedHandleCleanup::DeleteObject)) => {
            "DynComType.delete_object_handle()".into()
        }
        Some(ResultConversion::Bstr) => "DynComType.bstr()".into(),
        Some(ResultConversion::CoTaskMemString(StringEncoding::Wide)) => {
            "DynComType.co_task_mem_wide_string()".into()
        }
        Some(ResultConversion::CoTaskMemString(StringEncoding::Ansi))
        | Some(ResultConversion::CoTaskMemData) => "DynComType.co_task_mem_pointer()".into(),
        Some(
            ResultConversion::ManagedCom
            | ResultConversion::HString
            | ResultConversion::Value
            | ResultConversion::Buffer
            | ResultConversion::PlainArray
            | ResultConversion::EnumeratorArray { .. }
            | ResultConversion::OwningArray { .. }
            | ResultConversion::Variant
            | ResultConversion::SafeArray
            | ResultConversion::PropVariant
            | ResultConversion::ExcepInfo
            | ResultConversion::StatStg
            | ResultConversion::FormatEtc
            | ResultConversion::StgMedium
            | ResultConversion::AudioFormat
            | ResultConversion::MallocAllocation
            | ResultConversion::MallocReallocation,
        )
        | None => abi_type_py(typ),
    }
}

pub(super) fn wrap_arg_py(typ: &ComType, variable: &str) -> String {
    match typ {
        ComType::Primitive(primitive) => match primitive {
            ComPrimitive::Bool => format!("DynComValue.from_bool({variable})"),
            ComPrimitive::I8 => format!("DynComValue.from_i8({variable})"),
            ComPrimitive::U8 => format!("DynComValue.from_u8({variable})"),
            ComPrimitive::I16 => format!("DynComValue.from_i16({variable})"),
            ComPrimitive::U16 => format!("DynComValue.from_u16({variable})"),
            ComPrimitive::I32 => format!("DynComValue.from_i32({variable})"),
            ComPrimitive::U32 => format!("DynComValue.from_u32({variable})"),
            ComPrimitive::I64 => format!("DynComValue.from_i64({variable})"),
            ComPrimitive::U64 => format!("DynComValue.from_u64({variable})"),
            ComPrimitive::F32 => format!("DynComValue.from_f32({variable})"),
            ComPrimitive::F64 => format!("DynComValue.from_f64({variable})"),
            ComPrimitive::Char16 => format!("DynComValue.from_char16({variable})"),
        },
        ComType::NativeIsize => format!("DynComValue.from_isize({variable})"),
        ComType::NativeUsize => format!("DynComValue.from_usize({variable})"),
        ComType::Win32Bool => format!("DynComValue.from_win32_bool({variable})"),
        ComType::HResult => format!("DynComValue.from_hresult({variable})"),
        ComType::Guid => format!("DynComValue.from_guid({variable})"),
        ComType::GuidPointer => format!("DynComValue.from_refguid({variable})"),
        ComType::HString => format!("DynComValue.from_hstring({variable})"),
        ComType::Enum {
            underlying,
            signed_bit_pattern_input,
            ..
        } => {
            let value = if *signed_bit_pattern_input {
                format!("normalize_u32_flags({variable})")
            } else {
                variable.to_string()
            };
            wrap_enum_arg_py(*underlying, &value)
        }
        ComType::ScalarAlias { underlying, .. } => wrap_scalar_arg_py(*underlying, variable),
        ComType::RawPointer => format!("DynComValue.from_bytes({variable})"),
        ComType::ExactNullPointer => "DynComValue.from_data_pointer(None)".into(),
        ComType::AllocatorPointer
        | ComType::ConsumedAllocatorPointer
        | ComType::InspectedAllocatorPointer => format!(
            "(DynComValue.from_data_pointer(None) if {variable} is None else DynComValue.from_allocation({variable}))"
        ),
        ComType::PointerAlias { kind, .. } => match kind {
            PointerAliasKind::HandleValue => format!("DynComValue.from_handle({variable})"),
            PointerAliasKind::DataPointer => format!("DynComValue.from_bytes({variable})"),
            PointerAliasKind::StringPointer(StringEncoding::Wide) => {
                format!("DynComValue.from_pwstr({variable})")
            }
            PointerAliasKind::StringPointer(StringEncoding::Ansi) => {
                format!("DynComValue.from_pstr({variable})")
            }
        },
        ComType::NativePod { .. } | ComType::NativePodPointer { .. } => {
            format!("DynComValue.from_native_struct(unwrap_native_struct({variable}))")
        }
        ComType::NativeUnionPointer { .. } => {
            format!("DynComValue.from_native_union(unwrap_native_union({variable}))")
        }
        ComType::Bstr => format!("DynComValue.from_bstr({variable})"),
        ComType::Variant | ComType::VariantByValue => {
            format!("DynComValue.from_variant({variable})")
        }
        ComType::SafeArray { .. } => format!("DynComValue.from_safe_array({variable})"),
        ComType::PropVariant => format!("DynComValue.from_prop_variant({variable})"),
        ComType::DispatchParams => format!("DynComValue.from_dispatch_params({variable})"),
        ComType::ExcepInfo => unreachable!("EXCEPINFO is output-only"),
        ComType::StatStg => unreachable!("STATSTG is output-only"),
        ComType::FormatEtc => format!("DynComValue.from_format_etc({variable})"),
        ComType::StgMedium => format!("DynComValue.from_stg_medium({variable})"),
        ComType::AudioFormat => format!("DynComValue.from_audio_format({variable})"),
        ComType::ManagedInterface { .. } => format!("unwrap_com_input({variable})"),
        ComType::CoTaskMemWideString => unreachable!("CoTaskMem string elements are output-only"),
        ComType::StringArray { encoding, .. } => match encoding {
            StringEncoding::Wide => format!("DynComValue.from_wide_string_array(list({variable}))"),
            StringEncoding::Ansi => format!("DynComValue.from_ansi_string_array(list({variable}))"),
        },
        ComType::TypedBuffer { element } => match element.as_ref() {
            ComType::NativePod { .. } => {
                format!(
                    "DynComValue.from_native_struct_array(unwrap_native_struct_array({variable}))"
                )
            }
            other => match input_buffer_element_size_expr(other) {
                Some(elem_size) => {
                    format!("DynComValue.from_input_buffer({variable}, element_size={elem_size})")
                }
                None => format!("DynComValue.from_input_buffer({variable})"),
            },
        },
        ComType::OwningArray { element, .. } => match element.as_ref() {
            ComType::ManagedInterface { iid } => format!(
                "DynComValue.from_interface_array(WinGUID.parse('{iid}'), [unwrap_com_input(_item) for _item in {variable}])"
            ),
            ComType::Bstr => format!("DynComValue.from_bstr_array(list({variable}))"),
            ComType::Variant => format!("DynComValue.from_variant_array(list({variable}))"),
            ComType::CoTaskMemWideString => {
                unreachable!("CoTaskMem string elements are output-only")
            }
            ComType::Primitive(_)
            | ComType::NativeIsize
            | ComType::NativeUsize
            | ComType::Win32Bool
            | ComType::HResult
            | ComType::Guid
            | ComType::GuidPointer
            | ComType::HString
            | ComType::Enum { .. }
            | ComType::ScalarAlias { .. }
            | ComType::RawPointer
            | ComType::ExactNullPointer
            | ComType::AllocatorPointer
            | ComType::ConsumedAllocatorPointer
            | ComType::InspectedAllocatorPointer
            | ComType::PointerAlias { .. }
            | ComType::NativePod { .. }
            | ComType::NativePodPointer { .. }
            | ComType::NativeUnionPointer { .. }
            | ComType::VariantByValue
            | ComType::SafeArray { .. }
            | ComType::PropVariant
            | ComType::DispatchParams
            | ComType::ExcepInfo
            | ComType::StatStg
            | ComType::FormatEtc
            | ComType::StgMedium
            | ComType::AudioFormat
            | ComType::StringArray { .. }
            | ComType::TypedBuffer { .. }
            | ComType::OwningArray { .. } => unreachable!("validated owning array element"),
        },
    }
}

pub(super) fn wrap_param_arg_py(param: &ProjectedComParam, variable: &str) -> String {
    if param.direction == ComParamDirection::CallerOutputBuffer {
        let ComType::TypedBuffer { element } = &param.typ else {
            unreachable!("CallerOutputBuffer requires TypedBuffer ComType")
        };
        let alloc = format!(
            "DynComValue.from_caller_output_buffer({}, normalize_non_negative_count({variable}, '{variable}'))",
            abi_type_py(element)
        );
        return if param.nullable {
            format!("(DynComValue.null_buffer() if {variable} is None else {alloc})")
        } else {
            alloc
        };
    }

    let wrapped = wrap_arg_py(&param.typ, variable);
    if !param.nullable {
        return wrapped;
    }
    match &param.typ {
        ComType::NativePodPointer { .. }
        | ComType::Primitive(_)
        | ComType::NativeIsize
        | ComType::NativeUsize
        | ComType::Win32Bool
        | ComType::HResult
        | ComType::Guid
        | ComType::Enum { .. }
        | ComType::ScalarAlias { .. } => {
            format!("(DynComValue.null_value() if {variable} is None else {wrapped})")
        }
        ComType::ManagedInterface { .. } => {
            format!("unwrap_com_input({variable}, nullable=True)")
        }
        ComType::AllocatorPointer
        | ComType::ConsumedAllocatorPointer
        | ComType::InspectedAllocatorPointer => wrapped,
        ComType::GuidPointer => format!("DynComValue.from_refguid({variable})"),
        ComType::RawPointer => {
            format!("(DynComValue.from_data_pointer(None) if {variable} is None else {wrapped})")
        }
        ComType::PointerAlias { kind, .. } => match kind {
            PointerAliasKind::StringPointer(StringEncoding::Wide) => {
                format!("DynComValue.from_pwstr({variable})")
            }
            PointerAliasKind::StringPointer(StringEncoding::Ansi) => {
                format!("DynComValue.from_pstr({variable})")
            }
            PointerAliasKind::DataPointer | PointerAliasKind::HandleValue => {
                format!(
                    "(DynComValue.from_data_pointer(None) if {variable} is None else {wrapped})"
                )
            }
        },
        ComType::TypedBuffer { .. } => {
            format!("(DynComValue.null_buffer() if {variable} is None else {wrapped})")
        }
        ComType::StringArray { encoding, .. } => match encoding {
            StringEncoding::Wide => format!(
                "(DynComValue.from_wide_string_array(None) if {variable} is None else {wrapped})"
            ),
            StringEncoding::Ansi => format!(
                "(DynComValue.from_ansi_string_array(None) if {variable} is None else {wrapped})"
            ),
        },
        ComType::Bstr => format!("DynComValue.from_bstr({variable})"),
        ComType::AudioFormat => {
            format!("(DynComValue.null_value() if {variable} is None else {wrapped})")
        }
        ComType::HString
        | ComType::ExactNullPointer
        | ComType::NativePod { .. }
        | ComType::NativeUnionPointer { .. }
        | ComType::Variant
        | ComType::VariantByValue
        | ComType::SafeArray { .. }
        | ComType::PropVariant
        | ComType::DispatchParams
        | ComType::ExcepInfo
        | ComType::StatStg
        | ComType::FormatEtc
        | ComType::StgMedium
        | ComType::CoTaskMemWideString
        | ComType::OwningArray { .. } => unreachable!("nullable projection was validated"),
    }
}

pub(super) fn unwrap_result_py(
    result: &ProjectedComResult,
    expression: &str,
    self_identity: (&str, &str),
) -> String {
    match &result.conversion {
        ResultConversion::Bstr => format!("take_bstr({expression})"),
        ResultConversion::CoTaskMemString(StringEncoding::Wide) => {
            format!("take_cotaskmem_wide_string({expression})")
        }
        ResultConversion::CoTaskMemString(StringEncoding::Ansi) => {
            format!("take_cotaskmem_ansi_string({expression})")
        }
        ResultConversion::CoTaskMemData => format!("take_cotaskmem_allocation({expression})"),
        ResultConversion::ManagedCom | ResultConversion::DynamicIidAdoption => {
            expression.to_string()
        }
        ResultConversion::HString => format!("{expression}.to_str()"),
        ResultConversion::Value | ResultConversion::BorrowedHandle => {
            unwrap_value_py(&result.typ, expression)
        }
        ResultConversion::OwnedHandle(OwnedHandleCleanup::DeleteObject) => {
            format!("take_owned_handle({expression})")
        }
        ResultConversion::Buffer => match &result.typ {
            ComType::TypedBuffer { element } => match element.as_ref() {
                ComType::NativePod { layout } => format!(
                    "{}Array.from_native({expression}.to_native_struct_array({}))",
                    layout.name,
                    native_pod_layout_py(layout)
                ),
                ComType::Primitive(_)
                | ComType::NativeIsize
                | ComType::NativeUsize
                | ComType::Win32Bool
                | ComType::HResult
                | ComType::Guid
                | ComType::GuidPointer
                | ComType::HString
                | ComType::Enum { .. }
                | ComType::ScalarAlias { .. }
                | ComType::RawPointer
                | ComType::ExactNullPointer
                | ComType::AllocatorPointer
                | ComType::ConsumedAllocatorPointer
                | ComType::InspectedAllocatorPointer
                | ComType::PointerAlias { .. }
                | ComType::NativePodPointer { .. }
                | ComType::NativeUnionPointer { .. }
                | ComType::Bstr
                | ComType::Variant
                | ComType::VariantByValue
                | ComType::SafeArray { .. }
                | ComType::PropVariant
                | ComType::DispatchParams
                | ComType::ExcepInfo
                | ComType::StatStg
                | ComType::FormatEtc
                | ComType::StgMedium
                | ComType::AudioFormat
                | ComType::ManagedInterface { .. }
                | ComType::CoTaskMemWideString
                | ComType::StringArray { .. }
                | ComType::TypedBuffer { .. }
                | ComType::OwningArray { .. } => format!("{expression}.to_bytes()"),
            },
            ComType::Primitive(_)
            | ComType::NativeIsize
            | ComType::NativeUsize
            | ComType::Win32Bool
            | ComType::HResult
            | ComType::Guid
            | ComType::GuidPointer
            | ComType::HString
            | ComType::Enum { .. }
            | ComType::ScalarAlias { .. }
            | ComType::RawPointer
            | ComType::ExactNullPointer
            | ComType::AllocatorPointer
            | ComType::ConsumedAllocatorPointer
            | ComType::InspectedAllocatorPointer
            | ComType::PointerAlias { .. }
            | ComType::NativePod { .. }
            | ComType::NativePodPointer { .. }
            | ComType::NativeUnionPointer { .. }
            | ComType::Bstr
            | ComType::Variant
            | ComType::VariantByValue
            | ComType::SafeArray { .. }
            | ComType::PropVariant
            | ComType::DispatchParams
            | ComType::ExcepInfo
            | ComType::StatStg
            | ComType::FormatEtc
            | ComType::StgMedium
            | ComType::AudioFormat
            | ComType::ManagedInterface { .. }
            | ComType::CoTaskMemWideString
            | ComType::StringArray { .. }
            | ComType::OwningArray { .. } => format!("{expression}.to_bytes()"),
        },
        ResultConversion::PlainArray => {
            let ComType::TypedBuffer { element } = &result.typ else {
                unreachable!("plain array result requires a typed-buffer result")
            };
            unwrap_array_result_py(element, None, expression, self_identity)
        }
        ResultConversion::EnumeratorArray { interface } => {
            let (element, projected_interface) = projected_array_parts(&result.typ);
            unwrap_array_result_py(
                element,
                interface.as_ref().or(projected_interface),
                expression,
                self_identity,
            )
        }
        ResultConversion::OwningArray { interface } => {
            let (element, projected_interface) = projected_array_parts(&result.typ);
            unwrap_array_result_py(
                element,
                interface.as_ref().or(projected_interface),
                expression,
                self_identity,
            )
        }
        ResultConversion::Variant => format!("{expression}.take_variant()"),
        ResultConversion::SafeArray => format!("{expression}.take_safe_array()"),
        ResultConversion::PropVariant => format!("{expression}.take_prop_variant()"),
        ResultConversion::ExcepInfo => format!("{expression}.take_excep_info()"),
        ResultConversion::StatStg => format!("{expression}.take_stat_stg()"),
        ResultConversion::FormatEtc => format!("{expression}.take_format_etc()"),
        ResultConversion::StgMedium => format!("{expression}.take_stg_medium()"),
        ResultConversion::AudioFormat => format!("{expression}.take_audio_format()"),
        ResultConversion::MallocAllocation => {
            unreachable!("IMalloc::Alloc is dispatched directly via malloc_alloc")
        }
        ResultConversion::MallocReallocation => {
            unreachable!("IMalloc::Realloc is dispatched directly via malloc_realloc")
        }
    }
}

pub(super) fn unwrap_method_result_py(
    method: &ProjectedComMethod,
    result: &ProjectedComResult,
    expression: &str,
    self_identity: (&str, &str),
) -> String {
    match nullable_result_param(method, result).map(|param| &param.typ) {
        Some(ComType::NativePodPointer { layout }) => {
            format!(
                "(None if {expression}.is_null() else {}.from_native({expression}.to_native_struct()))",
                layout.name
            )
        }
        Some(ComType::SafeArray { .. }) => {
            format!("{expression}.take_nullable_safe_array()")
        }
        Some(
            ComType::Primitive(_)
            | ComType::NativeIsize
            | ComType::NativeUsize
            | ComType::Win32Bool
            | ComType::HResult
            | ComType::Guid
            | ComType::Enum { .. }
            | ComType::ScalarAlias { .. },
        ) => {
            let converted = unwrap_result_py(result, expression, self_identity);
            format!("(None if {expression}.is_null() else {converted})")
        }
        Some(
            ComType::GuidPointer
            | ComType::HString
            | ComType::RawPointer
            | ComType::ExactNullPointer
            | ComType::AllocatorPointer
            | ComType::ConsumedAllocatorPointer
            | ComType::InspectedAllocatorPointer
            | ComType::PointerAlias { .. }
            | ComType::NativePod { .. }
            | ComType::NativeUnionPointer { .. }
            | ComType::Bstr
            | ComType::Variant
            | ComType::VariantByValue
            | ComType::PropVariant
            | ComType::DispatchParams
            | ComType::ExcepInfo
            | ComType::StatStg
            | ComType::FormatEtc
            | ComType::StgMedium
            | ComType::AudioFormat
            | ComType::ManagedInterface { .. }
            | ComType::CoTaskMemWideString
            | ComType::StringArray { .. }
            | ComType::TypedBuffer { .. }
            | ComType::OwningArray { .. },
        ) => unreachable!("nullable result projection was validated"),
        None => unwrap_result_py(result, expression, self_identity),
    }
}

pub(super) fn unwrap_value_py(typ: &ComType, expression: &str) -> String {
    match typ {
        ComType::Primitive(primitive) => match primitive {
            ComPrimitive::Bool => format!("{expression}.to_bool()"),
            ComPrimitive::I8
            | ComPrimitive::U8
            | ComPrimitive::I16
            | ComPrimitive::U16
            | ComPrimitive::I32
            | ComPrimitive::U32
            | ComPrimitive::I64
            | ComPrimitive::U64 => format!("{expression}.to_int()"),
            ComPrimitive::F32 | ComPrimitive::F64 => format!("{expression}.to_float()"),
            ComPrimitive::Char16 => format!("{expression}.to_char16()"),
        },
        ComType::NativeIsize | ComType::NativeUsize => format!("{expression}.to_int()"),
        ComType::Win32Bool => format!("{expression}.to_bool()"),
        ComType::HResult => format!("{expression}.to_hresult()"),
        ComType::Guid => format!("{expression}.to_guid()"),
        ComType::GuidPointer => unreachable!("GUID pointer values are input-only"),
        ComType::ExactNullPointer => unreachable!("exact-null pointers are input-only"),
        ComType::HString => format!("{expression}.to_str()"),
        ComType::Enum { name, .. } => format!("coerce_enum({name}, {expression}.to_int())"),
        ComType::ScalarAlias { underlying, .. } => unwrap_scalar_py(*underlying, expression),
        ComType::RawPointer
        | ComType::AllocatorPointer
        | ComType::ConsumedAllocatorPointer
        | ComType::InspectedAllocatorPointer => format!("{expression}.to_pointer()"),
        ComType::PointerAlias { kind, .. } => match kind {
            PointerAliasKind::HandleValue => format!("{expression}.to_handle()"),
            PointerAliasKind::DataPointer
            | PointerAliasKind::StringPointer(StringEncoding::Wide)
            | PointerAliasKind::StringPointer(StringEncoding::Ansi) => {
                format!("{expression}.to_pointer()")
            }
        },
        ComType::Bstr => unreachable!("BSTR outputs require the BSTR result conversion"),
        ComType::NativePod { layout } | ComType::NativePodPointer { layout } => {
            format!(
                "{}.from_native({expression}.to_native_struct())",
                layout.name
            )
        }
        ComType::NativeUnionPointer { .. } => {
            unreachable!("native union outputs require an active-field contract")
        }
        ComType::Variant => format!("{expression}.take_variant()"),
        ComType::VariantByValue => unreachable!("by-value VARIANT is input-only"),
        ComType::SafeArray { .. } => format!("{expression}.take_safe_array()"),
        ComType::PropVariant => format!("{expression}.take_prop_variant()"),
        ComType::DispatchParams => unreachable!("DISPPARAMS is input-only"),
        ComType::ExcepInfo => format!("{expression}.take_excep_info()"),
        ComType::StatStg => format!("{expression}.take_stat_stg()"),
        ComType::FormatEtc => format!("{expression}.take_format_etc()"),
        ComType::StgMedium => format!("{expression}.take_stg_medium()"),
        ComType::AudioFormat => format!("{expression}.take_audio_format()"),
        ComType::ManagedInterface { .. } => expression.to_string(),
        ComType::CoTaskMemWideString => unreachable!("CoTaskMem string elements are array-only"),
        ComType::StringArray { .. } => unreachable!("string arrays are input-only"),
        ComType::TypedBuffer { .. } => format!("{expression}.to_bytes()"),
        ComType::OwningArray { .. } => {
            unreachable!("owning arrays require an explicit array result conversion")
        }
    }
}

fn unwrap_array_result_py(
    element: &ComType,
    interface: Option<&ProjectedInterfaceRef>,
    expression: &str,
    self_identity: (&str, &str),
) -> String {
    if let Some(interface) = interface {
        let iface_expr =
            if interface.namespace == self_identity.0 && interface.name == self_identity.1 {
                interface.name.clone()
            } else {
                format!("_get_{}()", interface.name)
            };
        return format!("wrap_com_list({iface_expr}, {expression})");
    }
    match element {
        ComType::Bstr | ComType::CoTaskMemWideString => format!("{expression}.to_string_list()"),
        ComType::Variant => format!("{expression}.take_variant_list()"),
        ComType::Guid => format!("unpack_guid_array({expression})"),
        ComType::NativePod { layout } => format!(
            "unpack_native_struct_list({expression}, {}, {})",
            native_pod_layout_py(layout),
            layout.name
        ),
        ComType::ManagedInterface { .. } => format!("{expression}.take_com_list()"),
        ComType::Primitive(ComPrimitive::Bool) => format!("unpack_bool_array({expression})"),
        ComType::Win32Bool => format!("unpack_win32_bool_array({expression})"),
        ComType::Primitive(ComPrimitive::Char16) => format!("unpack_char16_array({expression})"),
        ComType::Enum {
            name, underlying, ..
        } => format!(
            "unpack_enum_array({name}, '{}', {expression})",
            enum_struct_fmt(*underlying)
        ),
        ComType::Primitive(
            p @ (ComPrimitive::I8
            | ComPrimitive::U8
            | ComPrimitive::I16
            | ComPrimitive::U16
            | ComPrimitive::I32
            | ComPrimitive::U32
            | ComPrimitive::I64
            | ComPrimitive::U64
            | ComPrimitive::F32
            | ComPrimitive::F64),
        ) => format!(
            "unpack_scalar_array('{}', {expression})",
            primitive_struct_fmt(*p)
        ),
        ComType::NativeIsize => format!("unpack_scalar_array(ISIZE_FMT, {expression})"),
        ComType::NativeUsize => format!("unpack_scalar_array(USIZE_FMT, {expression})"),
        ComType::HResult => format!("unpack_scalar_array('i', {expression})"),
        ComType::ScalarAlias { underlying, .. } => match underlying {
            ComScalarRepr::Primitive(ComPrimitive::Bool) => {
                format!("unpack_bool_array({expression})")
            }
            ComScalarRepr::Primitive(ComPrimitive::Char16) => {
                format!("unpack_char16_array({expression})")
            }
            ComScalarRepr::Primitive(p) => format!(
                "unpack_scalar_array('{}', {expression})",
                primitive_struct_fmt(*p)
            ),
            ComScalarRepr::NativeIsize => {
                format!("unpack_scalar_array(ISIZE_FMT, {expression})")
            }
            ComScalarRepr::NativeUsize => {
                format!("unpack_scalar_array(USIZE_FMT, {expression})")
            }
        },
        ComType::GuidPointer
        | ComType::HString
        | ComType::RawPointer
        | ComType::ExactNullPointer
        | ComType::AllocatorPointer
        | ComType::ConsumedAllocatorPointer
        | ComType::InspectedAllocatorPointer
        | ComType::PointerAlias { .. }
        | ComType::NativePodPointer { .. }
        | ComType::NativeUnionPointer { .. }
        | ComType::VariantByValue
        | ComType::SafeArray { .. }
        | ComType::PropVariant
        | ComType::DispatchParams
        | ComType::ExcepInfo
        | ComType::StatStg
        | ComType::FormatEtc
        | ComType::StgMedium
        | ComType::AudioFormat
        | ComType::StringArray { .. }
        | ComType::TypedBuffer { .. }
        | ComType::OwningArray { .. } => unreachable!("validated array output element"),
    }
}

pub(super) fn input_buffer_element_size_expr(element: &ComType) -> Option<&'static str> {
    match element {
        ComType::Primitive(primitive) => match primitive {
            ComPrimitive::Bool | ComPrimitive::I8 | ComPrimitive::U8 => Some("1"),
            ComPrimitive::I16 | ComPrimitive::U16 | ComPrimitive::Char16 => Some("2"),
            ComPrimitive::I32 | ComPrimitive::U32 | ComPrimitive::F32 => Some("4"),
            ComPrimitive::I64 | ComPrimitive::U64 | ComPrimitive::F64 => Some("8"),
        },
        ComType::NativeIsize | ComType::NativeUsize => Some("PTR_SIZE"),
        ComType::Win32Bool | ComType::HResult => Some("4"),
        ComType::Guid => Some("16"),
        ComType::Enum { underlying, .. } => Some(match underlying {
            ComEnumUnderlying::I8 | ComEnumUnderlying::U8 => "1",
            ComEnumUnderlying::I16 | ComEnumUnderlying::U16 => "2",
            ComEnumUnderlying::I32 | ComEnumUnderlying::U32 => "4",
            ComEnumUnderlying::I64 | ComEnumUnderlying::U64 => "8",
        }),
        ComType::ScalarAlias { underlying, .. } => match underlying {
            ComScalarRepr::Primitive(p) => input_buffer_element_size_expr(&ComType::Primitive(*p)),
            ComScalarRepr::NativeIsize | ComScalarRepr::NativeUsize => Some("PTR_SIZE"),
        },
        ComType::NativePod { .. }
        | ComType::NativePodPointer { .. }
        | ComType::NativeUnionPointer { .. }
        | ComType::GuidPointer
        | ComType::HString
        | ComType::RawPointer
        | ComType::ExactNullPointer
        | ComType::AllocatorPointer
        | ComType::ConsumedAllocatorPointer
        | ComType::InspectedAllocatorPointer
        | ComType::PointerAlias { .. }
        | ComType::Bstr
        | ComType::Variant
        | ComType::VariantByValue
        | ComType::SafeArray { .. }
        | ComType::PropVariant
        | ComType::DispatchParams
        | ComType::ExcepInfo
        | ComType::StatStg
        | ComType::FormatEtc
        | ComType::StgMedium
        | ComType::AudioFormat
        | ComType::ManagedInterface { .. }
        | ComType::CoTaskMemWideString
        | ComType::StringArray { .. }
        | ComType::TypedBuffer { .. }
        | ComType::OwningArray { .. } => None,
    }
}

pub(super) fn handle_input_type_pyi(name: &str) -> String {
    match name {
        "HGDIOBJ" => "HGDIOBJ | HBITMAP | HBRUSH | HFONT | HPEN | HRGN | HPALETTE".into(),
        "HMODULE" | "HINSTANCE" => "HMODULE | HINSTANCE".into(),
        _ => name.into(),
    }
}

pub(super) fn handle_input_symbols_pyi(name: &str) -> &'static [&'static str] {
    match name {
        "HGDIOBJ" => &[
            "HGDIOBJ", "HBITMAP", "HBRUSH", "HFONT", "HPEN", "HRGN", "HPALETTE",
        ],
        "HMODULE" | "HINSTANCE" => &["HMODULE", "HINSTANCE"],
        _ => &[],
    }
}

pub(super) fn input_type_pyi(typ: &ComType) -> String {
    match typ {
        ComType::Primitive(primitive) => match primitive {
            ComPrimitive::Bool => "bool",
            ComPrimitive::I8
            | ComPrimitive::U8
            | ComPrimitive::I16
            | ComPrimitive::U16
            | ComPrimitive::I32
            | ComPrimitive::U32
            | ComPrimitive::I64
            | ComPrimitive::U64 => "SupportsIndex",
            ComPrimitive::F32 | ComPrimitive::F64 => "float",
            ComPrimitive::Char16 => "str",
        }
        .into(),
        ComType::NativeIsize | ComType::NativeUsize | ComType::HResult => "SupportsIndex".into(),
        ComType::Win32Bool => "bool".into(),
        ComType::Guid | ComType::GuidPointer => "_GuidLike".into(),
        ComType::HString => "str".into(),
        ComType::Enum { name, .. } => format!("{name} | SupportsIndex"),
        ComType::ScalarAlias {
            name, underlying, ..
        } => match underlying {
            ComScalarRepr::Primitive(ComPrimitive::Bool) => name.clone(),
            ComScalarRepr::Primitive(ComPrimitive::F32 | ComPrimitive::F64) => name.clone(),
            ComScalarRepr::Primitive(ComPrimitive::Char16) => name.clone(),
            ComScalarRepr::Primitive(
                ComPrimitive::I8
                | ComPrimitive::U8
                | ComPrimitive::I16
                | ComPrimitive::U16
                | ComPrimitive::I32
                | ComPrimitive::U32
                | ComPrimitive::I64
                | ComPrimitive::U64,
            )
            | ComScalarRepr::NativeIsize
            | ComScalarRepr::NativeUsize => format!("{name} | SupportsIndex"),
        },
        ComType::RawPointer => "_Buffer".into(),
        ComType::ExactNullPointer => "None".into(),
        ComType::AllocatorPointer
        | ComType::ConsumedAllocatorPointer
        | ComType::InspectedAllocatorPointer => "DynComAllocation".into(),
        ComType::PointerAlias { name, kind, .. } => match kind {
            PointerAliasKind::HandleValue => handle_input_type_pyi(name),
            PointerAliasKind::DataPointer => name.clone(),
            PointerAliasKind::StringPointer(_) => name.clone(),
        },
        ComType::NativePod { layout } | ComType::NativePodPointer { layout } => layout.name.clone(),
        ComType::NativeUnionPointer { layout } => layout.name.clone(),
        ComType::Bstr => "str".into(),
        ComType::Variant | ComType::VariantByValue => "DynComVariant".into(),
        ComType::SafeArray { .. } => "DynComSafeArray".into(),
        ComType::PropVariant => "DynComPropVariant".into(),
        ComType::DispatchParams => "DynComDispatchParams".into(),
        ComType::ExcepInfo => "DynComExcepInfo".into(),
        ComType::StatStg => "DynComStatStg".into(),
        ComType::FormatEtc => "DynComFormatEtc".into(),
        ComType::StgMedium => "DynComStgMedium".into(),
        ComType::AudioFormat => "DynComAudioFormat".into(),
        ComType::ManagedInterface { .. } => "_ComInput".into(),
        ComType::CoTaskMemWideString => "str".into(),
        ComType::StringArray { .. } => "Sequence[str]".into(),
        ComType::TypedBuffer { element } => match element.as_ref() {
            ComType::NativePod { layout } => format!("{}Array", layout.name),
            ComType::Primitive(_)
            | ComType::NativeIsize
            | ComType::NativeUsize
            | ComType::Win32Bool
            | ComType::HResult
            | ComType::Guid
            | ComType::GuidPointer
            | ComType::HString
            | ComType::Enum { .. }
            | ComType::ScalarAlias { .. }
            | ComType::RawPointer
            | ComType::ExactNullPointer
            | ComType::AllocatorPointer
            | ComType::ConsumedAllocatorPointer
            | ComType::InspectedAllocatorPointer
            | ComType::PointerAlias { .. }
            | ComType::NativePodPointer { .. }
            | ComType::NativeUnionPointer { .. }
            | ComType::Bstr
            | ComType::Variant
            | ComType::VariantByValue
            | ComType::SafeArray { .. }
            | ComType::PropVariant
            | ComType::DispatchParams
            | ComType::ExcepInfo
            | ComType::StatStg
            | ComType::FormatEtc
            | ComType::StgMedium
            | ComType::AudioFormat
            | ComType::ManagedInterface { .. }
            | ComType::CoTaskMemWideString
            | ComType::StringArray { .. }
            | ComType::TypedBuffer { .. }
            | ComType::OwningArray { .. } => "_Buffer".into(),
        },
        ComType::OwningArray { element, interface } => interface.as_ref().map_or_else(
            || format!("Sequence[{}]", input_type_pyi(element)),
            |interface| format!("Sequence[{}]", interface.name),
        ),
    }
}

pub(super) fn param_input_type_pyi(param: &ProjectedComParam) -> String {
    let base = if param.direction == ComParamDirection::CallerOutputBuffer {
        "SupportsIndex".to_string()
    } else {
        input_type_pyi(&param.typ)
    };
    if param.nullable && base != "None" {
        format!("{base} | None")
    } else {
        base
    }
}

pub(super) fn output_type_pyi(typ: &ComType) -> String {
    match typ {
        ComType::Primitive(primitive) => match primitive {
            ComPrimitive::Bool => "bool",
            ComPrimitive::I8
            | ComPrimitive::U8
            | ComPrimitive::I16
            | ComPrimitive::U16
            | ComPrimitive::I32
            | ComPrimitive::U32
            | ComPrimitive::I64
            | ComPrimitive::U64 => "int",
            ComPrimitive::F32 | ComPrimitive::F64 => "float",
            ComPrimitive::Char16 => "str",
        }
        .into(),
        ComType::NativeIsize | ComType::NativeUsize | ComType::HResult => "int".into(),
        ComType::Win32Bool => "bool".into(),
        ComType::Guid | ComType::GuidPointer => "WinGUID".into(),
        ComType::HString => "str".into(),
        ComType::Enum { name, .. } => name.clone(),
        ComType::ScalarAlias { name, .. } => name.clone(),
        ComType::RawPointer => "int".into(),
        ComType::ExactNullPointer => "None".into(),
        ComType::AllocatorPointer
        | ComType::ConsumedAllocatorPointer
        | ComType::InspectedAllocatorPointer => "DynComAllocation".into(),
        ComType::PointerAlias { name, kind, .. } => match kind {
            PointerAliasKind::HandleValue if is_known_branded_handle_name(name) => name.clone(),
            PointerAliasKind::HandleValue | PointerAliasKind::DataPointer => "int".into(),
            PointerAliasKind::StringPointer(_) => "int".into(),
        },
        ComType::NativePod { layout } | ComType::NativePodPointer { layout } => layout.name.clone(),
        ComType::NativeUnionPointer { layout } => layout.name.clone(),
        ComType::Bstr | ComType::CoTaskMemWideString => "str".into(),
        ComType::Variant | ComType::VariantByValue => "DynComVariant".into(),
        ComType::SafeArray { .. } => "DynComSafeArray".into(),
        ComType::PropVariant => "DynComPropVariant".into(),
        ComType::DispatchParams => "DynComDispatchParams".into(),
        ComType::ExcepInfo => "DynComExcepInfo".into(),
        ComType::StatStg => "DynComStatStg".into(),
        ComType::FormatEtc => "DynComFormatEtc".into(),
        ComType::StgMedium => "DynComStgMedium".into(),
        ComType::AudioFormat => "DynComAudioFormat".into(),
        ComType::ManagedInterface { .. } => "DynComValue".into(),
        ComType::StringArray { .. } => "list[str]".into(),
        ComType::TypedBuffer { element } => match element.as_ref() {
            ComType::NativePod { layout } => format!("{}Array", layout.name),
            ComType::Primitive(_)
            | ComType::NativeIsize
            | ComType::NativeUsize
            | ComType::Win32Bool
            | ComType::HResult
            | ComType::Guid
            | ComType::GuidPointer
            | ComType::HString
            | ComType::Enum { .. }
            | ComType::ScalarAlias { .. }
            | ComType::RawPointer
            | ComType::ExactNullPointer
            | ComType::AllocatorPointer
            | ComType::ConsumedAllocatorPointer
            | ComType::InspectedAllocatorPointer
            | ComType::PointerAlias { .. }
            | ComType::NativePodPointer { .. }
            | ComType::NativeUnionPointer { .. }
            | ComType::Bstr
            | ComType::Variant
            | ComType::VariantByValue
            | ComType::SafeArray { .. }
            | ComType::PropVariant
            | ComType::DispatchParams
            | ComType::ExcepInfo
            | ComType::StatStg
            | ComType::FormatEtc
            | ComType::StgMedium
            | ComType::AudioFormat
            | ComType::ManagedInterface { .. }
            | ComType::CoTaskMemWideString
            | ComType::StringArray { .. }
            | ComType::TypedBuffer { .. }
            | ComType::OwningArray { .. } => "bytes".into(),
        },
        ComType::OwningArray { element, interface } => interface.as_ref().map_or_else(
            || format!("list[{}]", output_type_pyi(element)),
            |interface| format!("list[{}]", interface.name),
        ),
    }
}

pub(super) fn result_type_pyi(result: &ProjectedComResult) -> String {
    match &result.conversion {
        ResultConversion::Bstr | ResultConversion::CoTaskMemString(_) => "str".into(),
        ResultConversion::CoTaskMemData => "DynComAllocation | None".into(),
        ResultConversion::ManagedCom | ResultConversion::DynamicIidAdoption => "DynComValue".into(),
        ResultConversion::Value | ResultConversion::BorrowedHandle | ResultConversion::HString => {
            output_type_pyi(&result.typ)
        }
        ResultConversion::OwnedHandle(OwnedHandleCleanup::DeleteObject) => match &result.typ {
            ComType::PointerAlias {
                name,
                kind: PointerAliasKind::HandleValue,
                ..
            } if is_known_branded_handle_name(name) => format!("DynComOwnedHandle[{name}]"),
            _ => "DynComOwnedHandle[int]".into(),
        },
        ResultConversion::Buffer => match &result.typ {
            ComType::TypedBuffer { element } => match element.as_ref() {
                ComType::NativePod { layout } => format!("{}Array", layout.name),
                ComType::Primitive(_)
                | ComType::NativeIsize
                | ComType::NativeUsize
                | ComType::Win32Bool
                | ComType::HResult
                | ComType::Guid
                | ComType::GuidPointer
                | ComType::HString
                | ComType::Enum { .. }
                | ComType::ScalarAlias { .. }
                | ComType::RawPointer
                | ComType::ExactNullPointer
                | ComType::AllocatorPointer
                | ComType::ConsumedAllocatorPointer
                | ComType::InspectedAllocatorPointer
                | ComType::PointerAlias { .. }
                | ComType::NativePodPointer { .. }
                | ComType::NativeUnionPointer { .. }
                | ComType::Bstr
                | ComType::Variant
                | ComType::VariantByValue
                | ComType::SafeArray { .. }
                | ComType::PropVariant
                | ComType::DispatchParams
                | ComType::ExcepInfo
                | ComType::StatStg
                | ComType::FormatEtc
                | ComType::StgMedium
                | ComType::AudioFormat
                | ComType::ManagedInterface { .. }
                | ComType::CoTaskMemWideString
                | ComType::StringArray { .. }
                | ComType::TypedBuffer { .. }
                | ComType::OwningArray { .. } => "bytes".into(),
            },
            ComType::Primitive(_)
            | ComType::NativeIsize
            | ComType::NativeUsize
            | ComType::Win32Bool
            | ComType::HResult
            | ComType::Guid
            | ComType::GuidPointer
            | ComType::HString
            | ComType::Enum { .. }
            | ComType::ScalarAlias { .. }
            | ComType::RawPointer
            | ComType::ExactNullPointer
            | ComType::AllocatorPointer
            | ComType::ConsumedAllocatorPointer
            | ComType::InspectedAllocatorPointer
            | ComType::PointerAlias { .. }
            | ComType::NativePod { .. }
            | ComType::NativePodPointer { .. }
            | ComType::NativeUnionPointer { .. }
            | ComType::Bstr
            | ComType::Variant
            | ComType::VariantByValue
            | ComType::SafeArray { .. }
            | ComType::PropVariant
            | ComType::DispatchParams
            | ComType::ExcepInfo
            | ComType::StatStg
            | ComType::FormatEtc
            | ComType::StgMedium
            | ComType::AudioFormat
            | ComType::ManagedInterface { .. }
            | ComType::CoTaskMemWideString
            | ComType::StringArray { .. }
            | ComType::OwningArray { .. } => "bytes".into(),
        },
        ResultConversion::PlainArray => {
            let ComType::TypedBuffer { element } = &result.typ else {
                unreachable!("plain array result requires a typed-buffer result")
            };
            format!("list[{}]", output_type_pyi(element))
        }
        ResultConversion::EnumeratorArray { interface } => {
            let (element, projected_interface) = projected_array_parts(&result.typ);
            interface.as_ref().or(projected_interface).map_or_else(
                || format!("list[{}]", output_type_pyi(element)),
                |interface| format!("list[{}]", interface.name),
            )
        }
        ResultConversion::OwningArray { interface } => {
            let (element, projected_interface) = projected_array_parts(&result.typ);
            interface.as_ref().or(projected_interface).map_or_else(
                || format!("list[{}]", output_type_pyi(element)),
                |interface| format!("list[{}]", interface.name),
            )
        }
        ResultConversion::Variant => "DynComVariant".into(),
        ResultConversion::SafeArray => "DynComSafeArray".into(),
        ResultConversion::PropVariant => "DynComPropVariant".into(),
        ResultConversion::ExcepInfo => "DynComExcepInfo".into(),
        ResultConversion::StatStg => "DynComStatStg".into(),
        ResultConversion::FormatEtc => "DynComFormatEtc".into(),
        ResultConversion::StgMedium => "DynComStgMedium".into(),
        ResultConversion::AudioFormat => "DynComAudioFormat".into(),
        ResultConversion::MallocAllocation | ResultConversion::MallocReallocation => {
            "DynComAllocation | None".into()
        }
    }
}

pub(super) fn method_result_type_pyi(
    method: &ProjectedComMethod,
    result: &ProjectedComResult,
) -> String {
    let base = result_type_pyi(result);
    if nullable_result_param(method, result).is_some() && !base.ends_with(" | None") {
        format!("{base} | None")
    } else {
        base
    }
}

pub(super) fn nullable_result_param<'a>(
    method: &'a ProjectedComMethod,
    result: &ProjectedComResult,
) -> Option<&'a ProjectedComParam> {
    let ResultSource::Param(index) = result.source else {
        return None;
    };
    method.params[index]
        .nullable
        .then_some(&method.params[index])
}

pub(super) fn unwrap_callback_arg_py(param: &ProjectedComParam, expression: &str) -> String {
    match &param.typ {
        ComType::Bstr => format!("copy_callback_bstr({expression})"),
        ComType::GuidPointer => {
            if param.nullable {
                format!("(None if {expression}.is_null() else copy_callback_guid({expression}))")
            } else {
                format!("copy_callback_guid({expression})")
            }
        }
        ComType::NativePod { layout } => {
            format!(
                "{}.from_native({expression}.to_native_struct())",
                layout.name
            )
        }
        ComType::NativePodPointer { layout } => {
            format!(
                "(None if {expression}.is_null() else {}.from_native({expression}.to_native_struct()))",
                layout.name
            )
        }
        ComType::TypedBuffer { element } => match element.as_ref() {
            ComType::NativePod { layout } => format!(
                "{}Array.from_native({expression}.to_native_struct_array({}))",
                layout.name,
                native_pod_layout_py(layout)
            ),
            ComType::Primitive(_)
            | ComType::NativeIsize
            | ComType::NativeUsize
            | ComType::Win32Bool
            | ComType::HResult
            | ComType::Guid
            | ComType::GuidPointer
            | ComType::HString
            | ComType::Enum { .. }
            | ComType::ScalarAlias { .. }
            | ComType::RawPointer
            | ComType::ExactNullPointer
            | ComType::AllocatorPointer
            | ComType::ConsumedAllocatorPointer
            | ComType::InspectedAllocatorPointer
            | ComType::PointerAlias { .. }
            | ComType::NativePodPointer { .. }
            | ComType::NativeUnionPointer { .. }
            | ComType::Bstr
            | ComType::Variant
            | ComType::VariantByValue
            | ComType::SafeArray { .. }
            | ComType::PropVariant
            | ComType::DispatchParams
            | ComType::ExcepInfo
            | ComType::StatStg
            | ComType::FormatEtc
            | ComType::StgMedium
            | ComType::AudioFormat
            | ComType::ManagedInterface { .. }
            | ComType::CoTaskMemWideString
            | ComType::StringArray { .. }
            | ComType::TypedBuffer { .. }
            | ComType::OwningArray { .. } => format!("{expression}.to_bytes()"),
        },
        ComType::PointerAlias {
            kind: PointerAliasKind::StringPointer(StringEncoding::Wide),
            ..
        } => format!("copy_callback_wide_string({expression})"),
        ComType::PointerAlias {
            kind: PointerAliasKind::StringPointer(StringEncoding::Ansi),
            ..
        } => format!("copy_callback_ansi_string({expression})"),
        ComType::PointerAlias {
            kind: PointerAliasKind::HandleValue | PointerAliasKind::DataPointer,
            ..
        }
        | ComType::Primitive(_)
        | ComType::NativeIsize
        | ComType::NativeUsize
        | ComType::Win32Bool
        | ComType::HResult
        | ComType::Guid
        | ComType::HString
        | ComType::Enum { .. }
        | ComType::ScalarAlias { .. }
        | ComType::RawPointer
        | ComType::ExactNullPointer
        | ComType::AllocatorPointer
        | ComType::ConsumedAllocatorPointer
        | ComType::InspectedAllocatorPointer
        | ComType::NativeUnionPointer { .. }
        | ComType::Variant
        | ComType::VariantByValue
        | ComType::SafeArray { .. }
        | ComType::PropVariant
        | ComType::DispatchParams
        | ComType::ExcepInfo
        | ComType::StatStg
        | ComType::FormatEtc
        | ComType::StgMedium
        | ComType::AudioFormat
        | ComType::ManagedInterface { .. }
        | ComType::CoTaskMemWideString
        | ComType::StringArray { .. }
        | ComType::OwningArray { .. } => unwrap_value_py(&param.typ, expression),
    }
}

pub(super) fn wrap_callback_result_py(
    method: &ProjectedComMethod,
    result: &ProjectedComResult,
    variable: &str,
) -> String {
    match result.source {
        ResultSource::Param(index) => {
            let param = &method.params[index];
            let wrapped = wrap_arg_py(&param.typ, variable);
            if !param.nullable {
                return wrapped;
            }
            match &param.typ {
                ComType::NativePodPointer { .. } | ComType::AudioFormat => {
                    format!("(DynComValue.null_value() if {variable} is None else {wrapped})")
                }
                ComType::ManagedInterface { .. } => {
                    format!("unwrap_com_input({variable}, nullable=True)")
                }
                ComType::Bstr => format!("DynComValue.from_bstr({variable})"),
                ComType::TypedBuffer { .. } => {
                    format!("(DynComValue.null_buffer() if {variable} is None else {wrapped})")
                }
                ComType::GuidPointer => format!("DynComValue.from_refguid({variable})"),
                ComType::RawPointer => {
                    format!(
                        "(DynComValue.from_data_pointer(None) if {variable} is None else {wrapped})"
                    )
                }
                ComType::PointerAlias { kind, .. } => match kind {
                    PointerAliasKind::StringPointer(StringEncoding::Wide) => {
                        format!("DynComValue.from_pwstr({variable})")
                    }
                    PointerAliasKind::StringPointer(StringEncoding::Ansi) => {
                        format!("DynComValue.from_pstr({variable})")
                    }
                    PointerAliasKind::HandleValue | PointerAliasKind::DataPointer => {
                        format!(
                            "(DynComValue.from_data_pointer(None) if {variable} is None else {wrapped})"
                        )
                    }
                },
                ComType::AllocatorPointer
                | ComType::ConsumedAllocatorPointer
                | ComType::InspectedAllocatorPointer => wrapped,
                ComType::StringArray { encoding, .. } => match encoding {
                    StringEncoding::Wide => format!(
                        "(DynComValue.from_wide_string_array(None) if {variable} is None else {wrapped})"
                    ),
                    StringEncoding::Ansi => format!(
                        "(DynComValue.from_ansi_string_array(None) if {variable} is None else {wrapped})"
                    ),
                },
                ComType::Primitive(_)
                | ComType::NativeIsize
                | ComType::NativeUsize
                | ComType::Win32Bool
                | ComType::HResult
                | ComType::Guid
                | ComType::HString
                | ComType::Enum { .. }
                | ComType::ScalarAlias { .. }
                | ComType::ExactNullPointer
                | ComType::NativePod { .. }
                | ComType::NativeUnionPointer { .. }
                | ComType::Variant
                | ComType::VariantByValue
                | ComType::SafeArray { .. }
                | ComType::PropVariant
                | ComType::DispatchParams
                | ComType::ExcepInfo
                | ComType::StatStg
                | ComType::FormatEtc
                | ComType::StgMedium
                | ComType::CoTaskMemWideString
                | ComType::OwningArray { .. } => {
                    unreachable!("nullable callback result was validated")
                }
            }
        }
        ResultSource::DirectReturn => wrap_arg_py(&result.typ, variable),
    }
}

pub(super) fn callback_param_type_pyi(param: &ProjectedComParam) -> String {
    match &param.typ {
        ComType::Bstr => "str | None".into(),
        ComType::GuidPointer => {
            if param.nullable {
                "WinGUID | None".into()
            } else {
                "WinGUID".into()
            }
        }
        ComType::NativePod { layout } => layout.name.clone(),
        ComType::NativePodPointer { layout } => format!("{} | None", layout.name),
        ComType::PointerAlias {
            kind: PointerAliasKind::StringPointer(_),
            ..
        } => "str | None".into(),
        ComType::PointerAlias {
            name,
            kind: PointerAliasKind::HandleValue,
            ..
        } if is_known_branded_handle_name(name) => name.clone(),
        ComType::PointerAlias {
            kind: PointerAliasKind::HandleValue | PointerAliasKind::DataPointer,
            ..
        } => "int".into(),
        ComType::TypedBuffer { element } => match element.as_ref() {
            ComType::NativePod { layout } => format!("{}Array", layout.name),
            ComType::Primitive(_)
            | ComType::NativeIsize
            | ComType::NativeUsize
            | ComType::Win32Bool
            | ComType::HResult
            | ComType::Guid
            | ComType::GuidPointer
            | ComType::HString
            | ComType::Enum { .. }
            | ComType::ScalarAlias { .. }
            | ComType::RawPointer
            | ComType::ExactNullPointer
            | ComType::AllocatorPointer
            | ComType::ConsumedAllocatorPointer
            | ComType::InspectedAllocatorPointer
            | ComType::PointerAlias { .. }
            | ComType::NativePodPointer { .. }
            | ComType::NativeUnionPointer { .. }
            | ComType::Bstr
            | ComType::Variant
            | ComType::VariantByValue
            | ComType::SafeArray { .. }
            | ComType::PropVariant
            | ComType::DispatchParams
            | ComType::ExcepInfo
            | ComType::StatStg
            | ComType::FormatEtc
            | ComType::StgMedium
            | ComType::AudioFormat
            | ComType::ManagedInterface { .. }
            | ComType::CoTaskMemWideString
            | ComType::StringArray { .. }
            | ComType::TypedBuffer { .. }
            | ComType::OwningArray { .. } => "bytes".into(),
        },
        ComType::Primitive(_)
        | ComType::NativeIsize
        | ComType::NativeUsize
        | ComType::Win32Bool
        | ComType::HResult
        | ComType::Guid
        | ComType::HString
        | ComType::Enum { .. }
        | ComType::ScalarAlias { .. }
        | ComType::RawPointer
        | ComType::ExactNullPointer
        | ComType::AllocatorPointer
        | ComType::ConsumedAllocatorPointer
        | ComType::InspectedAllocatorPointer
        | ComType::NativeUnionPointer { .. }
        | ComType::Variant
        | ComType::VariantByValue
        | ComType::SafeArray { .. }
        | ComType::PropVariant
        | ComType::DispatchParams
        | ComType::ExcepInfo
        | ComType::StatStg
        | ComType::FormatEtc
        | ComType::StgMedium
        | ComType::AudioFormat
        | ComType::ManagedInterface { .. }
        | ComType::CoTaskMemWideString
        | ComType::StringArray { .. }
        | ComType::OwningArray { .. } => output_type_pyi(&param.typ),
    }
}

pub(super) fn callback_output_type_pyi(
    method: &ProjectedComMethod,
    result: &ProjectedComResult,
) -> String {
    match result.source {
        ResultSource::Param(index) => {
            let param = &method.params[index];
            let base = input_type_pyi(&param.typ);
            if param.nullable && base != "None" {
                format!("{base} | None")
            } else {
                base
            }
        }
        ResultSource::DirectReturn => input_type_pyi(&result.typ),
    }
}

pub(super) fn scalar_type_pyi(underlying: ComScalarRepr) -> &'static str {
    match underlying {
        ComScalarRepr::Primitive(ComPrimitive::Bool) => "bool",
        ComScalarRepr::Primitive(ComPrimitive::F32 | ComPrimitive::F64) => "float",
        ComScalarRepr::Primitive(ComPrimitive::Char16) => "str",
        ComScalarRepr::Primitive(
            ComPrimitive::I8
            | ComPrimitive::U8
            | ComPrimitive::I16
            | ComPrimitive::U16
            | ComPrimitive::I32
            | ComPrimitive::U32
            | ComPrimitive::I64
            | ComPrimitive::U64,
        )
        | ComScalarRepr::NativeIsize
        | ComScalarRepr::NativeUsize => "int",
    }
}

pub(super) fn native_pod_layout_py(layout: &NativePodLayout) -> String {
    format!("NATIVE_LAYOUT_{}", layout.name)
}

pub(super) fn native_pod_descriptor_py(layout: &NativePodLayout) -> String {
    let initializers = layout
        .initializers
        .iter()
        .map(|initializer| match initializer {
            NativePodInitializer::SizeOfLayout { field } => {
                format!("{{\"kind\":\"sizeOfLayout\",\"field\":\"{field}\"}}")
            }
        })
        .collect::<Vec<_>>()
        .join(",");
    let initializers = if initializers.is_empty() {
        String::new()
    } else {
        format!(",\"initializers\":[{initializers}]")
    };
    let descriptor = format!(
        "{{\"name\":\"{}.{}\"{},\"x86\":{},\"x64\":{},\"arm64\":{}}}",
        layout.namespace,
        layout.name,
        initializers,
        native_pod_architecture_json(&layout.x86),
        native_pod_architecture_json(&layout.x64),
        native_pod_architecture_json(&layout.arm64),
    );
    py_string_literal(&descriptor)
}

pub(super) fn native_union_layout_py(layout: &NativeUnionLayout) -> String {
    format!("NATIVE_UNION_LAYOUT_{}", layout.name)
}

pub(super) fn native_union_descriptor_py(layout: &NativeUnionLayout) -> String {
    let descriptor = format!(
        "{{\"name\":\"{}.{}\",\"x86\":{},\"x64\":{},\"arm64\":{}}}",
        layout.namespace,
        layout.name,
        native_union_architecture_json(&layout.x86),
        native_union_architecture_json(&layout.x64),
        native_union_architecture_json(&layout.arm64),
    );
    py_string_literal(&descriptor)
}

pub(super) fn py_string_literal(value: &str) -> String {
    serde_json::to_string(value).expect("serializing string literal cannot fail")
}

fn projected_array_parts(typ: &ComType) -> (&ComType, Option<&ProjectedInterfaceRef>) {
    match typ {
        ComType::TypedBuffer { element } => (element, None),
        ComType::OwningArray { element, interface } => (element, interface.as_ref()),
        ComType::Primitive(_)
        | ComType::NativeIsize
        | ComType::NativeUsize
        | ComType::Win32Bool
        | ComType::HResult
        | ComType::Guid
        | ComType::GuidPointer
        | ComType::HString
        | ComType::Enum { .. }
        | ComType::ScalarAlias { .. }
        | ComType::RawPointer
        | ComType::ExactNullPointer
        | ComType::AllocatorPointer
        | ComType::ConsumedAllocatorPointer
        | ComType::InspectedAllocatorPointer
        | ComType::PointerAlias { .. }
        | ComType::NativePod { .. }
        | ComType::NativePodPointer { .. }
        | ComType::NativeUnionPointer { .. }
        | ComType::Bstr
        | ComType::Variant
        | ComType::VariantByValue
        | ComType::SafeArray { .. }
        | ComType::PropVariant
        | ComType::DispatchParams
        | ComType::ExcepInfo
        | ComType::StatStg
        | ComType::FormatEtc
        | ComType::StgMedium
        | ComType::AudioFormat
        | ComType::ManagedInterface { .. }
        | ComType::CoTaskMemWideString
        | ComType::StringArray { .. } => {
            unreachable!("array result requires a projected array type")
        }
    }
}

fn enum_abi_type_py(underlying: ComEnumUnderlying) -> &'static str {
    match underlying {
        ComEnumUnderlying::I8 => "DynComType.i8()",
        ComEnumUnderlying::U8 => "DynComType.u8()",
        ComEnumUnderlying::I16 => "DynComType.i16()",
        ComEnumUnderlying::U16 => "DynComType.u16()",
        ComEnumUnderlying::I32 => "DynComType.i32()",
        ComEnumUnderlying::U32 => "DynComType.u32()",
        ComEnumUnderlying::I64 => "DynComType.i64()",
        ComEnumUnderlying::U64 => "DynComType.u64()",
    }
}

fn scalar_abi_type_py(underlying: ComScalarRepr) -> &'static str {
    match underlying {
        ComScalarRepr::Primitive(primitive) => match primitive {
            ComPrimitive::Bool => "DynComType.bool_type()",
            ComPrimitive::I8 => "DynComType.i8()",
            ComPrimitive::U8 => "DynComType.u8()",
            ComPrimitive::I16 => "DynComType.i16()",
            ComPrimitive::U16 => "DynComType.u16()",
            ComPrimitive::I32 => "DynComType.i32()",
            ComPrimitive::U32 => "DynComType.u32()",
            ComPrimitive::I64 => "DynComType.i64()",
            ComPrimitive::U64 => "DynComType.u64()",
            ComPrimitive::F32 => "DynComType.f32()",
            ComPrimitive::F64 => "DynComType.f64()",
            ComPrimitive::Char16 => "DynComType.char16()",
        },
        ComScalarRepr::NativeIsize => "DynComType.isize_type()",
        ComScalarRepr::NativeUsize => "DynComType.usize_type()",
    }
}

fn wrap_scalar_arg_py(underlying: ComScalarRepr, variable: &str) -> String {
    match underlying {
        ComScalarRepr::Primitive(primitive) => match primitive {
            ComPrimitive::Bool => format!("DynComValue.from_bool({variable})"),
            ComPrimitive::I8 => format!("DynComValue.from_i8({variable})"),
            ComPrimitive::U8 => format!("DynComValue.from_u8({variable})"),
            ComPrimitive::I16 => format!("DynComValue.from_i16({variable})"),
            ComPrimitive::U16 => format!("DynComValue.from_u16({variable})"),
            ComPrimitive::I32 => format!("DynComValue.from_i32({variable})"),
            ComPrimitive::U32 => format!("DynComValue.from_u32({variable})"),
            ComPrimitive::I64 => format!("DynComValue.from_i64({variable})"),
            ComPrimitive::U64 => format!("DynComValue.from_u64({variable})"),
            ComPrimitive::F32 => format!("DynComValue.from_f32({variable})"),
            ComPrimitive::F64 => format!("DynComValue.from_f64({variable})"),
            ComPrimitive::Char16 => format!("DynComValue.from_char16({variable})"),
        },
        ComScalarRepr::NativeIsize => format!("DynComValue.from_isize({variable})"),
        ComScalarRepr::NativeUsize => format!("DynComValue.from_usize({variable})"),
    }
}

fn unwrap_scalar_py(underlying: ComScalarRepr, expression: &str) -> String {
    match underlying {
        ComScalarRepr::Primitive(primitive) => match primitive {
            ComPrimitive::Bool => format!("{expression}.to_bool()"),
            ComPrimitive::I8
            | ComPrimitive::U8
            | ComPrimitive::I16
            | ComPrimitive::U16
            | ComPrimitive::I32
            | ComPrimitive::U32
            | ComPrimitive::I64
            | ComPrimitive::U64 => format!("{expression}.to_int()"),
            ComPrimitive::F32 | ComPrimitive::F64 => format!("{expression}.to_float()"),
            ComPrimitive::Char16 => format!("{expression}.to_char16()"),
        },
        ComScalarRepr::NativeIsize | ComScalarRepr::NativeUsize => format!("{expression}.to_int()"),
    }
}

fn wrap_enum_arg_py(underlying: ComEnumUnderlying, variable: &str) -> String {
    match underlying {
        ComEnumUnderlying::I8 => format!("DynComValue.from_i8({variable})"),
        ComEnumUnderlying::U8 => format!("DynComValue.from_u8({variable})"),
        ComEnumUnderlying::I16 => format!("DynComValue.from_i16({variable})"),
        ComEnumUnderlying::U16 => format!("DynComValue.from_u16({variable})"),
        ComEnumUnderlying::I32 => format!("DynComValue.from_i32({variable})"),
        ComEnumUnderlying::U32 => format!("DynComValue.from_u32({variable})"),
        ComEnumUnderlying::I64 => format!("DynComValue.from_i64({variable})"),
        ComEnumUnderlying::U64 => format!("DynComValue.from_u64({variable})"),
    }
}

fn enum_struct_fmt(underlying: ComEnumUnderlying) -> &'static str {
    match underlying {
        ComEnumUnderlying::I8 => "b",
        ComEnumUnderlying::U8 => "B",
        ComEnumUnderlying::I16 => "h",
        ComEnumUnderlying::U16 => "H",
        ComEnumUnderlying::I32 => "i",
        ComEnumUnderlying::U32 => "I",
        ComEnumUnderlying::I64 => "q",
        ComEnumUnderlying::U64 => "Q",
    }
}

fn primitive_struct_fmt(primitive: ComPrimitive) -> &'static str {
    match primitive {
        ComPrimitive::Bool => "?",
        ComPrimitive::I8 => "b",
        ComPrimitive::U8 => "B",
        ComPrimitive::I16 => "h",
        ComPrimitive::U16 | ComPrimitive::Char16 => "H",
        ComPrimitive::I32 => "i",
        ComPrimitive::U32 => "I",
        ComPrimitive::I64 => "q",
        ComPrimitive::U64 => "Q",
        ComPrimitive::F32 => "f",
        ComPrimitive::F64 => "d",
    }
}

fn native_pod_architecture_json(layout: &NativePodArchitectureLayout) -> String {
    let fields = layout
        .fields
        .iter()
        .map(|field| {
            format!(
                "{{\"name\":\"{}\",\"offset\":{},\"count\":{},\"type\":{}}}",
                field.name,
                field.offset,
                field.count,
                native_pod_field_type_json(&field.typ),
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{{\"size\":{},\"alignment\":{},\"fields\":[{}]}}",
        layout.size, layout.alignment, fields
    )
}

fn native_pod_field_type_json(typ: &NativePodFieldType) -> String {
    match typ {
        NativePodFieldType::Scalar(scalar) => {
            format!("{{\"kind\":\"{}\"}}", native_pod_scalar_name(*scalar))
        }
        NativePodFieldType::Guid => "{\"kind\":\"guid\"}".into(),
        NativePodFieldType::Pointer => "{\"kind\":\"pointer\"}".into(),
        NativePodFieldType::Struct { name, layout } => format!(
            "{{\"kind\":\"struct\",\"name\":\"{name}\",\"layout\":{}}}",
            native_pod_architecture_json(layout)
        ),
    }
}

fn native_union_architecture_json(layout: &NativeUnionArchitectureLayout) -> String {
    let fields = layout
        .fields
        .iter()
        .map(|field| {
            format!(
                "{{\"name\":\"{}\",\"count\":{},\"type\":{}}}",
                field.name,
                field.count,
                native_union_field_type_json(&field.typ),
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{{\"size\":{},\"alignment\":{},\"fields\":[{}]}}",
        layout.size, layout.alignment, fields
    )
}

fn native_union_field_type_json(typ: &NativeUnionFieldType) -> String {
    match typ {
        NativeUnionFieldType::Scalar(scalar) => {
            format!("{{\"kind\":\"{}\"}}", native_pod_scalar_name(*scalar))
        }
        NativeUnionFieldType::Guid => "{\"kind\":\"guid\"}".into(),
        NativeUnionFieldType::Pointer => "{\"kind\":\"pointer\"}".into(),
        NativeUnionFieldType::Struct { name, layout } => format!(
            "{{\"kind\":\"struct\",\"name\":\"{name}\",\"layout\":{}}}",
            native_pod_architecture_json(layout)
        ),
    }
}

fn native_pod_scalar_name(scalar: NativePodScalar) -> &'static str {
    match scalar {
        NativePodScalar::I8 => "i8",
        NativePodScalar::U8 => "u8",
        NativePodScalar::I16 => "i16",
        NativePodScalar::U16 => "u16",
        NativePodScalar::I32 => "i32",
        NativePodScalar::U32 => "u32",
        NativePodScalar::I64 => "i64",
        NativePodScalar::U64 => "u64",
        NativePodScalar::F32 => "f32",
        NativePodScalar::F64 => "f64",
        NativePodScalar::NativeIsize => "isize",
        NativePodScalar::NativeUsize => "usize",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codegen::com::ir::{NativePodField, NativePodFieldSemantics, NativeUnionField};

    fn sample_pod_layout() -> NativePodLayout {
        let arch = NativePodArchitectureLayout {
            size: 8,
            alignment: 4,
            fields: vec![
                NativePodField {
                    name: "x".into(),
                    offset: 0,
                    count: 1,
                    typ: NativePodFieldType::Scalar(NativePodScalar::I32),
                    semantics: NativePodFieldSemantics::Scalar,
                },
                NativePodField {
                    name: "y".into(),
                    offset: 4,
                    count: 1,
                    typ: NativePodFieldType::Scalar(NativePodScalar::I32),
                    semantics: NativePodFieldSemantics::Scalar,
                },
            ],
        };
        NativePodLayout {
            namespace: "Windows.Win32.Foundation".into(),
            name: "POINT".into(),
            initializers: Vec::new(),
            x86: arch.clone(),
            x64: arch.clone(),
            arm64: arch,
            nested_pods: Vec::new(),
            referenced_enums: Vec::new(),
        }
    }

    fn sample_union_layout() -> NativeUnionLayout {
        let arch = NativeUnionArchitectureLayout {
            size: 8,
            alignment: 8,
            fields: vec![
                NativeUnionField {
                    name: "u".into(),
                    count: 1,
                    typ: NativeUnionFieldType::Scalar(NativePodScalar::U64),
                    semantics: NativePodFieldSemantics::Scalar,
                },
                NativeUnionField {
                    name: "p".into(),
                    count: 1,
                    typ: NativeUnionFieldType::Pointer,
                    semantics: NativePodFieldSemantics::Pointer,
                },
            ],
        };
        NativeUnionLayout {
            namespace: "Tests".into(),
            name: "U".into(),
            x86: arch.clone(),
            x64: arch.clone(),
            arm64: arch,
            nested_pods: Vec::new(),
            referenced_enums: Vec::new(),
        }
    }

    #[test]
    fn exhaustive_com_type_mappings_produce_non_empty_python_abi_and_stubs() {
        let pod = sample_pod_layout();
        let union = sample_union_layout();
        let types = vec![
            ComType::Primitive(ComPrimitive::Bool),
            ComType::Primitive(ComPrimitive::I8),
            ComType::Primitive(ComPrimitive::U8),
            ComType::Primitive(ComPrimitive::I16),
            ComType::Primitive(ComPrimitive::U16),
            ComType::Primitive(ComPrimitive::I32),
            ComType::Primitive(ComPrimitive::U32),
            ComType::Primitive(ComPrimitive::I64),
            ComType::Primitive(ComPrimitive::U64),
            ComType::Primitive(ComPrimitive::F32),
            ComType::Primitive(ComPrimitive::F64),
            ComType::Primitive(ComPrimitive::Char16),
            ComType::NativeIsize,
            ComType::NativeUsize,
            ComType::Win32Bool,
            ComType::HResult,
            ComType::Guid,
            ComType::GuidPointer,
            ComType::HString,
            ComType::Enum {
                namespace: "Tests".into(),
                name: "Flags".into(),
                underlying: ComEnumUnderlying::U32,
                signed_bit_pattern_input: true,
            },
            ComType::ScalarAlias {
                namespace: "Tests".into(),
                name: "COLORREF".into(),
                underlying: ComScalarRepr::Primitive(ComPrimitive::U32),
            },
            ComType::RawPointer,
            ComType::ExactNullPointer,
            ComType::AllocatorPointer,
            ComType::ConsumedAllocatorPointer,
            ComType::InspectedAllocatorPointer,
            ComType::PointerAlias {
                namespace: "Tests".into(),
                name: "HWND".into(),
                kind: PointerAliasKind::HandleValue,
            },
            ComType::PointerAlias {
                namespace: "Tests".into(),
                name: "PWSTR".into(),
                kind: PointerAliasKind::StringPointer(StringEncoding::Wide),
            },
            ComType::PointerAlias {
                namespace: "Tests".into(),
                name: "PSTR".into(),
                kind: PointerAliasKind::StringPointer(StringEncoding::Ansi),
            },
            ComType::PointerAlias {
                namespace: "Tests".into(),
                name: "PSID".into(),
                kind: PointerAliasKind::DataPointer,
            },
            ComType::NativePod {
                layout: pod.clone(),
            },
            ComType::NativePodPointer {
                layout: pod.clone(),
            },
            ComType::NativeUnionPointer { layout: union },
            ComType::Bstr,
            ComType::Variant,
            ComType::VariantByValue,
            ComType::SafeArray {
                element: SafeArrayElement::Bstr,
            },
            ComType::PropVariant,
            ComType::DispatchParams,
            ComType::ExcepInfo,
            ComType::StatStg,
            ComType::FormatEtc,
            ComType::StgMedium,
            ComType::AudioFormat,
            ComType::ManagedInterface {
                iid: "00000000-0000-0000-0000-000000000046".into(),
            },
            ComType::CoTaskMemWideString,
            ComType::StringArray {
                encoding: StringEncoding::Wide,
                element_pointer_depth: 1,
                element_const: true,
            },
            ComType::TypedBuffer {
                element: Box::new(ComType::Primitive(ComPrimitive::U8)),
            },
            ComType::OwningArray {
                element: Box::new(ComType::Bstr),
                interface: None,
            },
        ];
        for typ in types {
            assert!(!abi_type_py(&typ).is_empty());
            assert!(!input_type_pyi(&typ).is_empty());
            assert!(!output_type_pyi(&typ).is_empty());
        }
    }
}
