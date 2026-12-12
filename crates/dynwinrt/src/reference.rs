// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(unsafe_op_in_unsafe_fn)]

use core::ffi::c_void;
use std::ptr;

use windows::Foundation::{
    DateTime, IPropertyValue, IPropertyValue_Vtbl, Point, PropertyType, Rect, Size, TimeSpan,
};
use windows::Win32::System::Com::CoTaskMemAlloc;
use windows_core::{GUID, HRESULT, HSTRING, IInspectable, IInspectable_Vtbl, IUnknown, Interface};

use crate::com_helpers::{
    E_FAIL, E_NOINTERFACE, E_NOTIMPL, E_OUTOFMEMORY, E_POINTER, IInspectableVtbl, S_OK,
};
use crate::metadata_table::{IREFERENCE, TypeHandle, TypeKind};
use crate::property_value::{PropertyValueData, box_hstring_property_value, box_property_value};
use crate::{Error, Result, WinRTValue};

#[repr(C)]
struct ReferenceVtbl {
    base: IInspectableVtbl,
    get_value: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
}

#[repr(C)]
struct DynamicReference {
    vtable_ref: *const ReferenceVtbl,
    vtable_pv: *const IPropertyValue_Vtbl,
    ref_count: windows_core::imp::RefCount,
    iid: GUID,
    agile: bool,
    value_type: TypeHandle,
    value: WinRTValue,
}

// Safety: `DynamicReference` is immutable after publication and ref-counted
// atomically. When `value` is a struct containing a non-agile COM pointer,
// `agile` is false so `IAgileObject` and FTM `IMarshal` return E_NOINTERFACE.
unsafe impl Send for DynamicReference {}
unsafe impl Sync for DynamicReference {}

#[derive(Clone, Copy)]
enum NumericBits {
    Signed(i64),
    Unsigned(u64),
}

macro_rules! pv_numeric_getter {
    ($fn_name:ident, $target:ty) => {
        unsafe extern "system" fn $fn_name(this: *mut c_void, result: *mut $target) -> HRESULT {
            if result.is_null() {
                return E_POINTER;
            }
            let me = Self::from_pv_ptr(this);
            match me.numeric_bits() {
                Some(NumericBits::Signed(v)) => {
                    result.write(v as $target);
                    S_OK
                }
                Some(NumericBits::Unsigned(v)) => {
                    result.write(v as $target);
                    S_OK
                }
                None => {
                    result.write(0 as $target);
                    E_NOTIMPL
                }
            }
        }
    };
}

macro_rules! pv_unsupported_scalar {
    ($fn_name:ident, $target:ty, $zero:expr) => {
        unsafe extern "system" fn $fn_name(_this: *mut c_void, result: *mut $target) -> HRESULT {
            if result.is_null() {
                return E_POINTER;
            }
            result.write($zero);
            E_NOTIMPL
        }
    };
}

macro_rules! pv_unsupported_array {
    ($fn_name:ident, $elem:ty) => {
        unsafe extern "system" fn $fn_name(
            _this: *mut c_void,
            count: *mut u32,
            values: *mut *mut $elem,
        ) -> HRESULT {
            if !count.is_null() {
                count.write(0);
            }
            if !values.is_null() {
                values.write(ptr::null_mut());
            }
            if count.is_null() || values.is_null() {
                return E_POINTER;
            }
            E_NOTIMPL
        }
    };
}

impl DynamicReference {
    const VTBL_REF: ReferenceVtbl = ReferenceVtbl {
        base: IInspectableVtbl {
            base: windows_core::IUnknown_Vtbl {
                QueryInterface: Self::qi_ref,
                AddRef: Self::add_ref_ref,
                Release: Self::release_ref,
            },
            get_iids: Self::get_iids_ref,
            get_runtime_class_name: Self::get_runtime_class_name_ref,
            get_trust_level: Self::get_trust_level_ref,
        },
        get_value: Self::get_value,
    };

    const VTBL_PV: IPropertyValue_Vtbl = IPropertyValue_Vtbl {
        base__: IInspectable_Vtbl {
            base: windows_core::IUnknown_Vtbl {
                QueryInterface: Self::qi_pv,
                AddRef: Self::add_ref_pv,
                Release: Self::release_pv,
            },
            GetIids: Self::get_iids_pv,
            GetRuntimeClassName: Self::get_runtime_class_name_pv,
            GetTrustLevel: Self::get_trust_level_pv,
        },
        Type: Self::pv_type,
        IsNumericScalar: Self::pv_is_numeric_scalar,
        GetUInt8: Self::pv_get_u8,
        GetInt16: Self::pv_get_i16,
        GetUInt16: Self::pv_get_u16,
        GetInt32: Self::pv_get_i32,
        GetUInt32: Self::pv_get_u32,
        GetInt64: Self::pv_get_i64,
        GetUInt64: Self::pv_get_u64,
        GetSingle: Self::pv_get_f32,
        GetDouble: Self::pv_get_f64,
        GetChar16: Self::pv_get_char16,
        GetBoolean: Self::pv_get_bool,
        GetString: Self::pv_get_string,
        GetGuid: Self::pv_get_guid,
        GetDateTime: Self::pv_get_date_time,
        GetTimeSpan: Self::pv_get_time_span,
        GetPoint: Self::pv_get_point,
        GetSize: Self::pv_get_size,
        GetRect: Self::pv_get_rect,
        GetUInt8Array: Self::pv_get_u8_array,
        GetInt16Array: Self::pv_get_i16_array,
        GetUInt16Array: Self::pv_get_u16_array,
        GetInt32Array: Self::pv_get_i32_array,
        GetUInt32Array: Self::pv_get_u32_array,
        GetInt64Array: Self::pv_get_i64_array,
        GetUInt64Array: Self::pv_get_u64_array,
        GetSingleArray: Self::pv_get_f32_array,
        GetDoubleArray: Self::pv_get_f64_array,
        GetChar16Array: Self::pv_get_char16_array,
        GetBooleanArray: Self::pv_get_bool_array,
        GetStringArray: Self::pv_get_string_array,
        GetInspectableArray: Self::pv_get_inspectable_array,
        GetGuidArray: Self::pv_get_guid_array,
        GetDateTimeArray: Self::pv_get_date_time_array,
        GetTimeSpanArray: Self::pv_get_time_span_array,
        GetPointArray: Self::pv_get_point_array,
        GetSizeArray: Self::pv_get_size_array,
        GetRectArray: Self::pv_get_rect_array,
    };

    fn create(value: WinRTValue, value_type: TypeHandle, iid: GUID, agile: bool) -> IUnknown {
        let reference = Box::new(Self {
            vtable_ref: &Self::VTBL_REF,
            vtable_pv: &Self::VTBL_PV,
            ref_count: windows_core::imp::RefCount::new(1),
            iid,
            agile,
            value_type,
            value,
        });
        unsafe { IUnknown::from_raw(Box::into_raw(reference) as *mut c_void) }
    }

    unsafe fn from_ref_ptr(this: *mut c_void) -> &'static Self {
        &*(this as *const Self)
    }

    unsafe fn from_pv_ptr(this: *mut c_void) -> &'static Self {
        let base = (this as *const *const c_void).sub(1) as *const Self;
        &*base
    }

    fn identity_ptr(&self) -> *mut c_void {
        self as *const Self as *mut c_void
    }

    fn pv_ptr(&self) -> *mut c_void {
        unsafe { (self.identity_ptr() as *const *const c_void).add(1) as *mut c_void }
    }

    fn numeric_bits(&self) -> Option<NumericBits> {
        match (self.value_type.kind(), &self.value) {
            (TypeKind::I8, WinRTValue::I8(v)) => Some(NumericBits::Signed(i64::from(*v))),
            (TypeKind::Enum(_), WinRTValue::Enum { value, .. }) => {
                if self.value_type.underlying_kind() == TypeKind::U32 {
                    Some(NumericBits::Unsigned(u64::from(*value as u32)))
                } else {
                    Some(NumericBits::Signed(i64::from(*value)))
                }
            }
            (TypeKind::Enum(_), WinRTValue::I32(v)) => Some(NumericBits::Signed(i64::from(*v))),
            (TypeKind::Enum(_), WinRTValue::U32(v)) => Some(NumericBits::Unsigned(u64::from(*v))),
            _ => None,
        }
    }

    unsafe fn qi_impl(me: &Self, iid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
        if ppv.is_null() {
            return E_POINTER;
        }
        *ppv = ptr::null_mut();
        if iid.is_null() {
            return E_POINTER;
        }
        let iid = &*iid;
        let identity = me.identity_ptr();
        if *iid == IUnknown::IID
            || *iid == IInspectable::IID
            || *iid == me.iid
            || (me.agile && *iid == windows_core::imp::IAgileObject::IID)
        {
            *ppv = identity;
            me.ref_count.add_ref();
            S_OK
        } else if *iid == IPropertyValue::IID {
            *ppv = me.pv_ptr();
            me.ref_count.add_ref();
            S_OK
        } else if me.agile && *iid == windows_core::imp::IMarshal::IID {
            me.ref_count.add_ref();
            windows_core::imp::marshaler(IUnknown::from_raw(identity), ppv)
        } else {
            E_NOINTERFACE
        }
    }

    unsafe fn release_impl(me: &Self) -> u32 {
        let remaining = me.ref_count.release();
        if remaining == 0 {
            drop(Box::from_raw(me.identity_ptr() as *mut Self));
        }
        remaining
    }

    unsafe extern "system" fn qi_ref(
        this: *mut c_void,
        iid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> HRESULT {
        Self::qi_impl(Self::from_ref_ptr(this), iid, ppv)
    }

    unsafe extern "system" fn add_ref_ref(this: *mut c_void) -> u32 {
        Self::from_ref_ptr(this).ref_count.add_ref()
    }

    unsafe extern "system" fn release_ref(this: *mut c_void) -> u32 {
        Self::release_impl(Self::from_ref_ptr(this))
    }

    unsafe extern "system" fn qi_pv(
        this: *mut c_void,
        iid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> HRESULT {
        Self::qi_impl(Self::from_pv_ptr(this), iid, ppv)
    }

    unsafe extern "system" fn add_ref_pv(this: *mut c_void) -> u32 {
        Self::from_pv_ptr(this).ref_count.add_ref()
    }

    unsafe extern "system" fn release_pv(this: *mut c_void) -> u32 {
        Self::release_impl(Self::from_pv_ptr(this))
    }

    unsafe fn get_iids_impl(me: &Self, count: *mut u32, result: *mut *mut GUID) -> HRESULT {
        if !count.is_null() {
            count.write(0);
        }
        if !result.is_null() {
            result.write(ptr::null_mut());
        }
        if count.is_null() || result.is_null() {
            return E_POINTER;
        }
        let iids = [me.iid, IPropertyValue::IID];
        let allocation = CoTaskMemAlloc(size_of_val(&iids)).cast::<GUID>();
        if allocation.is_null() {
            return E_OUTOFMEMORY;
        }
        ptr::copy_nonoverlapping(iids.as_ptr(), allocation, iids.len());
        count.write(iids.len() as u32);
        result.write(allocation);
        S_OK
    }

    unsafe extern "system" fn get_iids_ref(
        this: *mut c_void,
        count: *mut u32,
        result: *mut *mut GUID,
    ) -> HRESULT {
        Self::get_iids_impl(Self::from_ref_ptr(this), count, result)
    }

    unsafe extern "system" fn get_iids_pv(
        this: *mut c_void,
        count: *mut u32,
        result: *mut *mut GUID,
    ) -> HRESULT {
        Self::get_iids_impl(Self::from_pv_ptr(this), count, result)
    }

    unsafe extern "system" fn get_runtime_class_name_ref(
        _this: *mut c_void,
        name: *mut *mut c_void,
    ) -> HRESULT {
        if name.is_null() {
            return E_POINTER;
        }
        *name = ptr::null_mut();
        S_OK
    }

    unsafe extern "system" fn get_runtime_class_name_pv(
        this: *mut c_void,
        name: *mut *mut c_void,
    ) -> HRESULT {
        Self::get_runtime_class_name_ref(Self::from_pv_ptr(this).identity_ptr(), name)
    }

    unsafe extern "system" fn get_trust_level_ref(_this: *mut c_void, level: *mut i32) -> HRESULT {
        if level.is_null() {
            return E_POINTER;
        }
        *level = 0;
        S_OK
    }

    unsafe extern "system" fn get_trust_level_pv(this: *mut c_void, level: *mut i32) -> HRESULT {
        Self::get_trust_level_ref(Self::from_pv_ptr(this).identity_ptr(), level)
    }

    unsafe extern "system" fn get_value(this: *mut c_void, result: *mut c_void) -> HRESULT {
        if result.is_null() {
            return E_POINTER;
        }

        let reference = Self::from_ref_ptr(this);
        if write_abi_value(&reference.value_type, &reference.value, result) {
            S_OK
        } else {
            E_FAIL
        }
    }

    unsafe extern "system" fn pv_type(this: *mut c_void, result: *mut PropertyType) -> HRESULT {
        if result.is_null() {
            return E_POINTER;
        }
        let _ = Self::from_pv_ptr(this);
        result.write(PropertyType::OtherType);
        S_OK
    }

    unsafe extern "system" fn pv_is_numeric_scalar(
        this: *mut c_void,
        result: *mut bool,
    ) -> HRESULT {
        if result.is_null() {
            return E_POINTER;
        }
        let me = Self::from_pv_ptr(this);
        result.write(me.numeric_bits().is_some());
        S_OK
    }

    pv_numeric_getter!(pv_get_u8, u8);
    pv_numeric_getter!(pv_get_i16, i16);
    pv_numeric_getter!(pv_get_u16, u16);
    pv_numeric_getter!(pv_get_i32, i32);
    pv_numeric_getter!(pv_get_u32, u32);
    pv_numeric_getter!(pv_get_i64, i64);
    pv_numeric_getter!(pv_get_u64, u64);
    pv_numeric_getter!(pv_get_f32, f32);
    pv_numeric_getter!(pv_get_f64, f64);

    pv_unsupported_scalar!(pv_get_char16, u16, 0);
    pv_unsupported_scalar!(pv_get_bool, bool, false);
    pv_unsupported_scalar!(pv_get_string, *mut c_void, ptr::null_mut());
    pv_unsupported_scalar!(pv_get_guid, GUID, GUID::zeroed());
    pv_unsupported_scalar!(pv_get_date_time, DateTime, DateTime::default());
    pv_unsupported_scalar!(pv_get_time_span, TimeSpan, TimeSpan::default());
    pv_unsupported_scalar!(pv_get_point, Point, Point::default());
    pv_unsupported_scalar!(pv_get_size, Size, Size::default());
    pv_unsupported_scalar!(pv_get_rect, Rect, Rect::default());

    pv_unsupported_array!(pv_get_u8_array, u8);
    pv_unsupported_array!(pv_get_i16_array, i16);
    pv_unsupported_array!(pv_get_u16_array, u16);
    pv_unsupported_array!(pv_get_i32_array, i32);
    pv_unsupported_array!(pv_get_u32_array, u32);
    pv_unsupported_array!(pv_get_i64_array, i64);
    pv_unsupported_array!(pv_get_u64_array, u64);
    pv_unsupported_array!(pv_get_f32_array, f32);
    pv_unsupported_array!(pv_get_f64_array, f64);
    pv_unsupported_array!(pv_get_char16_array, u16);
    pv_unsupported_array!(pv_get_bool_array, bool);
    pv_unsupported_array!(pv_get_string_array, HSTRING);
    pv_unsupported_array!(pv_get_inspectable_array, IInspectable);
    pv_unsupported_array!(pv_get_guid_array, GUID);
    pv_unsupported_array!(pv_get_date_time_array, DateTime);
    pv_unsupported_array!(pv_get_time_span_array, TimeSpan);
    pv_unsupported_array!(pv_get_point_array, Point);
    pv_unsupported_array!(pv_get_size_array, Size);
    pv_unsupported_array!(pv_get_rect_array, Rect);
}

fn try_box_system_property_value(
    value_type: &TypeHandle,
    value: &WinRTValue,
) -> Option<Result<WinRTValue>> {
    let data = match (value_type.kind(), value) {
        (TypeKind::U8, WinRTValue::U8(v)) => PropertyValueData::UInt8(*v),
        (TypeKind::I16, WinRTValue::I16(v)) => PropertyValueData::Int16(*v),
        (TypeKind::U16, WinRTValue::U16(v)) => PropertyValueData::UInt16(*v),
        (TypeKind::I32, WinRTValue::I32(v)) => PropertyValueData::Int32(*v),
        (TypeKind::U32, WinRTValue::U32(v)) => PropertyValueData::UInt32(*v),
        (TypeKind::I64, WinRTValue::I64(v)) => PropertyValueData::Int64(*v),
        (TypeKind::U64, WinRTValue::U64(v)) => PropertyValueData::UInt64(*v),
        (TypeKind::F32, WinRTValue::F32(v)) => PropertyValueData::Single(*v),
        (TypeKind::F64, WinRTValue::F64(v)) => PropertyValueData::Double(*v),
        (TypeKind::Char16, WinRTValue::U16(v)) => PropertyValueData::Char16(*v),
        (TypeKind::Bool, WinRTValue::Bool(v)) => PropertyValueData::Boolean(*v),
        (TypeKind::HString, WinRTValue::HString(v)) => {
            return Some(box_hstring_property_value(v));
        }
        (TypeKind::Guid, WinRTValue::Guid(v)) => PropertyValueData::Guid(*v),
        (TypeKind::Struct(id), WinRTValue::Struct(data)) => {
            let (name, fields) = value_type.table().get_struct_name_and_fields(id);
            match (name.as_str(), fields.as_slice()) {
                ("Windows.Foundation.DateTime", [TypeKind::I64]) => {
                    PropertyValueData::DateTime(DateTime {
                        UniversalTime: data.get_field::<i64>(0),
                    })
                }
                ("Windows.Foundation.TimeSpan", [TypeKind::I64]) => {
                    PropertyValueData::TimeSpan(TimeSpan {
                        Duration: data.get_field::<i64>(0),
                    })
                }
                ("Windows.Foundation.Point", [TypeKind::F32, TypeKind::F32]) => {
                    PropertyValueData::Point(Point {
                        X: data.get_field::<f32>(0),
                        Y: data.get_field::<f32>(1),
                    })
                }
                ("Windows.Foundation.Size", [TypeKind::F32, TypeKind::F32]) => {
                    PropertyValueData::Size(Size {
                        Width: data.get_field::<f32>(0),
                        Height: data.get_field::<f32>(1),
                    })
                }
                (
                    "Windows.Foundation.Rect",
                    [TypeKind::F32, TypeKind::F32, TypeKind::F32, TypeKind::F32],
                ) => PropertyValueData::Rect(Rect {
                    X: data.get_field::<f32>(0),
                    Y: data.get_field::<f32>(1),
                    Width: data.get_field::<f32>(2),
                    Height: data.get_field::<f32>(3),
                }),
                _ => return None,
            }
        }
        _ => return None,
    };
    Some(box_property_value(&data))
}

unsafe fn struct_bytes_are_agile(handle: &TypeHandle, base: *const u8) -> bool {
    if !matches!(handle.kind(), TypeKind::Struct(_)) {
        return true;
    }
    let count = handle.field_count();
    for i in 0..count {
        let field_type = handle.field_type(i);
        let offset = handle.field_offset(i);
        match field_type.kind() {
            kind if kind.is_com_pointer() => {
                let raw = *(base.add(offset) as *const *mut c_void);
                if !raw.is_null() {
                    let borrowed = IUnknown::from_raw_borrowed(&raw).unwrap();
                    let mut agile = ptr::null_mut();
                    let hr = borrowed.query(&windows_core::imp::IAgileObject::IID, &mut agile);
                    if hr.is_err() || agile.is_null() {
                        return false;
                    }
                    drop(IUnknown::from_raw(agile));
                }
            }
            TypeKind::Struct(_) => {
                if !struct_bytes_are_agile(&field_type, base.add(offset)) {
                    return false;
                }
            }
            _ => {}
        }
    }
    true
}

fn is_value_agile(value_type: &TypeHandle, value: &WinRTValue) -> bool {
    match (value_type.kind(), value) {
        (TypeKind::Struct(_), WinRTValue::Struct(data)) => unsafe {
            struct_bytes_are_agile(value_type, data.as_ptr())
        },
        _ => true,
    }
}

fn value_matches_type(value_type: &TypeHandle, value: &WinRTValue) -> bool {
    match (value_type.kind(), value) {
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
        | (TypeKind::HResult, WinRTValue::HResult(_))
        | (TypeKind::HResult, WinRTValue::I32(_)) => true,
        (TypeKind::Enum(_), WinRTValue::Enum { type_handle, .. }) => type_handle == value_type,
        (TypeKind::Enum(_), value) => value.get_type_kind() == value_type.underlying_kind(),
        (TypeKind::Struct(_), WinRTValue::Struct(data)) => data.type_handle() == value_type,
        _ => false,
    }
}

unsafe fn write_abi_value(
    value_type: &TypeHandle,
    value: &WinRTValue,
    result: *mut c_void,
) -> bool {
    match (value_type.kind(), value) {
        (TypeKind::Bool, WinRTValue::Bool(value)) => (result as *mut u8).write(u8::from(*value)),
        (TypeKind::I8, WinRTValue::I8(value)) => (result as *mut i8).write(*value),
        (TypeKind::U8, WinRTValue::U8(value)) => (result as *mut u8).write(*value),
        (TypeKind::I16, WinRTValue::I16(value)) => (result as *mut i16).write(*value),
        (TypeKind::U16 | TypeKind::Char16, WinRTValue::U16(value)) => {
            (result as *mut u16).write(*value)
        }
        (TypeKind::I32, WinRTValue::I32(value)) | (TypeKind::Enum(_), WinRTValue::I32(value)) => {
            (result as *mut i32).write(*value)
        }
        (TypeKind::Enum(_), WinRTValue::Enum { value, .. }) => (result as *mut i32).write(*value),
        (TypeKind::U32 | TypeKind::Enum(_), WinRTValue::U32(value)) => {
            (result as *mut u32).write(*value)
        }
        (TypeKind::I64, WinRTValue::I64(value)) => (result as *mut i64).write(*value),
        (TypeKind::U64, WinRTValue::U64(value)) => (result as *mut u64).write(*value),
        (TypeKind::F32, WinRTValue::F32(value)) => (result as *mut f32).write(*value),
        (TypeKind::F64, WinRTValue::F64(value)) => (result as *mut f64).write(*value),
        (TypeKind::Guid, WinRTValue::Guid(value)) => (result as *mut GUID).write(*value),
        (TypeKind::HResult, WinRTValue::HResult(value)) => (result as *mut HRESULT).write(*value),
        (TypeKind::HResult, WinRTValue::I32(value)) => {
            (result as *mut HRESULT).write(HRESULT(*value))
        }
        (TypeKind::HString, WinRTValue::HString(value)) => {
            (result as *mut windows_core::HSTRING).write(value.clone())
        }
        (TypeKind::Struct(_), WinRTValue::Struct(data)) => data.copy_to_abi(result),
        _ => return false,
    }
    true
}

/// Box a WinRT value as `IReference<T>`.
///
/// Null values and existing COM wrappers pass through unchanged.
pub fn box_ireference(value: WinRTValue, value_type: TypeHandle) -> Result<WinRTValue> {
    match value {
        // Preserve null and legacy wrapper inputs; method invocation performs
        // the final QueryInterface against the declared IReference<T>.
        WinRTValue::Null | WinRTValue::Object(_) => return Ok(value),
        _ => {}
    }

    if !value_matches_type(&value_type, &value) {
        return Err(Error::InvalidType(value_type.kind(), value.get_type_kind()));
    }

    let table = value_type.table();
    let generic = table.generic(IREFERENCE, 1);
    let reference_type = table.parameterized(&generic, std::slice::from_ref(&value_type));
    let iid = reference_type
        .iid()
        .ok_or_else(|| Error::TypeNotFound("Windows.Foundation.IReference<T>".into()))?;

    if let Some(boxed) = try_box_system_property_value(&value_type, &value) {
        // System PropertyValue::Create* returns IInspectable whose default vtable
        // slot 6 is IPropertyValue::get_Type. QI to IReference<T> so callers that
        // invoke slot 6 directly on the returned WinRTValue::Object hit get_Value.
        let casted = boxed?.cast(&iid)?;
        return match casted {
            WinRTValue::Object(obj) => {
                Ok(unsafe { WinRTValue::object_from_verified_abi(obj.into_unknown(), iid, true) })
            }
            other => Ok(other),
        };
    }

    crate::apartment::ensure_winrt_apartment()?;
    let agile = is_value_agile(&value_type, &value);
    Ok(unsafe {
        WinRTValue::object_from_verified_abi(
            DynamicReference::create(value, value_type, iid, agile),
            iid,
            true,
        )
    })
}

#[cfg(test)]
mod tests {
    use windows::Foundation::{IReference, Point, PropertyType};
    use windows_core::HSTRING;

    use super::*;
    use crate::{MetadataTable, MethodSignature};

    #[test]
    fn boxes_primitive_and_string_values() {
        let table = MetadataTable::new();

        let value = box_ireference(WinRTValue::U32(17), table.u32_type()).unwrap();
        let reference: IReference<u32> = value.as_object().unwrap().cast().unwrap();
        assert_eq!(reference.Value().unwrap(), 17);

        let value =
            box_ireference(WinRTValue::HString(HSTRING::from("hello")), table.hstring()).unwrap();
        let reference: IReference<HSTRING> = value.as_object().unwrap().cast().unwrap();
        assert_eq!(reference.Value().unwrap(), "hello");
    }

    #[test]
    fn stores_reference_object_fields_with_owned_lifetime() {
        let table = MetadataTable::new();
        let value_type = table.u64_type();
        let generic = table.generic(IREFERENCE, 1);
        let reference_type = table.parameterized(&generic, std::slice::from_ref(&value_type));
        let holder_type = table.struct_type("Test.OptionalUInt64Holder", &[reference_type.clone()]);
        let mut holder = holder_type.default_value();
        let boxed = box_ireference(WinRTValue::U64(17), value_type.clone()).unwrap();
        let boxed_object = boxed.as_object().unwrap();

        holder
            .set_field_object(0, Some(&boxed_object))
            .expect("store reference object");
        drop(boxed);
        drop(boxed_object);
        let stored = holder
            .get_field_object(0)
            .expect("read reference field")
            .expect("non-null reference field");
        let interface = table
            .register_interface(
                "IReference_UInt64_Struct_Test",
                reference_type.iid().unwrap(),
            )
            .add_method(
                "get_Value",
                MethodSignature::new(&table).add_out(value_type),
            );
        let result = interface
            .method(6)
            .unwrap()
            .invoke(stored.as_raw(), &[])
            .unwrap();
        assert!(matches!(result[0], WinRTValue::U64(17)));

        let incompatible = box_ireference(WinRTValue::U32(9), table.u32_type()).unwrap();
        let incompatible_object = incompatible.as_object().unwrap();
        assert!(
            holder
                .set_field_object(0, Some(&incompatible_object))
                .is_err()
        );
        let unchanged = holder
            .get_field_object(0)
            .unwrap()
            .expect("failed replacement must preserve the old field");
        let result = interface
            .method(6)
            .unwrap()
            .invoke(unchanged.as_raw(), &[])
            .unwrap();
        assert!(matches!(result[0], WinRTValue::U64(17)));

        holder
            .set_field_object(0, None)
            .expect("clear reference object");
        assert!(holder.get_field_object(0).unwrap().is_none());
        assert!(
            table
                .struct_type("Test.ScalarHolder", &[table.u32_type()])
                .default_value()
                .get_field_object(0)
                .is_err()
        );
    }

    #[test]
    fn boxes_enum_and_struct_values() {
        let table = MetadataTable::new();
        let enum_type = table.enum_type(
            "Windows.Foundation.PropertyType",
            vec![("UInt8".into(), PropertyType::UInt8.0)],
        );
        let value = box_ireference(
            WinRTValue::Enum {
                value: PropertyType::UInt8.0,
                type_handle: enum_type.clone(),
            },
            enum_type,
        )
        .unwrap();
        let reference: IReference<PropertyType> = value.as_object().unwrap().cast().unwrap();
        assert_eq!(reference.Value().unwrap(), PropertyType::UInt8);

        let struct_type = table.struct_type(
            "Windows.Foundation.Point",
            &[table.f32_type(), table.f32_type()],
        );
        let mut data = struct_type.default_value();
        data.set_field(0, 1.5f32);
        data.set_field(1, 2.5f32);
        let value = box_ireference(WinRTValue::Struct(data), struct_type.clone()).unwrap();
        let reference: IReference<Point> = value.as_object().unwrap().cast().unwrap();
        assert_eq!(reference.Value().unwrap(), Point { X: 1.5, Y: 2.5 });
    }

    #[test]
    fn copies_non_blittable_struct_values_for_the_caller() {
        let table = MetadataTable::new();
        let struct_type = table.struct_type("Test.StringStruct", &[table.hstring()]);
        let mut data = struct_type.default_value();
        let raw: *mut c_void = unsafe { std::mem::transmute(HSTRING::from("owned by caller")) };
        unsafe {
            (data.as_mut_ptr().add(struct_type.field_offset(0)) as *mut *mut c_void).write(raw);
        }

        let boxed = box_ireference(WinRTValue::Struct(data), struct_type.clone()).unwrap();
        let generic = table.generic(IREFERENCE, 1);
        let reference_type = table.parameterized(&generic, std::slice::from_ref(&struct_type));
        let interface = table
            .register_interface(
                "IReference_StringStruct_Test",
                reference_type.iid().unwrap(),
            )
            .add_method(
                "get_Value",
                MethodSignature::new(&table).add_out(struct_type.clone()),
            );
        let raw = boxed.as_object().unwrap().as_raw();
        let result = interface.method(6).unwrap().invoke(raw, &[]).unwrap();
        drop(boxed);

        let result = result[0].as_struct().unwrap();
        let raw: *mut c_void = result.get_field(0);
        let value: &HSTRING = unsafe { &*(&raw as *const *mut c_void as *const HSTRING) };
        assert_eq!(value, "owned by caller");
    }

    #[test]
    fn preserves_null_and_existing_reference_values() {
        let table = MetadataTable::new();
        assert!(matches!(
            box_ireference(WinRTValue::Null, table.u32_type()).unwrap(),
            WinRTValue::Null
        ));

        let existing = windows::Foundation::PropertyValue::CreateUInt32(42)
            .unwrap()
            .cast::<IUnknown>()
            .unwrap();
        let boxed = box_ireference(WinRTValue::object(existing), table.u32_type()).unwrap();
        let reference: IReference<u32> = boxed.as_object().unwrap().cast().unwrap();
        assert_eq!(reference.Value().unwrap(), 42);
    }

    #[test]
    fn rejects_mismatched_value_types() {
        let table = MetadataTable::new();
        let error = box_ireference(WinRTValue::I32(1), table.u32_type()).unwrap_err();
        assert!(matches!(
            error,
            Error::InvalidType(TypeKind::U32, TypeKind::I32)
        ));
    }

    #[test]
    fn built_in_types_implement_ipropertyvalue_and_round_trip_unbox() {
        use crate::property_value::{PropertyValueUnboxResult, unbox_property_value};

        let table = MetadataTable::new();
        let guid = GUID::from_u128(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef);

        // Built-in scalar types delegate to system PropertyValue and unbox cleanly.
        let cases: Vec<(TypeHandle, WinRTValue, PropertyValueData)> = vec![
            (
                table.u8_type(),
                WinRTValue::U8(7),
                PropertyValueData::UInt8(7),
            ),
            (
                table.i16_type(),
                WinRTValue::I16(-12),
                PropertyValueData::Int16(-12),
            ),
            (
                table.u16_type(),
                WinRTValue::U16(0x1234),
                PropertyValueData::UInt16(0x1234),
            ),
            (
                table.char16_type(),
                WinRTValue::U16(0xD800),
                PropertyValueData::Char16(0xD800),
            ),
            (
                table.i32_type(),
                WinRTValue::I32(-99),
                PropertyValueData::Int32(-99),
            ),
            (
                table.u32_type(),
                WinRTValue::U32(1234),
                PropertyValueData::UInt32(1234),
            ),
            (
                table.i64_type(),
                WinRTValue::I64(-100_000),
                PropertyValueData::Int64(-100_000),
            ),
            (
                table.u64_type(),
                WinRTValue::U64(999_999),
                PropertyValueData::UInt64(999_999),
            ),
            (
                table.f32_type(),
                WinRTValue::F32(1.25),
                PropertyValueData::Single(1.25),
            ),
            (
                table.f64_type(),
                WinRTValue::F64(-2.5),
                PropertyValueData::Double(-2.5),
            ),
            (
                table.bool_type(),
                WinRTValue::Bool(true),
                PropertyValueData::Boolean(true),
            ),
            (
                table.hstring(),
                WinRTValue::HString(HSTRING::from("boxed string")),
                PropertyValueData::String("boxed string".into()),
            ),
            (
                table.guid_type(),
                WinRTValue::Guid(guid),
                PropertyValueData::Guid(guid),
            ),
        ];

        for (typ, raw, expected) in cases {
            let boxed = box_ireference(raw, typ.clone()).unwrap();
            let pv: IPropertyValue = boxed.as_object().unwrap().cast().unwrap();
            assert_eq!(pv.Type().unwrap(), expected.property_type());
            assert!(!pv.IsNumericScalar().unwrap(), "{expected:?}");
            assert_eq!(
                unbox_property_value(&boxed).unwrap(),
                PropertyValueUnboxResult::Value(expected)
            );
            // Verify the exact parameterized IReference<T> IID also succeeds.
            let generic = table.generic(IREFERENCE, 1);
            let iref_type = table.parameterized(&generic, &[typ]);
            assert!(boxed.cast(&iref_type.iid().unwrap()).is_ok());
        }

        // Unpaired UTF-16 surrogates in HSTRING survive lossless boxing.
        let lone_surrogate = HSTRING::from_wide(&[0x0041, 0xD800, 0x0042]);
        let boxed =
            box_ireference(WinRTValue::HString(lone_surrogate.clone()), table.hstring()).unwrap();
        let iref: IReference<HSTRING> = boxed.as_object().unwrap().cast().unwrap();
        let unboxed_str = iref.Value().unwrap();
        assert_eq!(unboxed_str, lone_surrogate);
        assert_eq!(&*unboxed_str, &[0x0041u16, 0xD800, 0x0042]);

        // Char16 vs UInt16 keep distinct IReference<T> IIDs.
        let generic = table.generic(IREFERENCE, 1);
        let char_iid = table
            .parameterized(&generic, &[table.char16_type()])
            .iid()
            .unwrap();
        let u16_iid = table
            .parameterized(&generic, &[table.u16_type()])
            .iid()
            .unwrap();
        assert_ne!(char_iid, u16_iid);
        let boxed_char = box_ireference(WinRTValue::U16(b'A' as u16), table.char16_type()).unwrap();
        assert!(boxed_char.cast(&char_iid).is_ok());
        assert!(boxed_char.cast(&u16_iid).is_err());

        // Well-known Windows.Foundation structs delegate to PropertyValue and unbox.
        let dt_type = table.struct_type("Windows.Foundation.DateTime", &[table.i64_type()]);
        let mut dt_val = dt_type.default_value();
        dt_val.set_field(0, 133_000_000_000_000_001i64);
        let boxed_dt = box_ireference(WinRTValue::Struct(dt_val), dt_type).unwrap();
        assert_eq!(
            unbox_property_value(&boxed_dt).unwrap(),
            PropertyValueUnboxResult::Value(PropertyValueData::DateTime(DateTime {
                UniversalTime: 133_000_000_000_000_001
            }))
        );

        let ts_type = table.struct_type("Windows.Foundation.TimeSpan", &[table.i64_type()]);
        let mut ts_val = ts_type.default_value();
        ts_val.set_field(0, -12_345i64);
        let boxed_ts = box_ireference(WinRTValue::Struct(ts_val), ts_type).unwrap();
        assert_eq!(
            unbox_property_value(&boxed_ts).unwrap(),
            PropertyValueUnboxResult::Value(PropertyValueData::TimeSpan(TimeSpan {
                Duration: -12_345
            }))
        );

        let size_type = table.struct_type(
            "Windows.Foundation.Size",
            &[table.f32_type(), table.f32_type()],
        );
        let mut size_val = size_type.default_value();
        size_val.set_field(0, 3.0f32);
        size_val.set_field(1, 4.5f32);
        let boxed_size = box_ireference(WinRTValue::Struct(size_val), size_type).unwrap();
        assert_eq!(
            unbox_property_value(&boxed_size).unwrap(),
            PropertyValueUnboxResult::Value(PropertyValueData::Size(Size {
                Width: 3.0,
                Height: 4.5
            }))
        );

        let rect_type = table.struct_type(
            "Windows.Foundation.Rect",
            &[
                table.f32_type(),
                table.f32_type(),
                table.f32_type(),
                table.f32_type(),
            ],
        );
        let mut rect_val = rect_type.default_value();
        rect_val.set_field(0, 1.0f32);
        rect_val.set_field(1, 2.0f32);
        rect_val.set_field(2, 3.0f32);
        rect_val.set_field(3, 4.0f32);
        let boxed_rect = box_ireference(WinRTValue::Struct(rect_val), rect_type).unwrap();
        assert_eq!(
            unbox_property_value(&boxed_rect).unwrap(),
            PropertyValueUnboxResult::Value(PropertyValueData::Rect(Rect {
                X: 1.0,
                Y: 2.0,
                Width: 3.0,
                Height: 4.0
            }))
        );
    }

    #[test]
    fn dynamic_reference_implements_ipropertyvalue_identity_and_iids() {
        use crate::property_value::{PropertyValueUnboxResult, unbox_property_value};
        use windows::Win32::System::Com::CoTaskMemFree;

        let table = MetadataTable::new();

        // 1. Signed enum: Type=OtherType, IsNumericScalar=true, integer and float getters convert cleanly.
        let signed_enum = table
            .enum_type_with_underlying("Test.SignedMode", vec![("Neg".into(), -5)], TypeKind::I32)
            .unwrap();
        let boxed_enum = box_ireference(
            WinRTValue::Enum {
                value: -5,
                type_handle: signed_enum.clone(),
            },
            signed_enum.clone(),
        )
        .unwrap();
        let obj = boxed_enum.as_object().unwrap();
        let pv: IPropertyValue = obj.cast().unwrap();
        assert_ne!(pv.as_raw(), obj.as_raw());
        assert_eq!(pv.cast::<IUnknown>().unwrap(), obj);
        assert_eq!(pv.Type().unwrap(), PropertyType::OtherType);
        assert!(pv.IsNumericScalar().unwrap());
        assert_eq!(pv.GetInt32().unwrap(), -5);
        assert_eq!(pv.GetInt64().unwrap(), -5);
        assert_eq!(pv.GetSingle().unwrap(), -5.0f32);
        assert_eq!(pv.GetDouble().unwrap(), -5.0f64);
        assert_eq!(pv.GetString().unwrap_err().code(), E_NOTIMPL);
        assert_eq!(
            unbox_property_value(&boxed_enum).unwrap(),
            PropertyValueUnboxResult::Unsupported(PropertyType::OtherType)
        );

        // Verify IInspectable inherited slots directly on both vtable 0 (IReference<T>)
        // and vtable 1 (IPropertyValue) without QI-ing pv back to IInspectable.
        let generic = table.generic(IREFERENCE, 1);
        let expected_iref_iid = table.parameterized(&generic, &[signed_enum]).iid().unwrap();
        let inspectable = obj.cast::<IInspectable>().unwrap();
        let vtable0_check = |raw: *mut c_void, vtbl: &IInspectable_Vtbl| unsafe {
            let mut count = 0;
            let mut iids = ptr::null_mut();
            (vtbl.GetIids)(raw, &mut count, &mut iids).ok().unwrap();
            assert_eq!(count, 2);
            assert_eq!(
                &*ptr::slice_from_raw_parts(iids, count as usize),
                &[expected_iref_iid, IPropertyValue::IID]
            );
            CoTaskMemFree(Some(iids.cast()));

            let mut class_name = ptr::null_mut();
            (vtbl.GetRuntimeClassName)(raw, &mut class_name)
                .ok()
                .unwrap();
            assert!(class_name.is_null());

            let mut trust_level = -1;
            (vtbl.GetTrustLevel)(raw, &mut trust_level).ok().unwrap();
            assert_eq!(trust_level, 0);
        };
        vtable0_check(inspectable.as_raw(), inspectable.vtable());
        vtable0_check(pv.as_raw(), &pv.vtable().base__);

        // 2. Unsigned enum with high bit set: zero-extends into u64/i64/f32/f64.
        let flags_enum = table
            .enum_type_with_underlying(
                "Test.UnsignedFlags",
                vec![("High".into(), 0x8000_0000_u32 as i32)],
                TypeKind::U32,
            )
            .unwrap();
        let boxed_flags = box_ireference(
            WinRTValue::Enum {
                value: 0x8000_0000_u32 as i32,
                type_handle: flags_enum.clone(),
            },
            flags_enum,
        )
        .unwrap();
        let flags_pv: IPropertyValue = boxed_flags.as_object().unwrap().cast().unwrap();
        assert_eq!(flags_pv.Type().unwrap(), PropertyType::OtherType);
        assert!(flags_pv.IsNumericScalar().unwrap());
        assert_eq!(flags_pv.GetUInt32().unwrap(), 0x8000_0000);
        assert_eq!(flags_pv.GetUInt64().unwrap(), 0x8000_0000);
        assert_eq!(flags_pv.GetInt64().unwrap(), 0x8000_0000);
        assert_eq!(flags_pv.GetSingle().unwrap(), 2147483648.0f32);
        assert_eq!(flags_pv.GetDouble().unwrap(), 2147483648.0f64);

        // 3. I8 scalar: Type=OtherType, IsNumericScalar=true, integer and float getters work.
        let boxed_i8 = box_ireference(WinRTValue::I8(-42), table.i8_type()).unwrap();
        let i8_pv: IPropertyValue = boxed_i8.as_object().unwrap().cast().unwrap();
        assert_eq!(i8_pv.Type().unwrap(), PropertyType::OtherType);
        assert!(i8_pv.IsNumericScalar().unwrap());
        assert_eq!(i8_pv.GetInt16().unwrap(), -42);
        assert_eq!(i8_pv.GetInt32().unwrap(), -42);
        assert_eq!(i8_pv.GetSingle().unwrap(), -42.0f32);
        assert_eq!(i8_pv.GetDouble().unwrap(), -42.0f64);

        // 4. Custom struct: Type=OtherType, IsNumericScalar=false, all typed getters fail E_NOTIMPL.
        let custom_struct =
            table.struct_type("Test.CustomPair", &[table.i32_type(), table.f64_type()]);
        let mut pair = custom_struct.default_value();
        pair.set_field(0, 42i32);
        pair.set_field(1, 3.5f64);
        let boxed_struct = box_ireference(WinRTValue::Struct(pair), custom_struct).unwrap();
        let struct_pv: IPropertyValue = boxed_struct.as_object().unwrap().cast().unwrap();
        assert_eq!(struct_pv.Type().unwrap(), PropertyType::OtherType);
        assert!(!struct_pv.IsNumericScalar().unwrap());
        assert_eq!(struct_pv.GetInt32().unwrap_err().code(), E_NOTIMPL);
        assert_eq!(struct_pv.GetSingle().unwrap_err().code(), E_NOTIMPL);
        assert_eq!(struct_pv.GetDouble().unwrap_err().code(), E_NOTIMPL);
        let mut arr = windows_core::Array::<i32>::new();
        assert_eq!(
            struct_pv.GetInt32Array(&mut arr).unwrap_err().code(),
            E_NOTIMPL
        );
        assert_eq!(
            unbox_property_value(&boxed_struct).unwrap(),
            PropertyValueUnboxResult::Unsupported(PropertyType::OtherType)
        );
    }

    #[test]
    fn returned_object_points_directly_to_ireference_vtable_slot_6() {
        let table = MetadataTable::new();
        let generic = table.generic(IREFERENCE, 1);

        // Built-in PropertyValue-delegated scalar (UInt32): slot 6 on returned pointer
        // must invoke IReference<u32>::get_Value (17), NOT IPropertyValue::get_Type (5).
        let u32_type = table.u32_type();
        let u32_ref_type = table.parameterized(&generic, std::slice::from_ref(&u32_type));
        let u32_iface = table
            .register_interface("IReference_UInt32_DirectSlot6", u32_ref_type.iid().unwrap())
            .add_method(
                "get_Value",
                MethodSignature::new(&table).add_out(u32_type.clone()),
            );
        let boxed_u32 = box_ireference(WinRTValue::U32(17), u32_type).unwrap();
        let raw_u32 = boxed_u32.as_object().unwrap().as_raw();
        let direct_u32 = u32_iface.method(6).unwrap().invoke(raw_u32, &[]).unwrap();
        assert!(matches!(direct_u32[0], WinRTValue::U32(17)));
        // Returned IReference<u32> pointer must still support QI to IPropertyValue.
        let pv_u32: IPropertyValue = boxed_u32.as_object().unwrap().cast().unwrap();
        assert_eq!(pv_u32.Type().unwrap(), PropertyType::UInt32);
        assert_eq!(pv_u32.GetUInt32().unwrap(), 17);

        // Built-in PropertyValue-delegated well-known struct (Point): direct slot 6 invoke.
        let point_type = table.struct_type(
            "Windows.Foundation.Point",
            &[table.f32_type(), table.f32_type()],
        );
        let point_ref_type = table.parameterized(&generic, std::slice::from_ref(&point_type));
        let point_iface = table
            .register_interface(
                "IReference_Point_DirectSlot6",
                point_ref_type.iid().unwrap(),
            )
            .add_method(
                "get_Value",
                MethodSignature::new(&table).add_out(point_type.clone()),
            );
        let mut pt = point_type.default_value();
        pt.set_field(0, 1.5f32);
        pt.set_field(1, 2.5f32);
        let boxed_point = box_ireference(WinRTValue::Struct(pt), point_type).unwrap();
        let raw_point = boxed_point.as_object().unwrap().as_raw();
        let direct_point = point_iface
            .method(6)
            .unwrap()
            .invoke(raw_point, &[])
            .unwrap();
        let out_pt = direct_point[0].as_struct().unwrap();
        assert_eq!(out_pt.get_field::<f32>(0), 1.5f32);
        assert_eq!(out_pt.get_field::<f32>(1), 2.5f32);

        // Custom DynamicReference type (enum): direct slot 6 invoke without pre-QI.
        let custom_enum = table.enum_type("Test.DirectSlot6Enum", vec![("Val".into(), 99)]);
        let enum_ref_type = table.parameterized(&generic, std::slice::from_ref(&custom_enum));
        let enum_iface = table
            .register_interface("IReference_Enum_DirectSlot6", enum_ref_type.iid().unwrap())
            .add_method(
                "get_Value",
                MethodSignature::new(&table).add_out(custom_enum.clone()),
            );
        let boxed_enum = box_ireference(
            WinRTValue::Enum {
                value: 99,
                type_handle: custom_enum.clone(),
            },
            custom_enum,
        )
        .unwrap();
        let raw_enum = boxed_enum.as_object().unwrap().as_raw();
        let direct_enum = enum_iface.method(6).unwrap().invoke(raw_enum, &[]).unwrap();
        assert!(matches!(direct_enum[0], WinRTValue::Enum { value: 99, .. }));
        let pv_enum: IPropertyValue = boxed_enum.as_object().unwrap().cast().unwrap();
        assert_eq!(pv_enum.Type().unwrap(), PropertyType::OtherType);
    }

    #[test]
    fn dynamic_reference_with_non_agile_struct_field_rejects_agility() {
        use std::sync::Arc;
        use windows::Foundation::IStringable;

        let table = MetadataTable::new();
        // Standalone WinRtImplementation is non-agile (OwnerThread).
        let plan = crate::WinRtImplementationPlan::new(
            vec![crate::WinRtInterfaceDefinition {
                name: "Windows.Foundation.IStringable".into(),
                interface_type: table.interface(IStringable::IID),
                required_iids: vec![],
                methods: vec![crate::WinRtMethodDefinition {
                    name: "ToString".into(),
                    vtable_index: 6,
                    signature: MethodSignature::new(&table).add_out(table.hstring()),
                }],
            }],
            crate::WinRtThreadingPolicy::OwnerThread,
        )
        .unwrap();
        let impl_owner = crate::WinRtImplementation::new(
            plan,
            Arc::new(|_, _, _| Ok(vec![WinRTValue::HString("non-agile".into())])),
            None,
        )
        .unwrap();
        let non_agile_obj = impl_owner.to_value().unwrap().as_object().unwrap();

        let holder_type = table.struct_type(
            "Test.NonAgileFieldHolder",
            &[table.interface(IStringable::IID)],
        );
        let mut non_agile_struct = holder_type.default_value();
        non_agile_struct
            .set_field_object(0, Some(&non_agile_obj))
            .unwrap();
        let boxed_non_agile =
            box_ireference(WinRTValue::Struct(non_agile_struct), holder_type.clone()).unwrap();
        let obj = boxed_non_agile.as_object().unwrap();
        assert!(obj.cast::<IPropertyValue>().is_ok());
        assert!(obj.cast::<windows_core::imp::IAgileObject>().is_err());
        assert!(obj.cast::<windows_core::imp::IMarshal>().is_err());

        // Same struct type with a null COM field remains agile.
        let null_struct = holder_type.default_value();
        let boxed_null_field =
            box_ireference(WinRTValue::Struct(null_struct), holder_type).unwrap();
        let agile_obj = boxed_null_field.as_object().unwrap();
        assert!(agile_obj.cast::<windows_core::imp::IAgileObject>().is_ok());
        assert!(agile_obj.cast::<windows_core::imp::IMarshal>().is_ok());
    }
}
